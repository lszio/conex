# 刀8a:握手行为与 id 单源 —— 验证记录

> 状态:已实施(2026-11-18)。本页只记录实际执行并通过的结果;未执行项在"明确未交付"如实标注。
> 权威:Rust core(`crates/conex-core/src/transport_ws/mod.rs`)是握手行为单源,三处 TS/Rust
> 语义分叉以 core 为准收敛;bootstrap 帧 id 收敛到单一 ULID 源。

## 1. 交付范围与断言清单

| 项 | 交付 | 断言 |
|---|---|---|
| F1 | TS ready limits 对齐 `lower_limits(client, offer)`(`ws-client.ts` `lowerLimits` helper + `CLIENT_LIMITS` 默认 {1MiB, 8000ms} + `CapabilityOptions.limits` 覆盖) | TS 用例:ready 帧 limits = 客户端上限与 offer 的逐字段下限,其余字段原样穿透 |
| F2 | TS ready 帧 id 复用 hello 结果 id(`routeHandshake`:`const readyId = handshake.helloId`,不再另铸) | TS 用例:`ready.id === hello.id`;Rust `build_ready_frame` 语义不变(mod.rs:1024 原本就是复用) |
| F3 | Rust `ClientHandshake` 补 ready result id 关联校验(新变体 `BootstrapError::ReadyResultIdMismatch`) | core 用例:ready 结果 id 换成另一个合法 ULID → `ReadyResultIdMismatch`;正常回显不误伤 |
| F4 | core `ClientHandshake` id 生成改为注入式 ULID:`pub fn mint_ulid()`(进程级单调,与 sdk `new_id` 同算法)+ `with_id_source`;sdk `new_id()` 委托 core | core 用例:注入源钉出精确帧;默认源铸造的 hello id 过 `wire::is_ulid` |
| F5 | agent runtime 固定 ULID 常量(REGISTER/HEARTBEAT_REQUEST_ID)改为每链铸造 | 编译钉住;`mint_ulid` 进程级单调保证跨链不复用 |
| F6 | host `validate_bootstrap_envelope` 加 bootstrap 请求帧 id ULID 校验(带 `method` 的 hello/ready 请求;响应回显不校验,由 F3 关联校验兜底) | core 用例:非 ULID 字符串与数字 id 的 hello/ready 请求均被 server 拒 |
| F7 | 契约补条款:`docs/contracts/p0-wire.md` §1 id 条款扩展到 WSS bootstrap 帧 | §6 验证指针指向本页 |
| F8 | 测试钉子:core "req-N" 行为用例改写为 ULID 语义;TS/Rust 各一条"两侧同输入同帧"对齐断言 | 见 §4 |

## 2. 三处分叉的对齐决定(权威 = Rust core)

| # | 分叉 | 修复前 | 修复后 |
|---|---|---|---|
| 1 | ready limits | TS S1 分支回显 server offer;Rust `lower_limits(client, offer)`(mod.rs,经 sdk `with_client_limits`) | TS 发送 `lowerLimits({...CLIENT_LIMITS, ...capabilities.limits}, normalizeLimits(offer))`,与 core 逐字段取下限语义一致;legacy(无 capabilities)分支保持回显,对应 Rust 无 `with_client_limits` 的默认回显 |
| 2 | ready 帧 id | TS `mintUlid()` 新铸;Rust 复用 server hello result 的 id | TS `readyId = handshake.helloId`(= hello 结果回显的 id,routeHandshake 在 512 行已强制相等);Rust 不变 |
| 3 | ready result id 校验 | TS 校验(559,`-32600`);Rust client 不校验 | Rust 新增 `ReadyResultIdMismatch`。错误形状:TS 抛 `ConexError("unexpected websocket ready response", code -32600)`;core 报 `BootstrapError::ReadyResultIdMismatch`("ready result id mismatch"),SDK `bootstrap_error` 落 bad_request。-32600 不在 p0-wire §3 冻结表(TS 本地形状错误码),core 的 `BootstrapError` 无数值码空间,等价性落在"握手在 ready result 失败且错误文本指明 id 关联失败"这一语义上 |

服务端原样回显 id(ServerHandshake 522/657)已核实,关联校验对 in-repo server 不误伤(host 集成测试全绿,§4)。

## 3. bootstrap id 单源与 grep 影响分析

**影响分析方式声明**:codebase-memory-mcp 未连接,本刀影响分析为全仓 grep
(`conex/hello|conex/ready` 全部引用文件 × `req-|01ARZ3NDEKTSV4|\"id\": ?\"` 字面量)逐发送方核对,
非图分析;调用方枚举以 grep 全量为准。

**发送方清单与判定**(bootstrap 请求帧 = 带 `method` 的 hello/ready 帧):

| 发送方 | hello id | ready id | 判定 |
|---|---|---|---|
| core `ClientHandshake::build_hello` | `"req-N"` ✗ | 复用 hello 结果 id ✓ | **修复**(mint_ulid) |
| Rust SDK(`crates/conex-sdk/src/client.rs`) | 经 ClientHandshake ✓ | ✓ | 无需改;`new_id()` 改为委托 core 单算法 |
| agent runtime | 经 ClientHandshake ✓ | ✓ | 无需改;业务帧固定常量另行修复(F5) |
| TS ws-client | `mintUlid()` ✓ | 新铸 ULID ✗(分叉) | **修复**(复用 helloId) |
| TS HTTP plane(`client.ts` s1Request) | `mintUlid()` ✓ | — | 无需改(HTTP plane 经 `wire.rs` 本就强制 ULID) |
| `xtask/src/client_plane_e2e.rs`(`call_raw`) | `mint_ulid()` ✓ | `mint_ulid()` ✓ | 无需改(server 不关联 ready id,新 ULID 合法) |
| host tests `share.rs`(ULID_HELLO/ULID_READY)、`connection_stats.rs`、`wss_profiles.rs`(ULID_A/B)、`s1_registration.rs:814/848`、`web_auth.rs:323`、`ui_links.rs:212/242`、`tls_server.rs:237`、`ws_transport.rs:1994` | `01ARZ3NDEKTSV4RRFFQ69G5FAV` ✓ | `01ARZ3NDEKTSV4RRFFQ69G5FAW` ✓ | 无需改(常量逐字核实:26 字符 Crockford base32、首字符 `0` ≤ `7`,均合法 ULID) |
| host tests `ws_duplex.rs:82/106` | `"hello"` ✗ | `"ready"` ✗ | **修复**(→ 合法 ULID) |
| host tests `s1_registration.rs:929/936` | `"hello"` ✗ | `"ready"` ✗ | **修复**(→ 合法 ULID) |
| core tests server 侧手写请求(profile/plane/unknown-method 三处 `"req-1"`、`"ready-spoof"`、`"biz-1"`) | ✗ | ✗ | **修复**(→ 合法 ULID;否则改测 ULID 拒绝而非原行为) |
| core tests client 侧手写响应(`"req-1"`,8 处) | — | — | 保留(响应 id 无 ULID 条款;响应 id 与 `server_hello_id` 自洽,关联校验通过) |
| sdk tests `s1_sdk.rs`(假 server)、TS tests(`s1_sdk.test.ts`、`fixtures/s2-host.ts`、`client.test.ts`、`ws-client.test.ts`) | echo `frame.id` ✓ | echo ✓ | 无需改 |
| `scripts/verify-*.ts`、`examples/client-plane/*.ts`、`tests/module_principals_probe.ts`、`tests/private_runtime_probe.ts`、`tests/bench-hello.ts` | SDK `mintUlid()` ✓ | ✓ | 无需改(client-plane e2e 经真实 host 全绿) |
| `web/dist/app.js` | 构建产物,源用 SDK ✓ | ✓ | 无需改 |

**修复后的单一 id 源**:`conex_core::transport_ws::mint_ulid()`(48 位毫秒时间戳 +
进程级单调计数器,Crockford 编码;与原 sdk `new_id` 同算法,现 sdk 直接委托)。
使用方:core `ClientHandshake`(默认)、Rust SDK 业务帧、agent runtime 每链两枚
(register/heartbeat,`crates/conex-agent/src/runtime.rs:101-102`)。TS 侧
`mintUlid`(`client.ts:47`)已是同规则 ULID,保持不动(刀8b 再收敛为共享实现/向量)。

## 4. 门禁实测(2026-11-18,全部通过)

```text
cargo fmt --all                                                 ok
cargo clippy --workspace --all-targets --locked -- -D warnings  ok
cargo test --workspace --locked                                 88 个测试二进制,628 passed / 0 failed
bun run typecheck (sdk/typescript + web tsc --noEmit)           exit 0
bun test sdk/typescript/tests                                   171 pass / 2 skip / 0 fail
cargo run -p xtask --locked -- e2e --suite s1-capabilities      exit 0(rust 9 passed;TS 107 pass / 0 fail;A01..A12 ok)
cargo run -p xtask --locked -- e2e --suite client-plane         exit 0(CP-01..CP-08 ok,真实 host + 真实 TS SDK 客户端)
cargo run -p xtask --locked -- e2e --suite p0-ts                exit 0(bun 1 pass / 0 fail)
```

关键新增钉子(core 30/30):

```text
bootstrap_request_id_must_be_ulid        → "req-1"/数字 id 的 hello 与 id "ready" 的 conex/ready 均被 server 拒,
                                           错误 "bootstrap request id must be a ULID"
client_mints_ulid_hello_and_reuses_it_for_ready
                                         → 注入源钉出精确帧:hello id = 注入值,ready id = hello 结果回显 id;
                                           默认源铸造的 hello id 过 wire::is_ulid
client_rejects_ready_result_id_mismatch  → ready 结果换成另一合法 ULID → ReadyResultIdMismatch
s1_ready_frame_matches_ts_for_same_input → 对齐断言(见下)
其余改写:profile_mismatch/plane_mismatch/unknown_method/negotiation_id_mismatch/
early_business 五个用例的手写请求 id 换成合法 ULID,原被测行为不变
```

两侧"同输入同帧"对齐断言(刀8b 将字面量提升为共享向量文件,本刀两侧内嵌同一字面量):

- Rust:`transport_ws::tests::s1_ready_frame_matches_ts_for_same_input`
- TS:`sdk/typescript/tests/ws-client.test.ts` "s1 ready frame matches the rust core for the same input"
- 共同输入:offer {262144, 16, 1048576, 5000, 16, 16} + bindingId `01ARZ3NDEKTSV4RRFFQ69G5FAW`
  + plane `PLANE_BROKER` + server provides 7 方法;客户端上限 {maxFrameBytes: 131072, timeoutMs: 4000}
- 共同期待帧:`conex/ready`,id = hello 结果 id,params = {negotiationId: FAW, profileId, plane:
  "broker", provides: 4 个 PROVIDER_METHODS, limits: {131072, 16, 1048576, 4000, 16, 16}}

host 集成测试(ws_duplex/share/connection_stats/s1_registration/wss_profiles/web_auth/ui_links/
tls_server)全部经真实 host 的新 ULID 校验握手,全绿 = 校验不误伤任何 in-repo 客户端。

## 5. 明确未交付

- ~~**共享向量文件与 proto/死代码清理 → 刀8b**~~ → **刀8b 已交付**(§6-§9)。两侧对齐断言已提升为共享向量 `conformance/vectors/p0/handshake.json`。
- **legacy 模式 server 侧 negotiation id(`neg-` + base64url)非 ULID**:wire 可见行为不动,
  不在本刀范围(新契约条款只约束请求帧 id;S1 模式 bindingId 此前已强制 ULID)。
- ~~**hello 结果 id 回显校验**~~ → **刀8b 已交付**(§9 B0):Rust client 新增 `HelloResultIdMismatch`,与 TS routeHandshake 同语义。
- **TS `mintUlid` 与 Rust `mint_ulid` 仍是两份实现**(同算法同 alphabet):id 值语义已单源(同一契约规则),**共享向量归刀8b 已交付**(§7);实现归一仍留待后续刀(id 值契约由向量仲裁,两份实现行为等价)。
- xtask client_plane_e2e 的 ready 请求 id 仍为新铸 ULID(非复用 hello id):server 不做 ready id
  关联,合法;不在三处分叉清单。


---

# 刀8b:handshake 共享向量 + registration 入 proto + 死 agent 分派清理 —— 验证记录

> 状态:已实施(2026-11-18)。本节只记录实际执行并通过的结果;未执行项在 §10"明确未交付"如实标注。

## 6. 交付范围与断言清单

| 项 | 交付 | 断言 |
|---|---|---|
| C2 | 共享向量 `conformance/vectors/p0/handshake.json`(12 用例):真实 Rust core 状态机跑出的 hello/ready 四帧 × {legacy, S1} accept 全流程 + 非法变体(id 缺失、非 ULID id、negotiationId 不匹配、ready result id 不匹配、hello result id 不匹配、S1 limits 抬升 ×2、非 ULID binding) | Rust 消费:`crates/conex-core/tests/handshake_vectors.rs::handshake_vectors_drive_both_sides`(逐条驱动两侧,断言帧逐 JSON 相等/错误变体+文本);TS 消费:`sdk/typescript/tests/handshake-vectors.test.ts`(假 WS server 重放 client 侧 6 用例,断言 SDK 实发帧逐字段相等/拒绝 code -32600);门禁:`cargo xtask conformance --vectors conformance/vectors/p0` 纳入两侧 |
| A2 | `schema/conex/agent.proto` 与线上 JSON 逐字段对齐(`AgentRegisterRequest` = {agentId, endpoints, hostOrigin};`AgentRegisterResult` = {agentId, generation, acceptedEndpointIds, rejectedCapabilities[{endpointId, reason}]};新增 `AgentHeartbeatRequest/Result`;tenant_id/provides/link_id 以 reserved 保留字段号) | `cargo xtask generate --check` 绿;agent runtime 发送方与 host dispatch_agent 接收方均改用生成类型(§8);wire 逐字节不变(§8 字节对比) |
| B3 | 死 agent 分派清理:`MethodFamily::Agent` 变体 + method_family "agent/" 臂 + broker dispatch 臂全删;`agent::handle`/`broker_agents`/`AgentRegistry::resolve`/`parse_endpoints`/`string_list`/`AgentError::into_call` 删除;`is_p1_method` Agent 臂删除;`agent/resolve` 移出 serve.rs `P1_PROVIDES` 与 docs/runbooks/p1.md;`agent/submit` 移出 broker.rs/http.rs 测试断言;p1_e2e 死路径用例 `agent_registration_and_resolve` 删除 | grep "agent/submit\|agent/resolve" 全仓仅剩反向断言与删除说明注释(§9);编译器强制枚举收敛;workspace clippy -D warnings 绿 |
| B0(搭车刀8a遗留) | Rust `ClientHandshake` 补 hello result id 回显校验(新变体 `BootstrapError::HelloResultIdMismatch`,Display "hello result id mismatch") | core 用例 `client_rejects_hello_result_id_mismatch`(真实 server 帧 + 换另一合法 ULID → 拒);向量用例 `legacy_client_rejects_hello_result_id_mismatch` 两侧共同仲裁;既有 31 个 transport_ws 用例全绿(server 原样回显不误伤) |

## 7. C2 向量:生成方式与条目清单

**生成方式(不手编)**:生成器 = `crates/conex-core/tests/handshake_vectors.rs::regenerate_handshake_vectors`(`#[ignore]`,重跑命令:`cargo test -p conex-core --test handshake_vectors -- --ignored regenerate_handshake_vectors`)。它驱动刀8b 后的真实 `ServerHandshake`/`ClientHandshake`:

- accept 帧 = 两侧真实状态机完整握手(legacy 对、S1 对)的逐帧输出,S1 对注入 `with_client_limits` 使 ready 提案为 `lower_limits(client, offer)`(刀8a 对齐场景同参数);
- 非法变体输入 = 真实帧的最小变异(删 id / 换非 ULID id / 换 negotiationId / 抬 maxFrameBytes / 换 bindingId),期望结果 = 状态机对变异帧的真实判定;
- client 侧用例帧中的 hello 请求 id 写为 `@helloId` 占位符(Rust 消费方以 `with_id_source` 注入并替换;TS 消费方用 SDK 实际铸造的 id 替换);server 生成的 negotiation/binding id 为具体字面量。

**条目清单(12 用例;帧内每步一条判定)**:

| # | 用例 | 侧/模式 | 判定 |
|---|---|---|---|
| 1 | legacy_server_handshake_accepts | server/legacy | hello→结果帧、ready→结果帧(逐字节) |
| 2 | s1_server_handshake_accepts | server/s1 | pbjson 投影(bindingId/PLANE_BROKER/linkIdentity),ready 提案 = lowered |
| 3 | legacy_server_hello_rejects_missing_id | server/legacy | malformed_envelope("bootstrap request/response requires an id") |
| 4 | legacy_server_hello_rejects_non_ulid_id | server/legacy | malformed_envelope("bootstrap request id must be a ULID") |
| 5 | legacy_server_ready_rejects_negotiation_id_mismatch | server/legacy | negotiation_id_mismatch |
| 6 | s1_server_ready_rejects_raised_limits | server/s1 | limits_mismatch(262145 > 262144) |
| 7 | legacy_client_handshake_accepts | client/legacy | ready 帧(provides/limits 回显、id 复用)、complete |
| 8 | s1_client_handshake_lowers_limits_and_reuses_id | client/s1 | ready 帧(id 复用 + lowered limits + 客户端自身 provides)、complete |
| 9 | legacy_client_rejects_hello_result_id_mismatch | client/legacy | hello_result_id_mismatch(刀8a 遗留收敛) |
| 10 | legacy_client_rejects_ready_result_id_mismatch | client/legacy | ready 帧(先断言 id 复用)、ready_result_id_mismatch |
| 11 | s1_client_rejects_non_ulid_binding | client/s1 | malformed_envelope("S1 bindingId must be a ULID") |
| 12 | s1_client_rejects_raised_ready_result_limits | client/s1 | ready 帧、limits_mismatch |

TS 侧消费覆盖(任务要求的最低集全覆盖):合法 legacy+S1 握手全流程(用例 7/8)、ready id 复用(用例 7/8 帧断言 + 专项钉子测试)、lowered limits(用例 8)、非法 id 拒绝(用例 9/10/11)。TS 侧不消费 server 侧用例(TS 无 server 实现),由 Rust 消费方独占仲裁。

**两侧判定差异的如实记录**:Rust client 在 S1 mode 还会以自身提案为上限拒绝 ready 结果(`limits_exceed(&limits, proposed)`),TS 只以 hello offer 为上限 —— 该 Rust-only 更严校验不进向量(向量用例 12 用两侧共同拒绝的 offer 抬升),Rust 侧行为由 core 单测钉住(刀8a `client_models_limits_lowering_and_rejects_raised_ready_result`)。

## 8. A2:wire 逐字节不变的验证

**改动**:runtime.rs 发送方(`serde_json::to_value(&AgentRegisterRequest/AgentHeartbeatRequest)`,pbjson 投影)+ host `dispatch_agent` 接收方(`serde_json::from_value` 严格解码,pbjson 拒绝未知字段与错误形状)+ host 回显改经生成 `AgentRegisterResult`/`AgentHeartbeatResult` 序列化。

**适配层(以 wire 事实为准,pbjson 输出形状与手写 JSON 的差异共两处,均闭合适配)**:

1. pbjson 省略空 repeated 字段:agent 空 endpoints 配置时投影缺 `endpoints` 键 → runtime 注入 `"endpoints": []`(线上恒有该键);host 全接受时投影缺 `rejectedCapabilities` → 注入 `"rejectedCapabilities": []`(线上恒有该键)。常驻断言:`runtime_tests.rs::heartbeat_and_empty_endpoints_keep_the_legacy_wire_shape`。
2. `generation` 在线上是 JSON number,且 result 载荷走 protobuf WSS 的 `google.protobuf.Value` 容器 —— **容器内所有 JSON number 都是二进制 double**,agent 实测收到 `generation: 1.0`。首次实施用 uint32 时,connected-landing e2e 抓到 agent 端 `AgentRegisterResult` 严格解码失败("data did not match any variant of untagged enum Content",pbjson `NumberDeserialize<u32>` 拒绝浮点)。修正为 **`double generation`**:pbjson 的 double 解码(整数与浮点 JSON 均收)匹配真实 wire,且渲染与手写 `json!` 的 u64 number 完全相同的 JSON number 形状;二进制 wire 上 `Value{NumberValue(1.0)}` 与改前逐字节一致。Rust 内部 u64 经 `u32::try_from` 越界即 Internal(实际不可能)后再转 f64。常驻断言:`connected_landing.rs::register_echo_survives_the_protobuf_value_container`(新旧 host 构造经 Value 容器等价 + prost 往返 + agent 严格解码成功)。

**字节对比(改前 vs 改后)**:临时捕获用例以同一固定样例配置分别驱动手写 `json!`(改前)与生成类型 + 适配层(改后),经 `conex_proto::wire::encode_wire` JSON 投影取十六进制:

```text
REG_JSON / REG_EMPTY_JSON / HB_JSON            三条 JSON 完全一致
REG_HEX / REG_EMPTY_HEX / HB_HEX               三条信封投影十六进制完全一致
diff /tmp/conex-wire-before.txt /tmp/conex-wire-after.txt → 无差异
```

样例 REG_JSON:`{"agentId":"agent-sample","endpoints":[{"endpointId":"notes-a","methods":["source/list","source/read"],"root":"*"},{"endpointId":"notes-b","methods":["source/search"],"root":"docs"}],"hostOrigin":"conex://host.example:7443"}`

如实说明:信封内 `input` 的 protobuf 二进制编码经 `pbjson_types::Struct`(HashMap)迭代,**改前改后均非逐字节确定**(既有性质,非本刀引入);确定性等价面 = 解码后的 JSON Value 与上述 encode_wire JSON 投影 —— 两者前后一致,host 的实际解析入口正是该 Value。常驻断言:`runtime_tests.rs::registration_payload_carries_per_endpoint_claims` 断言生成投影与手写字面量 Value 相等 + encode_wire 字节相等 + host 侧严格解码通过。

**malformed 输入的误差如实记录**(非有效帧契约,均在既有测试零覆盖的退化路径上):缺失 agentId/hostOrigin/endpoints/methods 原为 BadRequest("xxx required"),现经 pbjson 解码为默认值后落入身份/能力校验(Forbidden/NoCapabilities 类);`root` 缺省恢复旧默认 `"*"`。有效帧的 wire 字节与全部既有测试保持不变。

## 9. B3/B0:grep 影响分析声明

**影响分析方式声明**:codebase-memory-mcp 本会话未连接(无 MCP 工具、无 CLI 可执行文件),本刀影响分析为全仓 grep 逐符号枚举 × 编译器强制收敛,非图分析。图分析要求以本声明与 grep 证据替代。

**改共享符号前的全量枚举**(改动前执行):

| 符号 | 全部引用(grep) | 处置 |
|---|---|---|
| `MethodFamily::Agent` | broker.rs(定义/method_family/dispatch/family_tests)+ http.rs(is_p1_method)—— 无第 5 处 | 全部一次性收敛,变体删除 |
| `agent::handle` | broker.rs:279(唯一调用方,生产不可达) | 随分派臂删除 |
| `broker_agents` | agent.rs handle 内 3 处(唯一调用方) | 随 handle 删除 |
| `AgentRegistry::resolve` | agent.rs handle 内 1 处;其余 `.resolve(` 均为无关类型(identity map/credentials store/transport resolver) | 删除(连同仅被它使用的 `provider_ids()`) |
| `parse_endpoints`/`string_list` | handle + ws_transport dispatch_agent(后者改生成解码后两者全灭) | 删除 |
| `require_string` | broker.rs module/* 活路径保留调用 → **保留**;`object`(broker.rs 自有本地 fn,同名无关) | 保留 |
| `AgentError::into_call` | 仅 handle 调用 | 删除 |
| `agent/submit` | broker.rs family_tests、http.rs p1_gate_tests(均为测试断言) | 改为反向断言(family = Capability / !is_p1_method) |
| `agent/resolve` | serve.rs P1_PROVIDES、docs/runbooks/p1.md、p1_e2e.rs 死用例 | 全部移除 |

**最终 grep(无残留活引用)**:`grep -rn "agent/submit\|agent/resolve"` 仅命中:broker.rs/http.rs 反向断言、agent.rs 删除说明注释、本页与 §4 历史;`MethodFamily::Agent` 零命中。p1_e2e.rs 其余 3 项用例(blob/session/operation)不动,`Map` 导入由既有 `_unused` 钉子保持。

**MethodFamily 处置选择**:删变体而非留变体加注释 —— 改动面同样小(编译器一次性强制全部 match 收敛,无注释型"死变体"漂移面);`method_family("agent/*")` 现归 Capability(两绑定在 broker 前拦截该前缀,分类不可达,枚举注释与反向断言钉住语义)。

## 10. 门禁实测(刀8b,2026-11-18)

```text
cargo fmt --all                                                 ok
cargo clippy --workspace --all-targets --locked -- -D warnings  ok(0 warning)
cargo run -p xtask --locked -- generate --check                 ok(generated artifacts are up to date)
cargo run -p xtask --locked -- conformance --vectors conformance/vectors/p0
                                                                ok(rust p0 vectors/ts p0 vectors/rust p0 handshake vectors/ts p0 handshake vectors/rust p0 policy 全过)
cargo test --workspace --locked                                 89 个测试二进制,631 passed / 0 failed
bun run typecheck (sdk/typescript + web tsc --noEmit)           exit 0
bun test sdk/typescript/tests                                   173 pass / 2 skip / 0 fail
cargo run -p xtask --locked -- e2e --suite s1-capabilities      exit 0(rust 9 passed;TS 107 pass / 0 fail)
cargo run -p xtask --locked -- e2e --suite client-plane         exit 0(CP-01..CP-08 ok)
cargo run -p xtask --locked -- e2e --suite connected-landing    exit 0(A/B list/read/search passed;真实 host + 两个 agent 进程注册/路由/隔离;
                                                                **该套件抓出 uint32 generation 与 Value 容器 double 的失配,驱动 §8 修正**)
```

## 11. 明确未交付(刀8b)

- **TS `mintUlid` 与 Rust `mint_ulid` 实现归一**:向量已把 id 值契约仲裁到两侧(占位符机制),两份实现仍并存(同算法),留待后续刀。
- **Rust client 的 S1 提案上限校验不进共享向量**:TS 无该校验(见 §7 末),向量只仲裁两侧共同语义;若未来把该校验入契约,需先在 TS 对齐。
- **legacy server 的 negotiation id(`neg-` + base64url)仍非 ULID**:向量 legacy 用例以注入的真实 API 构造 ULID 型 negotiation id(wire 允许);默认生成的 `neg-` 形状仍是线上可见行为,不动(承刀8a 未交付项)。
- **`agent::object`/`optional_string`(agent.rs)为改前已存在的无调用 pub 死代码**:不在本刀死分派清单,未动(如实记录)。
- **proto `AgentRegisterResult.generation` 用 double**:由 `google.protobuf.Value` 容器的二进制 double 语义决定(§8 第 2 条);泛化教训 —— 该容器内载荷的整数型 wire 字段必须用 double 而非 uint32/64(或接受 string 渲染),否则 pbjson 严格解码拒绝浮点。
