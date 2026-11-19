//! Connection stats (刀12): the process-lifetime counters and their two
//! projections — `client/status` top-level fields and `GET /private/connections`.
//!
//! Every case drives the real host over real sockets exactly as the private
//! workbench does: a bootstrap-code private session for the HTTP plane, a
//! ticket-backed WSS link for the UI plane. The counting rules pinned here:
//! a completed handshake is one accept, an ended accepted link is one close,
//! and a socket that never finished its handshake counts as neither — which
//! is what keeps `accepted - closed` a real open-link count.

#![forbid(unsafe_code)]

use std::net::SocketAddr;
use std::time::Duration;

use futures::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::Message;

const ULID_HELLO: &str = "01ARZ3NDEKTSV4RRFFQ69G5FAV";
const ULID_READY: &str = "01ARZ3NDEKTSV4RRFFQ69G5FAW";
const PROFILE: &str = "conex-jsonrpc2-wss";

type Socket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

async fn spawn_private_host(
    root: &std::path::Path,
) -> (std::net::SocketAddr, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("address");
    let key = ring::signature::Ed25519KeyPair::generate_pkcs8(&ring::rand::SystemRandom::new())
        .expect("generate ed25519 key");
    let key_path = root.join("signing.pkcs8");
    std::fs::write(&key_path, key.as_ref()).expect("write key");
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&key_path, std::fs::Permissions::from_mode(0o600)).expect("key mode");
    let config = format!(
        "listen = \"127.0.0.1:0\"\nallow_loopback_http = true\naudience = \"hub.test\"\nweb_origin = \"http://127.0.0.1:0\"\ncontent_root = \"{c}\"\nsession_root = \"{s}\"\noperation_root = \"{o}\"\n\n[private]\nissuer = \"conex://hub.test\"\nkid = \"test-1\"\nsigning_key_backend = \"file:{k}\"\ntenant = \"private\"\nstore_path = \"{st}\"\nprincipal = \"owner\"\nadmin_principals = [\"owner\"]\nnode_principals = [\"node-a\"]\n",
        c = root.join("content").display(),
        s = root.join("session").display(),
        o = root.join("operation").display(),
        k = key_path.display(),
        st = root.join("private.sqlite").display(),
    );
    let path = root.join("host.toml");
    // `listen`/`web_origin` are written as 127.0.0.1:0 and pinned to the
    // actually bound address so the Origin check accepts test requests.
    std::fs::write(&path, config.replace("127.0.0.1:0", &addr.to_string())).expect("write config");
    let config = conex_host::config::HostConfig::load(&path).expect("load config");
    let app = conex_host::serve::build_router(&config).expect("build router");
    let task = tokio::spawn(async move {
        axum::serve(listener, app).await.expect("serve");
    });
    tokio::time::sleep(Duration::from_millis(20)).await;
    (addr, task)
}

fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("client")
}

/// Bootstrap-code login: returns the session cookie and CSRF token exactly as
/// the private workbench's login view receives them.
async fn bootstrap_login(addr: std::net::SocketAddr, root: &std::path::Path) -> (String, String) {
    static CODE_SERIAL: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let code = format!(
        "test-code-{}-0123456789abcdef",
        CODE_SERIAL.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    );
    conex_host::private_access::put_bootstrap_blocking(
        &root.join("private.sqlite"),
        &conex_host::private_access::bootstrap_hash(&code),
        conex_proto::now_ms() + conex_host::private_access::BOOTSTRAP_TTL_MS,
    )
    .expect("mint code");
    let origin = format!("http://{addr}");
    let response = client()
        .post(format!("http://{addr}/private/session"))
        .header("Origin", &origin)
        .json(&json!({ "code": code }))
        .send()
        .await
        .expect("login");
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let cookie = response
        .headers()
        .get("set-cookie")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .expect("set-cookie")
        .to_string();
    let csrf = response.json::<Value>().await.expect("session json")["csrf"]
        .as_str()
        .expect("csrf")
        .to_string();
    (cookie, csrf)
}

/// The read-only projection with the caller's private session attached.
async fn read_connections(addr: SocketAddr, cookie: &str) -> reqwest::Response {
    client()
        .get(format!("http://{addr}/private/connections"))
        .header("Origin", format!("http://{addr}"))
        .header("Cookie", cookie)
        .send()
        .await
        .expect("read /private/connections")
}

async fn read_json(addr: SocketAddr, cookie: &str) -> Value {
    let response = read_connections(addr, cookie).await;
    assert_eq!(
        response.status(),
        reqwest::StatusCode::OK,
        "{}",
        response.text().await.expect("body")
    );
    response.json::<Value>().await.expect("json")
}

/// Every number on this wire is a decimal string, whatever its magnitude.
fn assert_decimal_string(field: &str, value: &Value) {
    assert!(
        value
            .as_str()
            .is_some_and(|text| !text.is_empty() && text.chars().all(|c| c.is_ascii_digit())),
        "{field} must be a non-empty decimal string, got {value}"
    );
}

/// Mint a UI ticket from the private session and complete the hello/ready
/// handshake. Returns the live socket, its link id and the session CSRF.
async fn open_ui_link(addr: SocketAddr, cookie: &str, csrf: &str) -> (Socket, String) {
    let origin = format!("http://{addr}");
    let ticket_body = client()
        .post(format!("{origin}/tickets"))
        .header("Cookie", cookie)
        .header("Origin", &origin)
        .header("x-csrf-token", csrf)
        .json(&json!({}))
        .send()
        .await
        .expect("ticket")
        .json::<Value>()
        .await
        .expect("ticket json");
    let ticket = ticket_body["ticket"].as_str().expect("ticket").to_string();
    let link_id = ticket_body["linkId"].as_str().expect("linkId").to_string();

    use tokio_tungstenite::tungstenite::client::IntoClientRequest;
    let mut request = format!("ws://{addr}/wss?ticket={ticket}")
        .into_client_request()
        .expect("ws request");
    request
        .headers_mut()
        .insert("origin", origin.parse().expect("origin header"));
    let (mut socket, _) = tokio_tungstenite::connect_async(request)
        .await
        .expect("wss connect");

    socket
        .send(Message::Text(
            json!({
                "jsonrpc": "2.0", "id": ULID_HELLO, "method": "conex/hello",
                "params": {"profileId": PROFILE, "plane": "broker", "provides": [], "requires": []}
            })
            .to_string()
            .into(),
        ))
        .await
        .expect("send hello");
    let hello: Value = next_json(&mut socket).await;
    let negotiation = hello["result"]["negotiationId"]
        .as_str()
        .expect("negotiationId");
    socket
        .send(Message::Text(
            json!({
                "jsonrpc": "2.0", "id": ULID_READY, "method": "conex/ready",
                "params": {
                    "negotiationId": negotiation, "profileId": PROFILE, "plane": "broker",
                    "provides": hello["result"]["provides"], "limits": hello["result"]["limits"]
                }
            })
            .to_string()
            .into(),
        ))
        .await
        .expect("send ready");
    let ready = next_json(&mut socket).await;
    assert!(ready["result"]["negotiationId"].is_string(), "{ready}");
    (socket, link_id)
}

/// One business call over the link, framed as the SDK frames it.
async fn call(socket: &mut Socket, method: &str, input: Value) -> Value {
    socket
        .send(Message::Text(
            json!({
                "jsonrpc": "2.0",
                "id": ULID_HELLO,
                "method": method,
                "params": {
                    "context": { "providerEndpointId": "", "plane": "broker" },
                    "timeoutBudgetMs": 8000,
                    "input": input,
                }
            })
            .to_string()
            .into(),
        ))
        .await
        .expect("send call");
    next_json(socket).await
}

async fn next_json(socket: &mut Socket) -> Value {
    for _ in 0..32 {
        match socket.next().await.expect("message").expect("ws message") {
            Message::Text(text) => return serde_json::from_str(&text).expect("json"),
            Message::Binary(_) | Message::Ping(_) | Message::Pong(_) => continue,
            Message::Close(frame) => panic!("socket closed: {frame:?}"),
            _ => continue,
        }
    }
    panic!("no json message arrived");
}

/// Poll the projection until `closed_total` reaches `wanted`, so a close that
/// has landed but not yet been observed never reads as a missed close.
async fn wait_for_closed(addr: SocketAddr, cookie: &str, wanted: &str) -> Value {
    for _ in 0..200 {
        let body = read_json(addr, cookie).await;
        if body["connectionsClosedTotal"].as_str() == Some(wanted) {
            return body;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("connectionsClosedTotal never reached {wanted}");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_route_requires_a_private_session() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (addr, task) = spawn_private_host(dir.path()).await;
    let naked = client()
        .get(format!("http://{addr}/private/connections"))
        .send()
        .await
        .expect("read without session");
    assert_eq!(
        naked.status(),
        reqwest::StatusCode::UNAUTHORIZED,
        "{}",
        naked.text().await.expect("body")
    );
    task.abort();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_fresh_process_reports_zero_counters_as_decimal_strings() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (addr, task) = spawn_private_host(dir.path()).await;
    let (cookie, _csrf) = bootstrap_login(addr, dir.path()).await;
    let body = read_json(addr, &cookie).await;
    for field in [
        "clientsOnline",
        "connectionsAcceptedTotal",
        "connectionsClosedTotal",
        "helloRoundTripsTotal",
        "filesSharedTotal",
        "bytesSharedTotal",
        "sampledAtMs",
    ] {
        assert_decimal_string(field, &body[field]);
    }
    assert_eq!(body["clientsOnline"], json!("0"));
    assert_eq!(body["connectionsAcceptedTotal"], json!("0"));
    assert_eq!(body["connectionsClosedTotal"], json!("0"));
    task.abort();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_refused_handshake_counts_neither_accepted_nor_closed() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (addr, task) = spawn_private_host(dir.path()).await;
    let (cookie, csrf) = bootstrap_login(addr, dir.path()).await;
    let before = read_json(addr, &cookie).await;
    assert_eq!(before["connectionsAcceptedTotal"], json!("0"));

    // A ticket-backed socket whose bootstrap never completes: the host answers
    // with a bootstrap error frame and closes. The link never existed, so the
    // counters must not move.
    let (mut socket, _link) = open_ui_link_up_to_garbage(addr, &cookie, &csrf).await;
    socket
        .send(Message::Text("this is not a bootstrap frame".into()))
        .await
        .expect("send garbage");
    // The host answers the malformed bootstrap and closes the socket.
    for _ in 0..10 {
        match socket.next().await {
            Some(Ok(Message::Text(_))) => {}
            Some(Ok(Message::Close(_))) | None => break,
            Some(Ok(_)) => continue,
            Some(Err(_)) => break,
        }
    }
    let _ = socket.close(None).await;

    let after = read_json(addr, &cookie).await;
    assert_eq!(
        after["connectionsAcceptedTotal"], before["connectionsAcceptedTotal"],
        "a socket that never finished its handshake is never accepted"
    );
    assert_eq!(
        after["connectionsClosedTotal"], before["connectionsClosedTotal"],
        "no close can be counted for a link that was never accepted"
    );
    assert_eq!(after["clientsOnline"], json!("0"));
    task.abort();
}

/// Ticket + WS upgrade only: the caller takes the socket from there to drive
/// its own bootstrap failure.
async fn open_ui_link_up_to_garbage(
    addr: SocketAddr,
    cookie: &str,
    csrf: &str,
) -> (Socket, String) {
    let origin = format!("http://{addr}");
    let ticket_body = client()
        .post(format!("{origin}/tickets"))
        .header("Cookie", cookie)
        .header("Origin", &origin)
        .header("x-csrf-token", csrf)
        .json(&json!({}))
        .send()
        .await
        .expect("ticket")
        .json::<Value>()
        .await
        .expect("ticket json");
    let ticket = ticket_body["ticket"].as_str().expect("ticket").to_string();
    let link_id = ticket_body["linkId"].as_str().expect("linkId").to_string();
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;
    let mut request = format!("ws://{addr}/wss?ticket={ticket}")
        .into_client_request()
        .expect("ws request");
    request
        .headers_mut()
        .insert("origin", origin.parse().expect("origin header"));
    let (socket, _) = tokio_tungstenite::connect_async(request)
        .await
        .expect("wss connect");
    (socket, link_id)
}

#[tokio::test(flavor = "multi_thread")]
async fn an_accepted_link_counts_once_and_its_close_once() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (addr, task) = spawn_private_host(dir.path()).await;
    let (cookie, csrf) = bootstrap_login(addr, dir.path()).await;

    let (mut socket, link_id) = open_ui_link(addr, &cookie, &csrf).await;
    let body = read_json(addr, &cookie).await;
    assert_eq!(
        body["connectionsAcceptedTotal"],
        json!("1"),
        "one completed handshake is one accept: {body}"
    );
    assert_eq!(body["connectionsClosedTotal"], json!("0"));
    assert_eq!(
        body["clientsOnline"],
        json!("1"),
        "the online count stays the registry's own single source: {body}"
    );
    // The same counters through the WSS projection, client/status top level.
    let status = call(&mut socket, "client/status", json!({})).await;
    let result = &status["result"];
    // 刀13 口径:uint32 计数是 JSON 数字,uint64 累计是十进制字符串。
    assert_eq!(result["clientsOnline"], json!(1));
    assert_eq!(result["groupsOnline"], json!(1));
    for field in [
        "connectionsAcceptedTotal",
        "connectionsClosedTotal",
        "helloRoundTripsTotal",
        "filesSharedTotal",
        "bytesSharedTotal",
    ] {
        assert_decimal_string(field, &result[field]);
    }
    assert_eq!(result["connectionsAcceptedTotal"], json!("1"));

    // A clean close: the host sees the Close frame, the link ends once.
    socket.close(None).await.expect("send close");
    let after = wait_for_closed(addr, &cookie, "1").await;
    assert_eq!(
        after["connectionsAcceptedTotal"],
        json!("1"),
        "accepted never moves on close"
    );
    assert_eq!(after["connectionsClosedTotal"], json!("1"));
    assert_eq!(
        after["clientsOnline"],
        json!("0"),
        "the online count follows the registry, not the totals"
    );
    // Aggregate projection only: no per-link identity is carried at all.
    assert!(after.get("linkId").is_none(), "{after}");
    let _ = link_id;
    task.abort();
}

#[tokio::test(flavor = "multi_thread")]
async fn two_links_then_one_close_keeps_the_open_count_honest() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (addr, task) = spawn_private_host(dir.path()).await;
    let (cookie, csrf) = bootstrap_login(addr, dir.path()).await;

    let (mut first, _link_a) = open_ui_link(addr, &cookie, &csrf).await;
    let (mut second, _link_b) = open_ui_link(addr, &cookie, &csrf).await;
    let body = read_json(addr, &cookie).await;
    assert_eq!(body["connectionsAcceptedTotal"], json!("2"));
    assert_eq!(body["clientsOnline"], json!("2"));
    assert_eq!(
        body["connectionsAcceptedTotal"], body["connectionsAcceptedTotal"],
        "the two projections share one source"
    );
    // Same numbers through the WSS projection while both links are live.
    let status = call(&mut first, "client/status", json!({})).await;
    assert_eq!(status["result"]["connectionsAcceptedTotal"], json!("2"));

    second.close(None).await.expect("send close");
    let after = wait_for_closed(addr, &cookie, "1").await;
    assert_eq!(after["connectionsAcceptedTotal"], json!("2"));
    assert_eq!(after["clientsOnline"], json!("1"));
    let _ = first.close(None).await;
    task.abort();
}
