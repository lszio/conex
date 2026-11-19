//! Client-plane acceptance: real host + three headless ui-role clients
//! (docs/verification/client-plane.md).
//!
//! Two clients (client-a / client-b) walk the exact ui-role admission recipe
//! the landing page and examples/client-plane use — `POST /web/login` with a
//! ui bearer token, `GET /web/session` for the CSRF nonce, `POST /tickets` for
//! a per-tab ticket, `Origin`-bound WSS upgrade, `conex/hello`+`conex/ready` —
//! then greet each other in both modes (ask=false auto-answer, ask=true with
//! a real answer), share a file over `/web/files` with the push/list/download
//! triangle, assert `client/status` and `connection/list`, and finally prove
//! a disconnect reclaims the file and drops the online count. A third client
//! in another group proves isolation: it sees only itself, its cross-group
//! hello is refused, and it is never pushed a scene change.
//!
//! The client plane is ui-only: service/agent bearers cannot reach it (that
//! gate is covered by broker/ui_links unit tests), which is why every visitor
//! here authenticates through the web-session recipe instead of raw bearer
//! tickets.
#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use futures::{SinkExt, StreamExt};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::sync::{mpsc, oneshot};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

const TIMEOUT: Duration = Duration::from_secs(15);
const HOST_READY: Duration = Duration::from_secs(15);
const PROFILE: &str = "conex-jsonrpc2-wss";
const GROUP: &str = "dev-lounge";
const OUTSIDER_GROUP: &str = "team-b";

/// Crockford base32 ids in the shape `sdk/typescript/src/client.ts` mints.
/// The host rejects a non-ULID request id and answers `id: null`, so the rig
/// has to mint them exactly as the real client does.
fn mint_ulid() -> String {
    const ALPHABET: &[u8] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
    let mut bytes = [0u8; 16];
    let millis = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_millis() as u64;
    bytes[..6].copy_from_slice(&millis.to_be_bytes()[2..]);
    let sequence = NEXT_ID.fetch_add(1, Ordering::AcqRel);
    bytes[6..14].copy_from_slice(&sequence.to_be_bytes());
    let mut bits: u128 = 0;
    for byte in bytes {
        bits = (bits << 8) | u128::from(byte);
    }
    let mut out = vec![b'0'; 26];
    let mut remaining = bits;
    for index in (0..26).rev() {
        out[index] = ALPHABET[(remaining & 31) as usize];
        remaining >>= 5;
    }
    String::from_utf8(out).expect("ascii")
}

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

pub fn run() -> Result<()> {
    let root = repo_root()?;
    let build = Command::new("cargo")
        .args(["build", "-p", "conex-host"])
        .current_dir(&root)
        .status()
        .context("build conex-host")?;
    if !build.success() {
        bail!("cargo build -p conex-host failed");
    }

    let host = Host::start(&root)?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()
        .context("tokio runtime")?;
    let summary = runtime.block_on(scenario(host.addr)).inspect_err(|_| {
        if let Ok(log) = std::fs::read_to_string(&host.log_path) {
            eprintln!("--- host log ---\n{log}");
        }
    })?;
    drop(runtime);
    println!("client-plane: {summary}");
    Ok(())
}

// ---------------------------------------------------------------------------
// Host process plumbing
// ---------------------------------------------------------------------------

struct Host {
    addr: SocketAddr,
    child: std::process::Child,
    log_path: PathBuf,
    _tmp: tempfile::TempDir,
}

impl Drop for Host {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Host {
    fn start(root: &Path) -> Result<Host> {
        let tmp = tempfile::tempdir().context("client-plane tempdir")?;
        let port = free_port()?;
        let tokens = ["client-a", "client-b", "outsider"]
            .map(|name| format!("client-plane-e2e-token-{name}"));
        let config = host_toml(port, tmp.path(), &tokens);
        let config_path = tmp.path().join("host.toml");
        std::fs::write(&config_path, &config).context("write host config")?;

        let binary = root.join("target/debug/conex-host");
        let log_path = tmp.path().join("host.log");
        let log = std::fs::File::create(&log_path).context("create host log")?;
        let mut child = Command::new(&binary)
            .arg(&config_path)
            .current_dir(root)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::from(log))
            .spawn()
            .with_context(|| format!("spawn {}", binary.display()))?;
        let addr: SocketAddr = format!("127.0.0.1:{port}").parse().expect("addr");
        let exited = |child: &mut std::process::Child| {
            child.try_wait().ok().flatten().map(|status| {
                let stderr = std::fs::read_to_string(&log_path).unwrap_or_default();
                format!("conex-host exited with {status}: {stderr}\nconfig at {config_path:?}")
            })
        };
        let deadline = Instant::now() + HOST_READY;
        while Instant::now() < deadline {
            if TcpStream::connect(addr).is_ok() {
                // The connect may have reached a thief that took the port
                // between our drop and our child's bind; a bind failure is
                // immediate, so one quiet beat proves the port is really ours.
                std::thread::sleep(Duration::from_millis(50));
                return match exited(&mut child) {
                    Some(error) => Err(anyhow::anyhow!(error)),
                    None => Ok(Host {
                        addr,
                        child,
                        log_path,
                        _tmp: tmp,
                    }),
                };
            }
            if let Some(error) = exited(&mut child) {
                bail!("{error}");
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        bail!("conex-host did not become ready on {addr}");
    }
}

/// Static config mirroring examples/client-plane/host.toml: three ui-role
/// tokens (two peers + one outsider), web_origin for the same-origin browser
/// entry, P1 roots (which also imply the share scene next to content_root).
fn host_toml(port: u16, dir: &Path, tokens: &[String; 3]) -> String {
    let names = ["client-a", "client-b", "outsider"];
    let mut config = format!(
        "listen = \"127.0.0.1:{port}\"\n\
allow_loopback_http = true\n\
audience = \"host.local\"\n\
host_origin = \"conex://broker.local\"\n\
web_origin = \"http://127.0.0.1:{port}\"\n\
content_root = \"{content}\"\n\
session_root = \"{session}\"\n\
operation_root = \"{operation}\"\n\
\n",
        content = dir.join("content").display(),
        session = dir.join("session").display(),
        operation = dir.join("operation").display(),
    );
    for (name, token) in names.iter().zip(tokens.iter()) {
        let digest = hex::encode(Sha256::digest(token.as_bytes()));
        config.push_str(&format!(
            "\n[[tokens]]\ntoken_hash = \"{digest}\"\nprincipal_id = \"{name}\"\ntenant_id = \"dev\"\naudience = \"host.local\"\nrole = \"ui\"\n"
        ));
    }
    config
}

fn repo_root() -> Result<PathBuf> {
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    Ok(manifest.join("..").canonicalize()?)
}

fn free_port() -> Result<u16> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let port = listener.local_addr()?.port();
    drop(listener);
    Ok(port)
}

// ---------------------------------------------------------------------------
// One ui visitor: web session + live WSS link
// ---------------------------------------------------------------------------

/// A joined visitor. One writer task owns the socket's write half; the pump
/// owns the read half: it routes every JSON-RPC response to its pending
/// caller, records every pushed frame, and answers pushed hellos exactly as
/// the SDK does — a bare greeting is acknowledged automatically, a question
/// is answered by this process.
struct Visitor {
    name: &'static str,
    cookie: String,
    csrf: String,
    link_id: String,
    group_key: String,
    out: mpsc::Sender<Message>,
    pending: Arc<Mutex<HashMap<String, oneshot::Sender<Value>>>>,
    pushes: Arc<Mutex<Vec<Value>>>,
}

impl Visitor {
    /// Full admission: login -> session -> ticket -> WSS handshake -> profile.
    async fn join(addr: SocketAddr, name: &'static str, group: &'static str) -> Result<Visitor> {
        let token = format!("client-plane-e2e-token-{name}");
        let origin = format!("http://{addr}");
        let http = reqwest::Client::new();

        let login = http
            .post(format!("{origin}/web/login"))
            .header("authorization", format!("Bearer {token}"))
            .header("origin", &origin)
            .send()
            .await
            .context("web/login")?;
        if login.status() != reqwest::StatusCode::OK {
            bail!("{}: web/login answered {}", name, login.status());
        }
        let cookie = login
            .headers()
            .get("set-cookie")
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.split(';').next())
            .map(str::to_string)
            .context("web/login did not set a session cookie")?;

        let session = http
            .get(format!("{origin}/web/session"))
            .header("cookie", &cookie)
            .header("origin", &origin)
            .send()
            .await
            .context("web/session")?;
        let session_body: Value = session.json().await.context("session json")?;
        if session_body["role"].as_str() != Some("ui") {
            bail!("{}: session role is not ui: {session_body}", name);
        }
        let csrf = session_body["csrf"]
            .as_str()
            .context("session csrf")?
            .to_string();

        // One ticket per tab: the link minted here is this visitor's identity.
        let ticket_response = http
            .post(format!("{origin}/tickets"))
            .header("cookie", &cookie)
            .header("origin", &origin)
            .header("x-csrf-token", &csrf)
            .json(&json!({}))
            .send()
            .await
            .context("tickets")?;
        let ticket_body: Value = ticket_response.json().await.context("ticket json")?;
        let ticket = ticket_body["ticket"]
            .as_str()
            .context("ticket value")?
            .to_string();

        let mut request = format!("ws://{addr}/wss?ticket={ticket}")
            .into_client_request()
            .context("ws request")?;
        request
            .headers_mut()
            .insert("origin", origin.parse().expect("origin header"));
        let (socket, _) = tokio_tungstenite::connect_async(request)
            .await
            .context("wss connect")?;
        let (mut sink, mut stream) = socket.split();

        let (out, mut out_rx) = mpsc::channel::<Message>(32);
        let pending: Arc<Mutex<HashMap<String, oneshot::Sender<Value>>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let pushes: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));

        // Writer half: every outgoing frame (handshake, calls, pongs) funnels
        // through one channel, so the pump below can answer pushes on the
        // same socket business calls use. Dropping the handle detaches the
        // task; it lives until every sender (this visitor's `out`) is gone.
        tokio::spawn(async move {
            while let Some(message) = out_rx.recv().await {
                if sink.send(message).await.is_err() {
                    break;
                }
            }
        });

        // Reader half: responses go to their pending waiter; pushes are
        // recorded and, for `conex/client-hello`, answered like the SDK does.
        let pump_pending = pending.clone();
        let pump_pushes = pushes.clone();
        let pump_out = out.clone();
        let answer = json!({ "status": "online", "answeredBy": name });
        tokio::spawn(async move {
            while let Some(Ok(message)) = stream.next().await {
                let Message::Text(text) = message else {
                    continue;
                };
                let Ok(value) = serde_json::from_str::<Value>(&text) else {
                    continue;
                };
                if let Some(id) = value.get("id").and_then(Value::as_str) {
                    let sender = pump_pending.lock().expect("pending").remove(id);
                    if let Some(tx) = sender {
                        let _ = tx.send(value);
                        continue;
                    }
                }
                pump_pushes.lock().expect("pushes").push(value.clone());
                if value.get("method").and_then(Value::as_str) != Some("conex/client-hello") {
                    continue;
                }
                let params = &value["params"];
                let reply_id = params["replyId"].as_str().unwrap_or_default().to_string();
                let mut pong = json!({ "replyId": reply_id, "reply": "pong" });
                // ask=true is a question: the acknowledging answer must come
                // from this process, or the sender sees the timeout.
                if params["ask"].as_bool() == Some(true) {
                    pong["reply"] = json!("answered");
                    pong["answer"] = answer.clone();
                }
                let frame = json!({
                    "jsonrpc": "2.0",
                    "method": "conex/client-pong",
                    "params": pong,
                });
                if pump_out
                    .send(Message::Text(frame.to_string().into()))
                    .await
                    .is_err()
                {
                    break;
                }
            }
        });

        let mut visitor = Visitor {
            name,
            cookie,
            csrf,
            link_id: String::new(),
            group_key: String::new(),
            out,
            pending,
            pushes,
        };

        // Bootstrap handshake: flat params, not the business-call framing.
        let hello = visitor
            .call_raw(
                "conex/hello",
                json!({
                    "profileId": PROFILE,
                    "plane": "broker",
                    "provides": [],
                    "requires": [],
                }),
            )
            .await?;
        let negotiation = hello["result"]["negotiationId"]
            .as_str()
            .context("hello negotiationId")?
            .to_string();
        let ready = visitor
            .call_raw(
                "conex/ready",
                json!({
                    "negotiationId": negotiation,
                    "profileId": PROFILE,
                    "plane": "broker",
                    "provides": hello["result"]["provides"],
                    "limits": hello["result"]["limits"],
                }),
            )
            .await?;
        if ready["result"]["negotiationId"].as_str().is_none() {
            bail!(
                "{}: ready did not echo the negotiation: {ready}",
                visitor.name
            );
        }

        // The profile is what makes the link addressable and group-scoped.
        let profile = visitor
            .call(
                "client/profile",
                json!({ "profile": { "displayName": name, "group": group, "visible": true } }),
            )
            .await?;
        visitor.link_id = profile["self"]["linkId"]
            .as_str()
            .context("profile linkId")?
            .to_string();
        visitor.group_key = profile["self"]["groupKey"]
            .as_str()
            .context("profile groupKey")?
            .to_string();
        Ok(visitor)
    }

    /// One JSON-RPC request with arbitrary params, awaited by its id.
    async fn call_raw(&self, method: &str, params: Value) -> Result<Value> {
        let id = mint_ulid();
        let (tx, rx) = oneshot::channel();
        self.pending.lock().expect("pending").insert(id.clone(), tx);
        let frame = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        self.send_raw(frame).await?;
        let value = tokio::time::timeout(TIMEOUT, rx)
            .await
            .with_context(|| format!("{}: {method} reply", self.name))??;
        if let Some(error) = value.get("error") {
            bail!("{}: {method} failed: {error}", self.name);
        }
        Ok(value)
    }

    /// One business call framed exactly as the SDK frames it.
    async fn call(&self, method: &str, input: Value) -> Result<Value> {
        let reply = self
            .call_raw(
                method,
                json!({
                    "context": { "providerEndpointId": "", "plane": "broker" },
                    "timeoutBudgetMs": 8000,
                    "input": input,
                }),
            )
            .await?;
        Ok(reply["result"].clone())
    }

    /// A business call whose error is the expected outcome, verbatim.
    async fn call_expect_error(&self, method: &str, input: Value) -> Result<Value> {
        let id = mint_ulid();
        let (tx, rx) = oneshot::channel();
        self.pending.lock().expect("pending").insert(id.clone(), tx);
        let frame = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": {
                "context": { "providerEndpointId": "", "plane": "broker" },
                "timeoutBudgetMs": 8000,
                "input": input,
            },
        });
        self.send_raw(frame).await?;
        let value = tokio::time::timeout(TIMEOUT, rx)
            .await
            .with_context(|| format!("{}: {method} reply", self.name))??;
        value
            .get("error")
            .cloned()
            .context("expected an error reply, got a result")
    }

    async fn send_raw(&self, frame: Value) -> Result<()> {
        self.out
            .send(Message::Text(frame.to_string().into()))
            .await
            .context("socket writer is gone")
    }

    /// Wait for a pushed frame matching `wanted`, including ones that already
    /// arrived: a push that landed before the assertion runs is not a miss.
    async fn wait_for_push(&self, wanted: impl Fn(&Value) -> bool) -> Result<Value> {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            {
                let pushes = self.pushes.lock().expect("pushes");
                if let Some(frame) = pushes.iter().find(|frame| wanted(frame)) {
                    return Ok(frame.clone());
                }
            }
            if Instant::now() >= deadline {
                bail!("{}: push not seen within {TIMEOUT:?}", self.name);
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }

    /// Whether any pushed frame matched, without waiting.
    fn has_push(&self, wanted: impl Fn(&Value) -> bool) -> bool {
        self.pushes.lock().expect("pushes").iter().any(wanted)
    }

    /// HTTP listing route with this visitor's session and link headers.
    fn http(&self, addr: SocketAddr) -> reqwest::RequestBuilder {
        reqwest::Client::new()
            .get(format!("http://{addr}/web/files"))
            .header("cookie", &self.cookie)
            .header("origin", format!("http://{addr}"))
            .header("x-conex-link-id", &self.link_id)
    }

    async fn upload(
        &self,
        addr: SocketAddr,
        name: &str,
        mime: &str,
        bytes: Vec<u8>,
    ) -> Result<Value> {
        let response = reqwest::Client::new()
            .post(format!("http://{addr}/web/files"))
            .header("cookie", &self.cookie)
            .header("origin", format!("http://{addr}"))
            .header("x-csrf-token", &self.csrf)
            .header("x-conex-link-id", &self.link_id)
            .header("x-conex-file-name", name)
            .header("x-conex-file-type", mime)
            .body(bytes)
            .send()
            .await
            .context("upload")?;
        let status = response.status();
        let body: Value = response.json().await.context("upload json")?;
        if status != reqwest::StatusCode::OK {
            bail!("{}: upload answered {status}: {body}", self.name);
        }
        Ok(body)
    }

    async fn download(&self, addr: SocketAddr, id: &str) -> Result<reqwest::Response> {
        reqwest::Client::new()
            .get(format!("http://{addr}/web/files/download"))
            .query(&[("id", id), ("linkId", &self.link_id)])
            .header("cookie", &self.cookie)
            .header("origin", format!("http://{addr}"))
            .send()
            .await
            .context("download")
    }

    async fn list_files(&self, addr: SocketAddr) -> Result<Value> {
        let response = self.http(addr).send().await.context("list files")?;
        response.json().await.context("list json")
    }

    /// Close this visitor's socket: its link, its file rows and its online
    /// count all go with it.
    async fn close(&self) -> Result<()> {
        self.out
            .send(Message::Close(None))
            .await
            .context("close frame")
    }
}

// ---------------------------------------------------------------------------
// Scenario
// ---------------------------------------------------------------------------

/// uint32/uint64 counters cross the JSON plane as decimal strings.
fn decimal(value: &Value) -> u64 {
    value
        .as_str()
        .and_then(|text| text.parse().ok())
        .or_else(|| value.as_u64())
        .unwrap_or(0)
}

async fn scenario(addr: SocketAddr) -> Result<String> {
    // CP-01: three ui visitors join through the full web-session recipe.
    let alice = Visitor::join(addr, "client-a", GROUP).await?;
    let bob = Visitor::join(addr, "client-b", GROUP).await?;
    let outsider = Visitor::join(addr, "outsider", OUTSIDER_GROUP).await?;
    println!(
        "CP-01 expected=three ui-role visitors via login/session/ticket/wss actual=joined links {} {} {} ok",
        alice.link_id, bob.link_id, outsider.link_id
    );

    // CP-02: client/list is scoped to the caller's group; the group text is
    // the join secret and is never echoed, not even to the caller.
    let listed = alice.call("client/list", json!({})).await?;
    let rows = listed["clients"].as_array().context("clients array")?;
    if rows.len() != 2 {
        bail!("CP-02: alice's list must hold her group only: {listed}");
    }
    if !rows
        .iter()
        .any(|row| row["linkId"] == alice.link_id.as_str())
        || !rows.iter().any(|row| row["linkId"] == bob.link_id.as_str())
    {
        bail!("CP-02: alice's list misses a peer: {listed}");
    }
    if rows.iter().any(|row| {
        row["profile"]["group"]
            .as_str()
            .is_some_and(|group| !group.is_empty())
    }) {
        bail!("CP-02: group text must never be echoed: {listed}");
    }
    let outsider_list = outsider.call("client/list", json!({})).await?;
    let outsider_rows = outsider_list["clients"].as_array().context("clients")?;
    if outsider_rows.len() != 1 || outsider_rows[0]["linkId"] != outsider.link_id.as_str() {
        bail!("CP-02: another group must see only itself: {outsider_list}");
    }
    println!(
        "CP-02 expected=list scoped to own group, group text never echoed actual=alice 2 rows, outsider 1 row ok"
    );

    // CP-03: ask=false hello. The target's pump acknowledges automatically,
    // exactly as the SDK does for a bare greeting.
    let greeting = alice
        .call(
            "client/hello",
            json!({ "targetLinkId": bob.link_id, "text": "hello from client-a" }),
        )
        .await?;
    if greeting["reply"].as_str() != Some("pong") {
        bail!("CP-03: bare greeting must auto-resolve with reply=pong: {greeting}");
    }
    println!(
        "CP-03 expected=ask=false hello auto-acknowledged actual=reply=pong roundTripMs={} ok",
        greeting["roundTripMs"]
    );

    // CP-04: ask=true hello. The target's process (not its SDK) supplies the
    // answer, and it comes back verbatim inside the sender's result.
    let question = bob
        .call(
            "client/hello",
            json!({
                "targetLinkId": alice.link_id,
                "text": "what is your status?",
                "payload": { "ready": "status?", "askedBy": "client-b" },
            }),
        )
        .await?;
    if question["answer"]["answeredBy"].as_str() != Some("client-a") {
        bail!("CP-04: the target's own answer must come back: {question}");
    }
    if question["reply"].as_str() != Some("answered") {
        bail!("CP-04: an answered question is not a bare ack: {question}");
    }
    println!(
        "CP-04 expected=ask=true hello carries the target's answer actual=answer={} ok",
        question["answer"]
    );

    // CP-05: the group is the isolation boundary. A cross-group hello is
    // refused to its sender, never pushed to the target.
    let refused = alice
        .call_expect_error(
            "client/hello",
            json!({ "targetLinkId": outsider.link_id, "text": "hi" }),
        )
        .await?;
    if refused["code"].as_i64() != Some(conex_proto::ErrorCode::Forbidden as i64) {
        bail!("CP-05: cross-group hello must be Forbidden: {refused}");
    }
    if outsider.has_push(|frame| frame["method"] == "conex/client-hello") {
        bail!("CP-05: a refused hello must not reach the target");
    }
    println!(
        "CP-05 expected=cross-group hello forbidden, target never pushed actual=code={} target-clean ok",
        refused["code"]
    );

    // CP-06: upload -> push -> list -> byte-exact download, same group only.
    let payload: Vec<u8> = (0..4096u32).map(|index| (index % 251) as u8).collect();
    let uploaded = alice
        .upload(addr, "client-plane-e2e.txt", "text/plain", payload.clone())
        .await?;
    let file_id = uploaded["file"]["id"]
        .as_str()
        .context("file id")?
        .to_string();
    bob.wait_for_push(|frame| frame["method"] == "conex/share-changed")
        .await
        .context("share-changed push to same-group peer")?;
    // The push is sent synchronously with the upload response, so by now a
    // wrongly-scoped push would already be on the outsider's socket.
    tokio::time::sleep(Duration::from_millis(500)).await;
    if outsider.has_push(|frame| frame["method"] == "conex/share-changed") {
        bail!("CP-06: another group must not be told about a scene it cannot see");
    }
    let listing = bob.list_files(addr).await?;
    let files = listing["files"].as_array().context("files")?;
    if files.len() != 1
        || files[0]["id"] != file_id.as_str()
        || files[0]["ownerName"].as_str() != Some("client-a")
        || files[0]["size"].as_str() != Some(payload.len().to_string().as_str())
    {
        bail!("CP-06: bob's listing must show alice's row: {listing}");
    }
    let download = bob.download(addr, &file_id).await?;
    if download.status() != reqwest::StatusCode::OK {
        bail!("CP-06: download answered {}", download.status());
    }
    let bytes = download.bytes().await.context("download bytes")?;
    if bytes.as_ref() != payload.as_slice() {
        bail!("CP-06: downloaded bytes differ from the upload");
    }
    println!(
        "CP-06 expected=push to peer, outsider silent, byte-exact download actual={} bytes, listing 1 row ok",
        bytes.len()
    );

    // CP-07: the management surfaces. connection/list (ui role) rows for the
    // caller's own principal; client/status counters per group.
    let connections = alice.call("connection/list", json!({})).await?;
    let browser_links = connections["browserLinks"]
        .as_array()
        .context("browserLinks")?;
    if !browser_links
        .iter()
        .any(|row| row["linkId"] == alice.link_id.as_str())
    {
        bail!("CP-07: connection/list must carry alice's own link: {connections}");
    }
    let status = alice.call("client/status", json!({})).await?;
    // 刀13 口径:uint32 计数(clientsOnline/groupsOnline/roundTrips/filesShared)
    // 是 JSON 数字;uint64(sharedBytes、时间戳)是十进制字符串。
    if status["clientsOnline"].as_u64() != Some(3) {
        bail!("CP-07: three visitors online: {status}");
    }
    if status["groupsOnline"].as_u64() != Some(2) {
        bail!("CP-07: two groups on this host: {status}");
    }
    let groups = status["groups"].as_array().context("groups")?;
    let own = groups
        .iter()
        .find(|group| group["groupKey"] == alice.group_key.as_str())
        .context("own group row")?;
    if own["clientsOnline"].as_u64() != Some(2)
        || own["label"].as_str() != Some("")
        || decimal(&own["roundTrips"]) < 2
        || own["filesShared"].as_u64() != Some(1)
        || own["sharedBytes"].as_str() != Some(payload.len().to_string().as_str())
    {
        bail!("CP-07: own group row must count peers, trips and bytes: {status}");
    }
    let foreign = groups
        .iter()
        .find(|group| group["groupKey"] == outsider.group_key.as_str())
        .context("outsider group row")?;
    if foreign["clientsOnline"].as_u64() != Some(1) || foreign["roundTrips"].as_u64() != Some(0) {
        bail!("CP-07: the outsider group must be counters-only: {status}");
    }
    println!(
        "CP-07 expected=connection/list own link; status clientsOnline=3 groups=2, own row 2 clients / 1 file / {}B actual=ok",
        payload.len()
    );

    // CP-08: a disconnect drops the visitor's file rows and its online count.
    alice.close().await?;
    let deadline = Instant::now() + TIMEOUT;
    loop {
        let listing = bob.list_files(addr).await?;
        let empty = listing["files"].as_array().map(Vec::is_empty);
        if empty == Some(true) {
            break;
        }
        if Instant::now() >= deadline {
            bail!("CP-08: alice's file was never reclaimed: {listing}");
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let download = bob.download(addr, &file_id).await?;
    if download.status() != reqwest::StatusCode::NOT_FOUND {
        bail!(
            "CP-08: a reclaimed file must read like an unknown id, got {}",
            download.status()
        );
    }
    let after = bob.call("client/status", json!({})).await?;
    if after["clientsOnline"].as_u64() != Some(2) {
        bail!("CP-08: online count must drop to 2 after alice left: {after}");
    }
    let groups = after["groups"].as_array().context("groups")?;
    let own = groups
        .iter()
        .find(|group| group["groupKey"] == bob.group_key.as_str())
        .context("own group row")?;
    if own["clientsOnline"].as_u64() != Some(1) || own["filesShared"].as_u64() != Some(0) {
        bail!("CP-08: the group must be bob-only with nothing shared: {after}");
    }
    println!(
        "CP-08 expected=disconnect reclaims files and drops count actual=download=404 clientsOnline=2 filesShared=0 ok"
    );

    Ok(format!(
        "two ui-role clients greeted, shared and asserted; cross-group hello refused (links {}, {})",
        alice.link_id, bob.link_id
    ))
}
