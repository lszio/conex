#!/usr/bin/env bun
/**
 * Headless ui client B for the client-plane sample. Receiver side of the
 * client-plane flow (see README.md):
 *
 *   discover peer A -> receive A's ask=false greeting (the SDK acknowledges it
 *   automatically) -> ask A one question (ask=true) and assert the answer
 *   comes back -> wait for the host's `conex/share-changed` push when A
 *   uploads -> list + download the file over HTTP and compare bytes -> assert
 *   client/status -> tell A `phase:"done"` via one more question -> watch
 *   clientsOnline drop to 1 after A disconnects.
 *
 * Env: same contract as client-a.ts, with CONEX_NAME=client-b,
 * CONEX_TOKEN matching host.toml [[tokens]] 2, CONEX_PEER=client-a.
 */
import { ConexWsClient } from "../../sdk/typescript/src/ws-client";
import type { WebSocketLike, WsFetch } from "../../sdk/typescript/src/ws-client";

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
const NAME = requireEnv("CONEX_NAME", "client-b");
const GROUP = requireEnv("CONEX_GROUP", "dev-lounge");
const PEER = requireEnv("CONEX_PEER", "client-a");

const origin = new URL(CONEX_URL).origin;

function assert(condition: unknown, what: string): asserts condition {
  if (!condition) throw new Error(`assert failed: ${what}`);
}

function sleep(ms: number): Promise<void> {
  const { promise, resolve } = Promise.withResolvers<void>();
  setTimeout(resolve, ms);
  return promise;
}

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

const cookieFetch: WsFetch = async (input, init = {}) => {
  const headers = new Headers(init.headers);
  headers.set("cookie", session.cookie);
  headers.set("origin", origin);
  return fetch(input, { ...init, headers });
};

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

function defer<T>(): { promise: Promise<T>; resolve: (value: T) => void } {
  const { promise, resolve } = Promise.withResolvers<T>();
  return { promise, resolve };
}

// The share-changed push A's upload triggers (same group, actor excluded).
const shareChanged = defer<Record<string, unknown>>();
client.onNotification((notification) => {
  if (notification.method === "conex/share-changed") {
    shareChanged.resolve(notification.params);
  }
});

// A's bare greeting arrives here after the SDK already answered it.
const greeted = defer<{ fromName: string; text: string }>();
client.onHello((hello) => {
  if (!hello.ask) greeted.resolve({ fromName: hello.fromName, text: hello.text });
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

async function withTimeout<T>(promise: Promise<T>, timeoutMs: number, what: string): Promise<T> {
  let timer: ReturnType<typeof setTimeout> | undefined;
  try {
    return await Promise.race([
      promise,
      new Promise<never>((_, reject) => {
        timer = setTimeout(() => reject(new Error(`${what} within ${timeoutMs}ms`)), timeoutMs);
      }),
    ]);
  } finally {
    if (timer) clearTimeout(timer);
  }
}

interface ShareRow {
  id: string;
  name: string;
  size: string;
  ownerName: string;
}

async function listFiles(linkId: string): Promise<ShareRow[]> {
  const response = await fetch(`${origin}/web/files`, {
    headers: { cookie: session.cookie, origin, "x-conex-link-id": linkId },
  });
  if (response.status !== 200) {
    throw new Error(`list files failed: status=${response.status}`);
  }
  const body = (await response.json()) as { files?: ShareRow[] };
  return body.files ?? [];
}

async function download(fileId: string, linkId: string): Promise<Uint8Array> {
  const url = new URL(`${origin}/web/files/download`);
  url.searchParams.set("id", fileId);
  url.searchParams.set("linkId", linkId);
  const response = await fetch(url, { headers: { cookie: session.cookie, origin } });
  if (response.status !== 200) {
    throw new Error(`download failed: status=${response.status}`);
  }
  return new Uint8Array(await response.arrayBuffer());
}

interface GroupRow {
  clientsOnline: string;
  roundTrips: string;
  filesShared: string;
  sharedBytes: string;
}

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

async function waitForStatus(
  groupKey: string,
  timeoutMs: number,
  predicate: (status: { clientsOnline: string; group: GroupRow | undefined }) => boolean,
): Promise<{ clientsOnline: string; groupsOnline: string; group: GroupRow | undefined }> {
  const deadline = Date.now() + timeoutMs;
  let last: { clientsOnline: string; groupsOnline: string; group: GroupRow | undefined } | undefined;
  while (Date.now() < deadline) {
    last = await readStatus(groupKey);
    if (predicate(last)) return last;
    await sleep(250);
  }
  throw new Error(`status never matched within ${timeoutMs}ms: ${JSON.stringify(last)}`);
}

// ---- main -----------------------------------------------------------------

async function main(): Promise<void> {
  emit("start", { origin, group: GROUP, peer: PEER, principal: session.principalId });
  emit("session", { role: session.role, principalId: session.principalId });

  await client.connect();
  assert(client.linkId, "ticket assigned this tab a linkId");
  emit("ready", { linkId: client.linkId });

  const profile = await client.setProfile({ displayName: NAME, group: GROUP, visible: true });
  const groupKey = profile.self?.groupKey ?? "";
  emit("profile", { displayName: profile.self?.profile?.displayName, groupKey, visible: true });

  const peer = await findPeer(10_000);
  emit("discover", { target: peer.linkId, peerName: peer.displayName });

  // A greets first (ask=false); the acknowledgement was automatic, so this
  // listener only records that the greeting arrived.
  const hello = await withTimeout(greeted.promise, 15_000, "no greeting from peer");
  emit("hello-received", { fromName: hello.fromName, text: hello.text, ask: false });

  // ask=true: A's SDK will not acknowledge for its page, so the answer B gets
  // back is the one A's process actually supplied.
  const QUESTION = { ready: "status?", askedBy: NAME };
  const question = await client.sendHello(peer.linkId, "what is your status?", QUESTION);
  assert(
    question.answer && question.answer["answeredBy"] === PEER,
    `answer came back from A (${JSON.stringify(question.answer)})`,
  );
  emit("hello-question", {
    target: peer.linkId,
    ask: true,
    answer: question.answer,
    roundTripMs: question.roundTripMs,
  });

  // A answers the question and then offers a file; the host pushes
  // conex/share-changed to every other link in the group (never to the actor).
  await withTimeout(shareChanged.promise, 30_000, "no share-changed push");
  emit("share-changed", {});

  const files = await withTimeout(
    (async () => {
      for (;;) {
        const rows = await listFiles(client.linkId!);
        if (rows.length > 0) return rows;
        await sleep(300);
      }
    })(),
    15_000,
    "group listing stayed empty",
  );
  const row = files[0];
  emit("files-listed", { count: files.length, fileId: row.id, name: row.name, owner: row.ownerName, size: row.size });

  const bytes = await download(row.id, client.linkId!);
  // The payload both sides derive from the same recipe (client-a.ts): 48
  // deterministic lines naming the sender. B compares byte-for-byte.
  const expected = new TextEncoder().encode(
    Array.from(
      { length: 48 },
      (_, index) => `client-plane demo line ${String(index + 1).padStart(2, "0")}: greetings from ${PEER}`,
    ).join("\n") + "\n",
  );
  const matches = bytes.length === expected.length && bytes.every((byte, index) => byte === expected[index]);
  assert(matches, `downloaded bytes match A's upload (${bytes.length} vs ${expected.length})`);
  emit("downloaded", { fileId: row.id, bytes: bytes.length, matches: true });

  const status = await readStatus(groupKey);
  assert(status.clientsOnline === "2", `clientsOnline==2 (got ${status.clientsOnline})`);
  assert(status.group, "own group has a status row");
  assert(Number(status.group!.filesShared) >= 1, `filesShared>=1 (${JSON.stringify(status.group)})`);
  assert(Number(status.group!.sharedBytes) >= bytes.length, `sharedBytes>=${bytes.length}`);
  assert(Number(status.group!.roundTrips) >= 2, `roundTrips>=2 (${JSON.stringify(status.group)})`);
  emit("status", status);

  // Release A: its last question is the bye signal. When A closes, its file
  // row goes with it (items live only while the owner is connected) and the
  // host-wide count drops to 1.
  const bye = await client.sendHello(peer.linkId, "done", { phase: "done" });
  assert(bye.answer && bye.answer["bye"] === true, `A confirmed bye (${JSON.stringify(bye.answer)})`);
  emit("bye-sent", { target: peer.linkId });

  // A's disconnect drops both its link and its file rows; wait for the pair
  // in one predicate so the assertion never races the reclaim.
  const after = await waitForStatus(
    groupKey,
    15_000,
    (current) => current.clientsOnline === "1" && Number(current.group?.filesShared) === 0,
  );
  emit("peer-gone", { clientsOnline: after.clientsOnline, filesShared: after.group!.filesShared });

  emit("done");
  client.close();
}

main().catch((error) => {
  emit("error", { message: error instanceof Error ? error.message : String(error) });
  process.exit(1);
});
