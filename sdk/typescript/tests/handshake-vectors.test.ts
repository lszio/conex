//! 刀8b C2:共享握手向量 `conformance/vectors/p0/handshake.json` 的 TS 消费方。
//!
//! 用假 WS server 逐条重放 client 侧用例(`side === "client"`)的 server 帧,
//! 与 ConexWsClient 实际发出的帧对断言;server 侧用例由 Rust 消费方
//! (`crates/conex-core/tests/handshake_vectors.rs`)驱动。向量内容由真实
//! Rust core 状态机生成(`@helloId` 占位符在本测试里替换为 SDK 实际铸造的
//! id),本测试禁止手编帧。
//!
//! 断言覆盖:合法 legacy + S1 握手全流程、ready id 复用、lowered limits、
//! 非法 id / 非 ULID binding / 抬升 limits 的拒绝(TS 拒绝统一落
//! ConexError code -32600,与 Rust `BootstrapError` 变体名的映射见向量文件
//! `conventions.errors`)。

import { expect, test } from "bun:test";
import { readFileSync } from "node:fs";

import { ConexWsClient, type WebSocketLike } from "../src/ws-client";
import type { CapabilityContract, ModuleProvider } from "../src/capability";
import { PROVIDER_METHODS } from "../src/capability";

const vectorsUrl = new URL("../../../conformance/vectors/p0/handshake.json", import.meta.url);
const vectors = JSON.parse(readFileSync(vectorsUrl, "utf8")) as HandshakeVectors;

interface HandshakeVectors {
  title: string;
  cases: HandshakeCase[];
}

interface Frame {
  jsonrpc?: string;
  id?: unknown;
  method?: string;
  params?: Record<string, unknown>;
  result?: Record<string, unknown>;
}

interface StepOut {
  kind: "frame" | "complete" | "error";
  frame?: Frame;
  error?: string;
  message?: string;
}

interface HandshakeStep {
  in: Frame;
  out: StepOut;
}

interface HandshakeCase {
  name: string;
  side: "server" | "client";
  mode: "legacy" | "s1";
  setup: {
    helloId?: string;
    profile?: string;
    plane?: string;
    provides?: string[];
    requires?: string[];
    clientLimits?: Record<string, number> | null;
  };
  steps: HandshakeStep[];
}

class FakeWebSocket implements WebSocketLike {
  static instances: FakeWebSocket[] = [];
  onopen: (() => void) | null = null;
  onmessage: ((event: { data: unknown }) => void) | null = null;
  onerror: (() => void) | null = null;
  onclose: (() => void) | null = null;
  readonly sent: string[] = [];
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
    this.onmessage?.({ data: JSON.stringify(value) });
  }

  disconnect(): void {
    this.readyState = 3;
    this.onclose?.();
  }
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

/** 把 `@helloId` 占位符替换为 SDK 实际铸造的 id(向量约定见文件头)。 */
function resolveHelloId<T>(value: T, helloId: string): T {
  if (typeof value === "string") return (value === "@helloId" ? helloId : value) as T;
  if (Array.isArray(value)) return value.map((entry) => resolveHelloId(entry, helloId)) as T;
  if (value && typeof value === "object") {
    return Object.fromEntries(
      Object.entries(value).map(([key, entry]) => [key, resolveHelloId(entry, helloId)]),
    ) as T;
  }
  return value;
}

// S1 用例的 capabilities 夹具(与 ws-client.test.ts 的对齐断言同形)。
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

const clientCases = vectors.cases.filter((c) => c.side === "client");

test("shared handshake vectors drive the TS client", async () => {
  expect(clientCases.length).toBeGreaterThan(0);
  const names: string[] = [];
  for (const c of clientCases) {
    names.push(c.name);
    FakeWebSocket.instances = [];
    const { fetchImpl } = fetchStub();
    const client = new ConexWsClient({
      origin: "https://host.example",
      fetch: fetchImpl,
      WebSocket: FakeWebSocket,
      reconnect: false,
      ...(c.mode === "s1"
        ? {
            capabilities: {
              contracts: [alignedContract],
              providers: [alignedProvider],
              limits: {
                maxFrameBytes: c.setup.clientLimits?.maxFrameBytes,
                timeoutMs: c.setup.clientLimits?.timeoutMs,
              },
            },
          }
        : {}),
    });
    const connecting = client.connect();
    await new Promise<void>((resolve) => client.onEvent((e) => { if (e.phase === "negotiating") resolve(); }));
    const socket = FakeWebSocket.instances[0];
    socket.open();
    const hello = JSON.parse(socket.sent[0]) as Frame;
    const helloId = hello.id;
    expect(typeof helloId).toBe("string");
    // 向量 setup 与 SDK 实际 hello 帧的交叉断言(provides/profile;requires
    // 来自 TS 自己的 CapabilitySession,与 Rust 客户端声明不同,不属帧契约)。
    expect(hello.method).toBe("conex/hello");
    expect(hello.params?.profileId).toBe(c.setup.profile);
    expect(hello.params?.provides).toEqual(c.setup.provides);
    // S1 模式的客户端 provides 就是 PROVIDER_METHODS,与向量生成源一致。
    if (c.mode === "s1") expect(c.setup.provides).toEqual([...PROVIDER_METHODS]);

    for (const [index, step] of c.steps.entries()) {
      socket.receive(resolveHelloId(step.in, helloId as string));
      if (step.out.kind === "frame") {
        const sent = JSON.parse(socket.sent.at(-1)!) as Frame;
        expect(sent, `${c.name} step ${index} frame`).toEqual(resolveHelloId(step.out.frame!, helloId as string));
      } else if (step.out.kind === "complete") {
        await connecting;
        expect(client.state, `${c.name} final state`).toBe("ready");
        client.close();
      } else {
        // Rust 向量的 error 变体在 TS 侧统一落握手拒绝(-32600)。
        await expect(connecting, `${c.name} step ${index} rejected`).rejects.toMatchObject({ code: -32600 });
      }
    }
  }
  // 覆盖面自检:合法 legacy+S1 全流程、ready id 复用(id 复用含在
  // legacy/s1 accept 用例的帧断言里)、lowered limits(S1 accept)、非法 id
  // 拒绝、非 ULID binding、抬升 limits。
  expect(names).toEqual([
    "legacy_client_handshake_accepts",
    "s1_client_handshake_lowers_limits_and_reuses_id",
    "legacy_client_rejects_hello_result_id_mismatch",
    "legacy_client_rejects_ready_result_id_mismatch",
    "s1_client_rejects_non_ulid_binding",
    "s1_client_rejects_raised_ready_result_limits",
  ]);
});

test("vector s1 ready frame pins the reused id and lowered limits", async () => {
  // 显式钉住刀8a 对齐场景的两条核心断言(而非只靠整体帧比较)。
  const s1 = clientCases.find((c) => c.name === "s1_client_handshake_lowers_limits_and_reuses_id");
  expect(s1).toBeDefined();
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
      limits: {
        maxFrameBytes: s1!.setup.clientLimits?.maxFrameBytes,
        timeoutMs: s1!.setup.clientLimits?.timeoutMs,
      },
    },
  });
  const connecting = client.connect();
  await new Promise<void>((resolve) => client.onEvent((e) => { if (e.phase === "negotiating") resolve(); }));
  const socket = FakeWebSocket.instances[0];
  socket.open();
  const hello = JSON.parse(socket.sent[0]) as Frame;
  socket.receive(resolveHelloId(s1!.steps[0]!.in, hello.id as string));
  const ready = JSON.parse(socket.sent[1]) as Frame;
  // ready id 复用 hello id(向量约定 @helloId 落在同一个值上)。
  expect(ready.id).toBe(hello.id);
  expect(ready.params?.limits).toEqual(s1!.steps[0]!.out.frame!.params!.limits);
  // 向量期待帧里的 id 占位符解析后就是 hello id。
  const expected = resolveHelloId(s1!.steps[0]!.out.frame, hello.id as string) as Frame;
  expect(expected.id).toBe(hello.id);
  socket.receive(resolveHelloId(s1!.steps[1]!.in, hello.id as string));
  await connecting;
  expect(client.state).toBe("ready");
  client.close();
});
