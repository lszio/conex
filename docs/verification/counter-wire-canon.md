# 刀13:计数器 wire 编码口径统一 —— 验证记录

> 状态:已实施(2026-11-19)。本页只记录实际执行并通过的结果;未执行项在"明确未交付"如实标注。

## 1. 交付范围与决定

刀12 记录的契约缺口(broker JSON 面全部 counter 十进制字符串化 vs proto/生成面 uint32=number、uint64=string)以 proto JSON 规范为准统一:

- **uint32 计数 → JSON 数字**:`client/status` 顶层 `clientsOnline`/`groupsOnline`,`groups[]` 内 `clientsOnline`/`roundTrips`/`filesShared`,`client/list` 行(ClientSummary)`filesShared`。
- **uint64 → 十进制字符串(保持不变)**:全部时间戳、`sharedBytes`、`client/hello` 的 `roundTripMs`,刀12 五个累计字段。
- **proto 补声明**(消除 wire-only 字段):`ClientStatusResponse` 增 `connections_accepted_total/connections_closed_total/hello_round_trips_total/files_shared_total/bytes_shared_total`(uint64,4-8);`ClientSummary` 增 `files_shared`(uint32,10)/`shared_bytes`(uint64,11)。生成物经 `cargo xtask generate` 再生,生成面与 wire 首次完全对齐。
- **`/private/connections` 不变**:hub 私有 HTTP 面是独立手写契约(全字段十进制字符串,private.ts 类型钉住),与 proto 面的口径分界写入 docs/contracts/p0-wire.md §1。

## 2. 兼容性

- 消费方三态核对:web `use-hello-page.ts` 已有 `Number()` 归一(新旧 wire 均兼容,本次改动反而使运行时与既有 number 类型声明一致);示例 `client-a/b.ts` 自带 `String()` 归一(事件输出形状不变,README 期望输出无需改动);e2e CP-07 与 connection_stats WSS 投影断言改为数字断言。
- SDK 生成类型 `filesShared?: number`、`connectionsAcceptedTotal?: string` 等与 wire 逐字段一致;无类型层手改(刀12 教训:生成物只经生成器再生)。

## 3. 改动清单

- `schema/conex/dashboard.proto`:ClientStatusResponse +5 uint64、ClientSummary +2 字段(带口径注释)
- `crates/conex-host/src/broker.rs`:client/status 顶层与 groups[]、client_to_json 的 uint32 发射改数字(online_count/len 经 `u32::try_from().unwrap_or(u32::MAX)` 饱和)
- `crates/conex-host/tests/connection_stats.rs`:WSS 投影块 uint32 断言改数字,累计字段字符串断言保留
- `xtask/src/client_plane_e2e.rs`:CP-07 的 clientsOnline/groupsOnline/filesShared/roundTrips 改 `as_u64` 断言
- `sdk/typescript/tests/private-connections.test.ts`:契约钉子改写为新口径(刀12 缺口闭合)
- `docs/contracts/p0-wire.md` §1:计数器编码口径条款;本页为证据页

## 4. 门禁实测(2026-11-19)

- `cargo run -p xtask --locked -- generate --check`:过(生成产物字节一致)
- `cargo fmt --all -- --check` / `cargo clippy --workspace --all-targets --locked -- -D warnings`:过
- `cargo test --workspace --locked`:全绿(connection_stats 集成含新口径断言)
- `bun run typecheck` / `bun test sdk/typescript/tests`:过(private-connections 3 条含新钉子)
- `cargo run -p xtask --locked -- e2e --suite client-plane`:CP-01~CP-08 全 ok(新口径下真实 host+SDK)

## 5. 明确未交付

- 刀12 记录的 `mintUlid`(TS)与 `mint_ulid`(Rust)双实现并存问题与本刀无关,仍开放(向量已仲裁 id 值契约)。
- `/private/connections` 全字符串形状保持刀12 原样;若未来要与 proto 面统一口径,属独立决策。
