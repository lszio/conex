# conex

**connect + nexus —— 私有、分布式、可组合的 Rust 能力框架**

Conex 把分散在不同设备与私网中的服务抽象为强类型能力（Capability），通过统一的协议、中间件管线与协议翻译边缘（Bridges），让模块可以自由组合，并被 Web、Emacs、MCP 客户端以及 OpenAI 兼容工具统一消费。

## 核心特性

- **自治节点 + 轻量协调 Hub**：私网节点主动建立出站 WebSocket 接入 Hub，无需公网入站端口；Hub 宕机时节点本地运行与直连访问不受影响。
- **三种正交能力原语**：原生支持 `Call`（单次调用）、`Stream`（带背压与取消的流式推送）与 `Watch`（快照 + 游标增量订阅）。
- **Rust-First 单一类型源**：无需 `.proto` 与外部代码生成工具链；Rust 结构体通过 `serde` + `schemars` + `ts-rs` 同时驱动运行时编解码、JSON Schema 与 TypeScript 类型导出。
- **组合闭包与中间件管线**：模块可通过 `CallContext::call_local` 组合本地能力并再导出，同时严格继承 `direct-only` / `relay-allowed` 与脱敏审计策略。
- **协议翻译边缘（Bridges）**：内置 OpenAI 兼容 `/v1` 真流式 SSE 网关与 MCP（Model Context Protocol）JSON-RPC 工具桥接。
- **诚实失败模型**：显式区分 `Unauthorized`、`Forbidden`、`Busy`、`Stale`、`ResyncRequired`、`OutcomeUnknown`，不自动重放副作用操作。

## 快速体验

一条命令启动完整演示栈（1 个 Hub + 2 个自治节点：流式 LLM、Agent、真实 Linux 指标、直连隔离，并自带内嵌 Web 工作台）：

```bash
cargo run -p conex-demo
```

打开 `http://127.0.0.1:8787/` 即可使用工作台，或直接通过命令测试：

```bash
# 查看在线节点与能力目录
curl http://127.0.0.1:8787/api/directory

# OpenAI 兼容真流式 SSE 调用
curl -N http://127.0.0.1:8787/v1/chat/completions \
  -H 'Authorization: Bearer demo-api-key' \
  -H 'Content-Type: application/json' \
  -d '{"model":"demo-model","stream":true,"messages":[{"role":"user","content":"hello conex"}]}'

# MCP 工具自动发现（基于 schemars 自动生成 inputSchema）
curl http://127.0.0.1:8787/mcp \
  -H 'Content-Type: application/json' \
  -d '{"jsonrpc":"2.0","id":1,"method":"tools/list"}'
```

导出 TypeScript 类型与 JSON Schema、运行全工作区测试：

```bash
cargo run -p conex-proto --bin export_schema
cargo test --workspace
```

## 工作区结构

| 目录 | 职责 |
|---|---|
| `crates/conex-proto` | 唯一类型源：Wire 帧、错误码、Grant、能力描述符、领域 Schema 与 `export_schema` 导出器 |
| `crates/conex-runtime` | 无业务假设的运行时内核：能力原语、组合上下文、中间件 `Layer`、Grant 鉴权 |
| `crates/conex-hub` | 公网协调与受约束中继服务：节点注册表、SQLite 存储、OpenAI `/v1` 与 MCP Bridge、内嵌工作台 |
| `crates/conex-node` | 私网自治节点运行时：出站 WSS 保活重连、本地直连 API、SQLite 有界事件环、模块托管 |
| `crates/conex-domains` | 标准领域模块：`llm`（含真实 OpenAI 兼容上游）、`metrics`、`agent`（含 OMP/Codex 子进程适配）、`relations` |
| `crates/conex-demo` | 零配置全栈演示程序与端到端测试 |
| `sdk/typescript` | 精简强类型 TypeScript SDK（自动消费 `export_schema` 产物） |
| `examples/` | 渐进式框架使用示例（最小模块、组合闭包） |
| `templates/` | 自定义 Rust 模块与私有部署脚手架模板 |
| `docs/` | 架构、协议与框架开发文档（历史文档归档至 `docs/old/`） |

## 文档导航

- [文档总索引](docs/README.md)
- [架构设计](docs/architecture.md)
- [Wire 协议与失败语义](docs/protocol.md)
- [框架开发指南](docs/framework-guide.md)

## 许可

[MIT License](LICENSE) — Copyright © 2026 lszio.
