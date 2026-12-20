# Conex Wire 协议与失败语义

## 1. 类型源与编码

Conex 采用 **Rust-First 单一类型源**：所有协议帧、错误码、授权 Grant 与领域 Schema 均定义在 `crates/conex-proto` 中，并统一派生 `Serialize`、`Deserialize`、`schemars::JsonSchema` 与 `ts_rs::TS`。

- 线上默认采用 UTF-8 JSON 文本帧承载于 WebSocket（便于浏览器、Emacs 与调试工具零成本接入）。
- 能力输入/输出 Schema 由 `schemars` 自动生成，随 `NodeDescriptor` 上报至 Hub，可直接用于目录展示与 MCP `tools/list`。
- 运行 `cargo run -p conex-proto --bin export_schema` 同步生成 `sdk/typescript/src/generated/protocol.ts` 与 `docs/schemas/protocol.schema.json`。

## 2. 多路复用帧（`Frame`）

同一条节点 ↔ Hub WebSocket 连接承载任意并发的 `call_id`：

| 帧类型 | 方向 | 语义 |
|---|---|---|
| `hello` / `hello_ack` | Node → Hub / Hub → Node | 节点携带 `NodeDescriptor`（含 `generation`）与凭据完成注册握手 |
| `presence` | Node → Hub | 同代际内的能力目录或直连地址动态更新 |
| `call` | Hub → Node | 发起 `Call` 或 `Stream` 调用，携带 `call_id`、`capability`、`generation`、`timeout_ms`、`idempotency_key` |
| `call_result` | Node → Hub | `Call` 原语的成功响应 |
| `stream_chunk` | Node → Hub | `Stream` 原语的有序增量块（带单调 `seq`），支持消费者反压 |
| `stream_end` | Node → Hub | `Stream` 原语的正常终结（可附带终态汇总） |
| `cancel` | Hub → Node | 协作式取消在途的 `Call` / `Stream` / `Watch` |
| `watch` / `watch_snapshot` / `watch_delta` | 双向 | 游标订阅：先下发权威快照，再按严格顺序推送增量 |
| `error` | 双向 | 任意 `call_id` 的终态错误 |
| `ping` / `pong` | 双向 | 保活探测 |

## 3. 诚实失败分类（`ErrorCode`）

| 错误码 | 含义 | 是否可安全重试 |
|---|---|---|
| `unauthorized` | 未认证、Token 无效、Grant 过期或已撤销 | 否（需重新认证） |
| `forbidden` | 越权或试图经 Hub 中继 `direct-only` 能力 | 否 |
| `not_found` | 节点或能力不存在 | 否 |
| `invalid_input` | 输入不满足能力类型约束 | 否 |
| `busy` | 目标资源已有并发互斥的在途执行（如 Agent 同会话顶层执行） | 视业务决定 |
| `stale` | 代际过期或一次性交互请求已被解决 | 需刷新状态 |
| `resync_required` | 订阅游标缺口或慢消费者溢出，需重新拉取快照 | 重新 `Watch` |
| `outcome_unknown` | 请求跨越发送边界后连接中断，远端是否已执行未知 | **禁止自动重试副作用** |
| `unavailable` | 节点离线或上游不可达 | 仅幂等操作可重试 |
| `timeout` | 超过调用预算（触发协作取消） | 视幂等性决定 |
| `cancelled` | 调用方主动取消 | 否 |
| `internal` | 运行时内部异常 | 视幂等性决定 |
