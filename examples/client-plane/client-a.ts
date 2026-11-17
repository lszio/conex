#!/usr/bin/env bun
/**
 * Headless ui client A for the client-plane sample.
 *
 * Walks the full ui-role admission recipe against a real host, then drives
 * the greeting and file-sharing flow from the sender side:
 *
 *   POST /web/login  (Bearer ui token + Origin)  -> session cookie
 *   GET  /web/session (cookie + Origin)          -> csrf nonce
 *   POST /tickets     (cookie + Origin + csrf)   -> per-tab ticket + linkId
 *   WSS  /wss?ticket= (Origin must match)        -> conex/hello + conex/ready
 *   client/profile    -> addressable, group-scoped
 *
 * Flow (see README.md): discover peer B, greet it with ask=false (the peer's
 * SDK acknowledges automatically), answer B's ask=true question, upload one
 * file over HTTP /web/files (cookie + CSRF + link header), then leave when B
 * signals `phase:"done"` over the same question channel. Every step emits one
 * structured JSON line; the token is never printed.
 *
 * Env:
 *   CONEX_URL    http://127.0.0.1:8790  (HTTP origin; the WSS URL derives from it)
 *   CONEX_TOKEN  bearer matching host.toml [[tokens]] 1 (client-a)
 *   CONEX_NAME   display name (client-a)
 *   CONEX_GROUP  group text (dev-lounge)
 *   CONEX_PEER   peer principal id to greet (client-b)
 */
import { ConexWsClient } from "../../sdk/typescript/src/ws-client";
import type { ConexHelloPush, WebSocketLike, WsFetch } from "../../sdk/typescript/src/ws-client";

function emit(event: string, fields: Record<string, unknown> = {}): void {
  console.log(JSON.stringify({ event, client: NAME, ...fields }));
}

function requireEnv(name: string, fallback?: string): string {
  const value = process.env[name] ?? fallback;
  if (!value) {
    console.error(`missing ${name}`);
    process.exit(2);
  }
  return value;
}

const CONEX_URL = requireEnv("CONEX_URL", "http://127.0.0.1:8790");
const CONEX_TOKEN = requireEnv("CONEX_TOKEN");
const NAME = requireEnv("CONEX_NAME", "client-a");
const GROUP = requireEnv("CONEX_GROUP", "dev-lounge");
const PEER = requireEnv("CONEX_PEER", "client-b");

const origin = new URL(CONEX_URL).origin;

function assert(condition: unknown, what: string): asserts condition {
  if (!condition) throw new Error(`assert failed: ${what}`);
}

function sleep(ms: number): Promise<void> {
  const { promise, resolve } = Promise.withResolvers<void>();
  setTimeout(resolve, ms);
  return promise;
}

// ---- headless ui admission ------------------------------------------------
// A browser gets its cookie from the page and sends Origin automatically; a
// headless client does both by hand. Bun's fetch accepts the restricted
// `cookie` and `origin` headers when they are set explicitly (verified against
// this host; see README "无头环境 Origin/Cookie 处理的实验结论").

interface Session {
  cookie: string;
  csrf: string;
  principalId: string;
  role: string;
}

async function login(): Promise<Session> {
  const response = await fetch(`${origin}/web/login`, {
    method: "POST",
    headers: { authorization: `Bearer ${CONEX_TOKEN}`, origin },
  });
  if (response.status !== 200) {
    throw new Error(`web/login failed: status=${response.status} body=${await response.text()}`);
  }
  const cookie = (response.headers.get("set-cookie") ?? "").split(";")[0];
  if (!cookie) throw new Error("web/login did not set a session cookie");
  const session = await fetch(`${origin}/web/session`, {
    headers: { cookie, origin },
  });
  if (session.status !== 200) {
    throw new Error(`web/session failed: status=${session.status}`);
  }
  const body = (await session.json()) as Record<string, unknown>;
  if (body.role !== "ui") throw new Error(`session role is ${String(body.role)}, not ui`);
  if (typeof body.csrf !== "string" || !body.csrf) throw new Error("session has no csrf nonce");
  return {
    cookie,
    csrf: body.csrf,
    principalId: String(body.principalId ?? ""),
    role: String(body.role),
  };
}

const session: Session = await login().catch((error: unknown) => {
  emit("error", { phase: "login", message: error instanceof Error ? error.message : String(error) });
  process.exit(1);
});

// The SDK fetches its own ticket; this wrapper attaches the session cookie and
// the Origin the host requires on that request.
const cookieFetch: WsFetch = async (input, init = {}) => {
  const headers = new Headers(init.headers);
  headers.set("cookie", session.cookie);
  headers.set("origin", origin);
  return fetch(input, { ...init, headers });
};

// Bun's WebSocket takes a headers option (DOM typings only expose protocols,
// hence the cast). This is what puts Origin on the WSS upgrade; under Node.js
// the `ws` package fills the same createWebSocket escape hatch.
type BunSocketCtor = new (
  target: string,
  options: { headers: Record<string, string> },
) => WebSocketLike;
const BunSocket = globalThis.WebSocket as unknown as BunSocketCtor;

const client = new ConexWsClient({
  origin,
  csrfToken: session.csrf,
  fetch: cookieFetch,
  createWebSocket: (target) => new BunSocket(target, { headers: { origin } }),
  reconnect: false,
  timeoutMs: 8000,
});

/** Pushed hellos with ask=true, in arrival order. */
const questions: ConexHelloPush[] = [];
const questionWaiters: Array<(hello: ConexHelloPush) => void> = [];
function nextQuestion(timeoutMs: number): Promise<ConexHelloPush> {
  const ready = questions.shift();
  if (ready) return Promise.resolve(ready);
  const { promise, resolve, reject } = Promise.withResolvers<ConexHelloPush>();
  const timer = setTimeout(() => reject(new Error("no question arrived within timeout")), timeoutMs);
  questionWaiters.push((hello) => {
    clearTimeout(timer);
    resolve(hello);
  });
  return promise;
}

const ANSWER = { status: "online", shared: "client-plane demo", answeredBy: NAME };

client.onHello((hello) => {
  if (!hello.ask) {
    // A bare greeting: the SDK acknowledged it before this listener ran.
    emit("hello-received", { fromName: hello.fromName, text: hello.text, ask: false });
    return;
  }
  questions.push(hello);
  const waiter = questionWaiters.shift();
  if (waiter) waiter(questions.shift()!);
});

async function findPeer(timeoutMs: number): Promise<{ linkId: string; displayName: string }> {
  const deadline = Date.now() + timeoutMs;
  let last: unknown = null;
  while (Date.now() < deadline) {
    try {
      const listed = await client.listClients();
      const peer = (listed.clients ?? []).find((row) => row.principalId === PEER);
      if (peer?.linkId) {
        return { linkId: peer.linkId, displayName: peer.profile?.displayName ?? "" };
      }
    } catch (error) {
      last = error;
    }
    await sleep(300);
  }
  throw last instanceof Error ? last : new Error(`peer ${PEER} not listed within ${timeoutMs}ms`);
}

// The bytes A offers to the group. B must read back exactly these.
const PAYLOAD_LINES = 48;
const payload = Array.from(
  { length: PAYLOAD_LINES },
  (_, index) => `client-plane demo line ${String(index + 1).padStart(2, "0")}: greetings from ${NAME}`,
).join("\n") + "\n";
const UPLOAD_NAME = "client-plane-notes.txt";

async function upload(linkId: string): Promise<string> {
  const response = await fetch(`${origin}/web/files`, {
    method: "POST",
    headers: {
      cookie: session.cookie,
      origin,
      "x-csrf-token": session.csrf,
      "x-conex-link-id": linkId,
      "x-conex-file-name": UPLOAD_NAME,
      "x-conex-file-type": "text/plain",
    },
    body: payload,
  });
  if (response.status !== 200) {
    throw new Error(`upload failed: status=${response.status} body=${await response.text()}`);
  }
  const body = (await response.json()) as { file?: { id?: string } };
  assert(body.file?.id, "upload response carries file.id");
  return body.file.id;
}

interface GroupRow {
  clientsOnline: string;
  roundTrips: string;
  filesShared: string;
  sharedBytes: string;
}

// The group row is matched on the isolation key `client/profile` returned, not
// on any text: the host never echoes the group label back in listings.
async function readStatus(groupKey: string): Promise<{
  clientsOnline: string;
  groupsOnline: string;
  group: GroupRow | undefined;
}> {
  const status = await client.listClientStatus();
  const row = (status.groups ?? []).find((entry) => entry.groupKey === groupKey);
  return {
    clientsOnline: String(status.clientsOnline),
    groupsOnline: String(status.groupsOnline),
    group: row && {
      clientsOnline: String(row.clientsOnline),
      roundTrips: String(row.roundTrips),
      filesShared: String(row.filesShared),
      sharedBytes: String(row.sharedBytes),
    },
  };
}

// ---- main -----------------------------------------------------------------

async function main(): Promise<void> {
  emit("start", { origin, group: GROUP, peer: PEER, principal: session.principalId });
  emit("session", { role: session.role, principalId: session.principalId });

  await client.connect();
  const linkId = client.linkId;
  assert(linkId, "ticket assigned this tab a linkId");
  emit("ready", { linkId });

  const profile = await client.setProfile({ displayName: NAME, group: GROUP, visible: true });
  const groupKey = profile.self?.groupKey ?? "";
  emit("profile", { displayName: profile.self?.profile?.displayName, groupKey, visible: true });

  const peer = await findPeer(10_000);
  emit("discover", { target: peer.linkId, peerName: peer.displayName });

  // ask=false: the target's SDK acknowledges on its own, so this resolves
  // without a person on the other side. reply is the acknowledgement text.
  const greeting = await client.sendHello(peer.linkId, `hello from ${NAME}`);
  assert(
    greeting.reply === "pong",
    `ask=false greeting auto-answered (reply=${JSON.stringify(greeting.reply)})`,
  );
  emit("hello", { target: peer.linkId, ask: false, reply: greeting.reply, roundTripMs: greeting.roundTripMs });

  // B's ask=true question: pushed here, answered by this process, and the
  // answer travels back inside B's sendHello result.
  const question = await nextQuestion(15_000);
  emit("hello-question", { fromName: question.fromName, text: question.text, payload: question.payload });
  assert(client.answerHello(question.replyId, ANSWER), "question answered");
  emit("hello-answered", { replyId: question.replyId, answer: ANSWER });

  const fileId = await upload(linkId);
  emit("upload", { fileId, name: UPLOAD_NAME, mime: "text/plain", bytes: payload.length });

  // Host-wide counters right after the upload: two clients online, one file
  // offered, latency measured by the hellos so far.
  const status = await readStatus(groupKey);
  assert(status.clientsOnline === "2", `clientsOnline==2 (got ${status.clientsOnline})`);
  assert(status.group, "own group has a status row");
  assert(Number(status.group!.filesShared) >= 1, `filesShared>=1 (${JSON.stringify(status.group)})`);
  assert(
    Number(status.group!.sharedBytes) >= payload.length,
    `sharedBytes>=${payload.length} (${JSON.stringify(status.group)})`,
  );
  assert(Number(status.group!.roundTrips) >= 2, `roundTrips>=2 (${JSON.stringify(status.group)})`);
  emit("status", status);

  // B's last question carries phase:"done" once it has downloaded the file and
  // asserted its own side; then A may leave, and B watches clientsOnline drop.
  const bye = await nextQuestion(30_000);
  emit("bye-received", { phase: String(bye.payload["phase"] ?? "") });
  assert(client.answerHello(bye.replyId, { bye: true }), "bye answered");

  emit("done");
  client.close();
}

main().catch((error) => {
  emit("error", { message: error instanceof Error ? error.message : String(error) });
  process.exit(1);
});
