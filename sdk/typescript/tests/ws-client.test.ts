import { expect, test } from "bun:test";

import { ConexWsClient, type WebSocketLike } from "../src/ws-client";
import type { CapabilityContract, ModuleProvider } from "../src/capability";
import { PROVIDER_METHODS } from "../src/capability";
import { isUlid } from "../src/s1-wire";

const limits = { maxFrameBytes: 1_048_576, maxInflight: 4, maxQueuedBytes: 8_388_608, timeoutMs: 8_000 };

class FakeWebSocket implements WebSocketLike {
  static instances: FakeWebSocket[] = [];
  onopen: (() => void) | null = null;
  onmessage: ((event: { data: unknown }) => void) | null = null;
  onerror: (() => void) | null = null;
  onclose: (() => void) | null = null;
  readonly sent: string[] = [];
  // S1 clients refuse sockets without a finite bufferedAmount.
  bufferedAmount = 0;
  readyState = 0;

  constructor(readonly url: string) {
    FakeWebSocket.instances.push(this);
  }

  open(): void {
    this.readyState = 1;
    this.onopen?.();
  }

  send(data: string): void {
    this.sent.push(data);
  }

  close(): void {
    this.readyState = 3;
    this.onclose?.();
  }

  receive(value: unknown): void {
    this.onmessage?.({ data: typeof value === "string" ? JSON.stringify(value) : JSON.stringify(value) });
  }

  disconnect(): void {
    this.readyState = 3;
    this.onclose?.();
  }
}

function helloResult() {
  return {
    negotiationId: "neg-1",
    profileId: "conex-jsonrpc2-wss",
    plane: "broker",
    provides: ["endpoint/list", "source/list", "source/read", "source/search"],
    requires: [],
    limits,
    linkIdentity: { linkId: "link-1", peerId: "host", tenantId: "tenant-a" },
  };
}

function respondHandshake(socket: FakeWebSocket): void {
  socket.open();
  const hello = JSON.parse(socket.sent[0]);
  socket.receive({ jsonrpc: "2.0", id: hello.id, result: helloResult() });
  const ready = JSON.parse(socket.sent[1]);
  socket.receive({ jsonrpc: "2.0", id: ready.id, result: helloResult() });
}

function fetchStub() {
  const calls: Array<{ url: string; init?: RequestInit }> = [];
  const fetchImpl = async (url: string | URL, init?: RequestInit): Promise<Response> => {
    calls.push({ url: String(url), init });
    return new Response(JSON.stringify({ ticket: `ticket-${calls.length}`, expiresAt: Date.now() + 30_000 }), {
      status: 201,
      headers: { "content-type": "application/json" },
    });
  };
  return { calls, fetchImpl };
}

test("connect performs ticket handshake and routes endpoint/source requests", async () => {
  FakeWebSocket.instances = [];
  const { calls, fetchImpl } = fetchStub();
  const client = new ConexWsClient({
    origin: "https://host.example",
    csrfToken: "csrf-1",
    fetch: fetchImpl,
    WebSocket: FakeWebSocket,
    reconnect: false,
  });
  const events: unknown[] = [];
  client.onEvent((event) => events.push(event));
  const socketReady = new Promise<void>((resolve) => {
    client.onEvent((event) => {
      if (event.phase === "negotiating") resolve();
    });
  });
  const connecting = client.connect();
  await socketReady;
  const socket = FakeWebSocket.instances[0];
  respondHandshake(socket);
  await connecting;

  expect(client.state).toBe("ready");
  expect(calls[0].init?.credentials).toBe("include");
  expect(new Headers(calls[0].init?.headers).get("x-csrf-token")).toBe("csrf-1");
  expect(client.negotiation).toMatchObject({
    negotiationId: "neg-1",
    profileId: "conex-jsonrpc2-wss",
    plane: "broker",
    provides: ["endpoint/list", "source/list", "source/read", "source/search"],
    linkIdentity: { linkId: "link-1", peerId: "host", tenantId: "tenant-a" },
  });
  expect(socket.url).toBe("wss://host.example/wss?ticket=ticket-1");

  const endpointCall = client.listEndpoints({ limit: 10 });
  const endpointRequest = JSON.parse(socket.sent[2]);
  socket.receive({ jsonrpc: "2.0", id: endpointRequest.id, result: { endpoints: [] } });
  expect(await endpointCall).toEqual({ endpoints: [] });

  const readCall = client.read("notes", { resourceId: "hello.md" });
  const readRequest = JSON.parse(socket.sent[3]);
  expect(readRequest.method).toBe("source/read");
  expect(readRequest.params.input).toEqual({ resourceId: "hello.md" });
  socket.receive({ jsonrpc: "2.0", id: readRequest.id, result: { text: "hello", cid: "cid-1" } });
  expect(await readCall).toEqual({ text: "hello", cid: "cid-1" });

  expect(JSON.stringify(events)).not.toContain("ticket-1");
  client.close();
});

test("close rejects pending business calls", async () => {
  FakeWebSocket.instances = [];
  const { fetchImpl } = fetchStub();
  const client = new ConexWsClient({ origin: "https://host.example", fetch: fetchImpl, WebSocket: FakeWebSocket, reconnect: false });
  const socketReady = new Promise<void>((resolve) => {
    client.onEvent((event) => {
      if (event.phase === "negotiating") resolve();
    });
  });
  const connecting = client.connect();
  await socketReady;
  respondHandshake(FakeWebSocket.instances[0]);
  await connecting;

  const pending = client.read("notes", { resourceId: "never" });
  client.close();
  await expect(pending).rejects.toMatchObject({ code: -32011 });
  expect(client.state).toBe("closed");
});

test("reconnect gets a fresh ticket and restores ready state", async () => {
  FakeWebSocket.instances = [];
  const { calls, fetchImpl } = fetchStub();
  const client = new ConexWsClient({
    origin: "https://host.example",
    fetch: fetchImpl,
    WebSocket: FakeWebSocket,
    reconnect: true,
  });
  const socketReady = new Promise<void>((resolve) => {
    client.onEvent((event) => {
      if (event.phase === "negotiating") resolve();
    });
  });
  const connecting = client.connect();
  await socketReady;
  respondHandshake(FakeWebSocket.instances[0]);
  await connecting;
  FakeWebSocket.instances[0].disconnect();

  const reconnecting = new Promise<void>((resolve) => {
    client.onEvent((event) => {
      if (event.phase === "negotiating" && FakeWebSocket.instances.length === 2) resolve();
    });
  });
  await reconnecting;
  expect(calls.length).toBe(2);
  const replacement = FakeWebSocket.instances[1];
  respondHandshake(replacement);
  await Promise.resolve();
  expect(client.state).toBe("ready");
  expect(replacement.url).toBe("wss://host.example/wss?ticket=ticket-2");
  client.close();
});


test("listConnections sends connection/list over the ready link", async () => {
  FakeWebSocket.instances = [];
  const { fetchImpl } = fetchStub();
  const client = new ConexWsClient({
    origin: "https://host.example",
    fetch: fetchImpl,
    WebSocket: FakeWebSocket,
    reconnect: false,
  });
  const socketReady = new Promise<void>((resolve) => {
    client.onEvent((event) => {
      if (event.phase === "negotiating") resolve();
    });
  });
  const connecting = client.connect();
  await socketReady;
  respondHandshake(FakeWebSocket.instances[0]);
  await connecting;
  expect(client.state).toBe("ready");

  const listPromise = client.listConnections({});
  const sent = JSON.parse(FakeWebSocket.instances[0].sent.at(-1)!);
  expect(sent.method).toBe("connection/list");
  expect(sent.params.input).toEqual({});

  FakeWebSocket.instances[0].receive({
    jsonrpc: "2.0",
    id: sent.id,
    result: {
      browserLinks: [
        {
          linkId: "abc12345",
          principalId: "alice",
          tenantId: "tenant-a",
          connectedAtMs: "1700000000000",
          lastSeenAtMs: "1700000000000",
          ticketsIssued: "1",
          callsTotal: "0",
          callsInFlight: "0",
        },
      ],
      agentLinks: [],
    },
  });
  const result = await listPromise;
  expect(result.browserLinks?.[0]?.linkId).toBe("abc12345");
  expect(result.browserLinks?.[0]?.principalId).toBe("alice");
  client.close();
});

test("client methods issue the right envelopes", async () => {
  FakeWebSocket.instances = [];
  const { fetchImpl } = fetchStub();
  const client = new ConexWsClient({
    origin: "https://host.example",
    csrfToken: "csrf-1",
    fetch: fetchImpl,
    WebSocket: FakeWebSocket,
    reconnect: false,
  });
  const connecting = client.connect();
  await new Promise<void>((resolve) => client.onEvent((e) => { if (e.phase === "negotiating") resolve(); }));
  const socket = FakeWebSocket.instances[0];
  respondHandshake(socket);
  await connecting;

  const listed = client.listClients();
  const listFrame = JSON.parse(socket.sent.at(-1)!);
  expect(listFrame.method).toBe("client/list");
  socket.receive({ jsonrpc: "2.0", id: listFrame.id, result: { clients: [] } });
  expect((await listed).clients).toEqual([]);

  const profiled = client.setProfile({ displayName: "alice", group: "team", visible: false });
  const profileFrame = JSON.parse(socket.sent.at(-1)!);
  expect(profileFrame.method).toBe("client/profile");
  // The profile must ride inside `input`, like every other business call.
  expect(profileFrame.params.input.profile).toEqual({ displayName: "alice", group: "team", visible: false });
  socket.receive({ jsonrpc: "2.0", id: profileFrame.id, result: { self: { linkId: "link-1" } } });
  expect((await profiled).self?.linkId).toBe("link-1");

  const greeted = client.sendHello("link-2", "hi");
  const helloFrame = JSON.parse(socket.sent.at(-1)!);
  expect(helloFrame.method).toBe("client/hello");
  expect(helloFrame.params.input).toEqual({ targetLinkId: "link-2", text: "hi" });
  socket.receive({ jsonrpc: "2.0", id: helloFrame.id, result: { targetLinkId: "link-2", roundTripMs: "7", reply: "pong" } });
  expect(await greeted).toMatchObject({ reply: "pong" });
});

test("a pushed client hello is answered with a pong before listeners run", async () => {
  FakeWebSocket.instances = [];
  const { fetchImpl } = fetchStub();
  const client = new ConexWsClient({
    origin: "https://host.example",
    csrfToken: "csrf-1",
    fetch: fetchImpl,
    WebSocket: FakeWebSocket,
    reconnect: false,
  });
  const connecting = client.connect();
  await new Promise<void>((resolve) => client.onEvent((e) => { if (e.phase === "negotiating") resolve(); }));
  const socket = FakeWebSocket.instances[0];
  respondHandshake(socket);
  await connecting;

  const seen: string[] = [];
  client.onHello((hello) => seen.push(hello.fromName || "(no name)"));

  const before = socket.sent.length;
  // A server-initiated frame carries no id: it is a notification.
  socket.receive({
    jsonrpc: "2.0",
    method: "conex/client-hello",
    params: { replyId: "9", from: "link-2", fromName: "alice", text: "hello" },
  });

  const pongs = socket.sent.slice(before).map((raw) => JSON.parse(raw));
  expect(pongs).toHaveLength(1);
  expect(pongs[0]).toMatchObject({
    jsonrpc: "2.0",
    method: "conex/client-pong",
    params: { replyId: "9", reply: "pong" },
  });
  // No id: a request would make the host wait for a response that never comes.
  expect(pongs[0].id).toBeUndefined();
  // The host resolves the sender's link to a display name, so a client that
  // never chose one is still greeted by something readable.
  expect(seen).toEqual(["alice"]);
});

// ---- S1 bootstrap alignment (刀8a: Rust core 为权威) --------------------

const s1Limits = {
  maxFrameBytes: 262_144, maxInflight: 16, maxQueuedBytes: 1_048_576,
  timeoutMs: 5_000, maxSubscriptions: 16, maxModules: 16,
};
const serverProvides = [
  "module/list", "module/invoke", "module/cancel",
  "state/subscribe", "state/unsubscribe", "module/register", "module/unregister",
];
const alignedContract: CapabilityContract = {
  contractId: "test.counter",
  methods: {
    add: { execution: "non_replayable", input: (value) => value, output: (value) => value },
    read: { execution: "read_only", input: (value) => value, output: (value) => value },
  },
  states: { value: { input: (value) => value, value: (value) => value } },
};
const alignedProvider: ModuleProvider = {
  module: { spaceId: "test", providerEndpointId: "aligned", integrationId: "integration", contractId: "test.counter" },
  handlers: {},
  states: {},
  authorize: () => false,
};

function s1HelloResult() {
  return {
    bindingId: "01ARZ3NDEKTSV4RRFFQ69G5FAW",
    expiresInMs: 0,
    profileId: "conex-jsonrpc2-wss",
    plane: "PLANE_BROKER",
    provides: serverProvides,
    limits: s1Limits,
  };
}

function s1ReadyResult(limits: unknown) {
  return {
    negotiationId: "01ARZ3NDEKTSV4RRFFQ69G5FAW",
    profileId: "conex-jsonrpc2-wss",
    plane: "PLANE_BROKER",
    provides: serverProvides,
    limits,
    linkIdentity: { linkId: "01ARZ3NDEKTSV4RRFFQ69G5FAV", peerId: "host", tenantId: "tenant-a" },
  };
}

test("s1 ready lowers the server offer by the client ceilings and reuses the hello id", async () => {
  FakeWebSocket.instances = [];
  const { fetchImpl } = fetchStub();
  const client = new ConexWsClient({
    origin: "https://host.example",
    fetch: fetchImpl,
    WebSocket: FakeWebSocket,
    reconnect: false,
    capabilities: {
      contracts: [alignedContract],
      providers: [alignedProvider],
      limits: { maxFrameBytes: 131_072, timeoutMs: 4_000 },
    },
  });
  const connecting = client.connect();
  await new Promise<void>((resolve) => client.onEvent((e) => { if (e.phase === "negotiating") resolve(); }));
  const socket = FakeWebSocket.instances[0];
  socket.open();
  const hello = JSON.parse(socket.sent[0]);
  expect(isUlid(hello.id)).toBe(true);
  socket.receive({ jsonrpc: "2.0", id: hello.id, result: s1HelloResult() });
  const ready = JSON.parse(socket.sent[1]);
  // p0-wire §1: the ready request reuses the hello result's id instead of
  // minting a second ULID (Rust core parity).
  expect(ready.id).toBe(hello.id);
  // lower_limits(client, offer): the client ceilings win, everything else
  // passes the offer through unchanged.
  expect(ready.params.limits).toEqual({
    maxFrameBytes: 131_072, maxInflight: 16, maxQueuedBytes: 1_048_576,
    timeoutMs: 4_000, maxSubscriptions: 16, maxModules: 16,
  });
  // The ready declaration is the client's own capability set.
  expect(ready.params.provides).toEqual([...PROVIDER_METHODS]);
  // The server echoes the reused id; the handshake completes.
  socket.receive({ jsonrpc: "2.0", id: ready.id, result: s1ReadyResult(ready.params.limits) });
  await connecting;
  expect(client.state).toBe("ready");
});

test("a ready result with an unrelated id is rejected", async () => {
  FakeWebSocket.instances = [];
  const { fetchImpl } = fetchStub();
  const client = new ConexWsClient({
    origin: "https://host.example",
    fetch: fetchImpl,
    WebSocket: FakeWebSocket,
    reconnect: false,
    capabilities: {
      contracts: [alignedContract],
      providers: [alignedProvider],
      limits: { maxFrameBytes: 131_072, timeoutMs: 4_000 },
    },
  });
  const connecting = client.connect();
  await new Promise<void>((resolve) => client.onEvent((e) => { if (e.phase === "negotiating") resolve(); }));
  const socket = FakeWebSocket.instances[0];
  socket.open();
  const hello = JSON.parse(socket.sent[0]);
  socket.receive({ jsonrpc: "2.0", id: hello.id, result: s1HelloResult() });
  const ready = JSON.parse(socket.sent[1]);
  expect(ready.id).toBe(hello.id);
  // A different ULID is not the reply to our ready (Rust core parity:
  // ReadyResultIdMismatch).
  socket.receive({ jsonrpc: "2.0", id: "01ARZ3NDEKTSV4RRFFQ69G5FBB", result: s1ReadyResult(ready.params.limits) });
  await expect(connecting).rejects.toMatchObject({ code: -32600 });
});

test("s1 ready frame matches the rust core for the same input", async () => {
  // 刀8a 对齐断言(两侧同输入同帧):与 crates/conex-core/src/transport_ws/mod.rs
  // 的 s1_ready_frame_matches_ts_for_same_input 共享同一输入与期待帧;刀8b 把
  // 字面量提升为共享向量文件。
  FakeWebSocket.instances = [];
  const { fetchImpl } = fetchStub();
  const client = new ConexWsClient({
    origin: "https://host.example",
    fetch: fetchImpl,
    WebSocket: FakeWebSocket,
    reconnect: false,
    capabilities: {
      contracts: [alignedContract],
      providers: [alignedProvider],
      limits: { maxFrameBytes: 131_072, timeoutMs: 4_000 },
    },
  });
  const connecting = client.connect();
  await new Promise<void>((resolve) => client.onEvent((e) => { if (e.phase === "negotiating") resolve(); }));
  const socket = FakeWebSocket.instances[0];
  socket.open();
  const hello = JSON.parse(socket.sent[0]);
  socket.receive({ jsonrpc: "2.0", id: hello.id, result: s1HelloResult() });
  const ready = JSON.parse(socket.sent[1]);
  expect(ready).toEqual({
    jsonrpc: "2.0",
    id: hello.id,
    method: "conex/ready",
    params: {
      negotiationId: "01ARZ3NDEKTSV4RRFFQ69G5FAW",
      profileId: "conex-jsonrpc2-wss",
      plane: "broker",
      provides: [...PROVIDER_METHODS],
      limits: {
        maxFrameBytes: 131_072, maxInflight: 16, maxQueuedBytes: 1_048_576,
        timeoutMs: 4_000, maxSubscriptions: 16, maxModules: 16,
      },
    },
  });
  socket.receive({ jsonrpc: "2.0", id: ready.id, result: s1ReadyResult(ready.params.limits) });
  await connecting;
  expect(client.state).toBe("ready");
  client.close();
});
