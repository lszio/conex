export * from "./generated/protocol";

import type {
  ChatRequest,
  NodeDescriptor,
  SystemMetrics,
} from "./generated/protocol";

export interface ConexHubOptions {
  baseUrl: string;
  apiKey?: string;
}

/**
 * Minimal, zero-dependency TypeScript client for Conex Hub & Direct Node APIs.
 * All wire and domain types are auto-generated directly from `conex-proto`.
 */
export class ConexClient {
  private readonly baseUrl: string;
  private readonly apiKey?: string;

  constructor(options: ConexHubOptions) {
    this.baseUrl = options.baseUrl.replace(/\/+$/, "");
    this.apiKey = options.apiKey;
  }

  async directory(): Promise<NodeDescriptor[]> {
    const res = await fetch(`${this.baseUrl}/api/directory`);
    if (!res.ok) throw new Error(`directory failed: ${res.status}`);
    return (await res.json()) as NodeDescriptor[];
  }

  async call<TRes = unknown>(
    nodeId: string,
    capability: string,
    input: unknown = {},
  ): Promise<TRes> {
    const res = await fetch(
      `${this.baseUrl}/api/nodes/${encodeURIComponent(nodeId)}/call/${capability}`,
      {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify(input),
      },
    );
    if (!res.ok) throw new Error(`call ${capability} failed: ${res.status}`);
    return (await res.json()) as TRes;
  }

  async metrics(nodeId: string): Promise<SystemMetrics> {
    return this.call<SystemMetrics>(nodeId, "metrics/snapshot", {});
  }

  async *streamChat(req: ChatRequest): AsyncGenerator<string> {
    const headers: Record<string, string> = {
      "Content-Type": "application/json",
    };
    if (this.apiKey) headers["Authorization"] = `Bearer ${this.apiKey}`;
    const res = await fetch(`${this.baseUrl}/v1/chat/completions`, {
      method: "POST",
      headers,
      body: JSON.stringify({ ...req, stream: true }),
    });
    if (!res.ok || !res.body) {
      throw new Error(`chat stream failed: ${res.status}`);
    }
    const reader = res.body.getReader();
    const decoder = new TextDecoder();
    let buffer = "";
    while (true) {
      const { done, value } = await reader.read();
      if (done) break;
      buffer += decoder.decode(value, { stream: true });
      const lines = buffer.split("\n");
      buffer = lines.pop() ?? "";
      for (const line of lines) {
        if (!line.startsWith("data: ")) continue;
        const payload = line.slice(6).trim();
        if (payload === "[DONE]") return;
        const parsed = JSON.parse(payload);
        const delta = parsed?.choices?.[0]?.delta?.content;
        if (typeof delta === "string" && delta.length > 0) {
          yield delta;
        }
      }
    }
  }
}
