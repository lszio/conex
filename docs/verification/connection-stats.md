# 刀12:连接可观测单源 —— 验证记录

> 状态:已实施(2026-11-18)。本页只记录实际执行并通过的结果;未执行项在"明确未交付"如实标注。
> 交付物:`crates/conex-host/src/connection_stats.rs`(新)、`/private/connections` 路由、
> `client/status` 顶层累计字段、SDK `PrivateHubClient.connections()`、工作台"连接"卡
> (+ 工作台每标签页一条 hub 链路,见 §6)、验收脚本 `scripts/verify-connection-stats.ts`。

## 1. 交付范围与断言清单

| 项 | 交付 | 断言 |
|---|---|---|
| E1 | `ConnectionStats` 单源:`Arc`+`AtomicU64` 五计数器(accepted/closed/hello_round_trips/files_shared/bytes_shared),重启清零为明确语义(模块文档+卡片文案双写) | 单测 5 条:零值起点、accept/closed 配对、握手失败不计、累计单调、snapshot 不追踪后续变化 |
| E2 | 挂点单一:`record_round_trip`(hello 完成)、`ShareStore::admit`(成功提交);在线数不复制,读既有 `ClientRegistry::online_count` | 挂点单测各 1 条(配额拒绝不计、一次往返计一次) |
| E3 | `client/status` 顶层新增 `connectionsAcceptedTotal` / `connectionsClosedTotal` / `helloRoundTripsTotal` / `filesSharedTotal` / `bytesSharedTotal`,全部十进制字符串 | 集成测试:WSS 链路调 `client/status`,逐字段断言字符串形态与数值 |
| E4 | `GET /private/connections`:与 `/private/directory` 同认证形状(cookie 会话,只读 GET 无 CSRF),响应 `{clientsOnline, connectionsAcceptedTotal, connectionsClosedTotal, helloRoundTripsTotal, filesSharedTotal, bytesSharedTotal, sampledAtMs}` 全字符串 | 集成测试 5 条:无会话 401、初值全 0、握手失败不计、accept→close 一对一、双链路关闭后 open-count 诚实 |
| E5 | SDK `PrivateHubClient.connections()`(cookie 会话、401/形状错误原样抛出)+ client/status 生成面契约缺口钉子(见 §5 与 §6:类型层修正曾尝试后回退,改为钉住已知局限) | 新 SDK 测试 3 条 |
| E6 | 工作台"连接"卡:五个读数 + "进程重启后累计清零"说明 + 失败 role=alert 照 directoryError 模式;`use-workbench` 10s 轮询与目录同节奏 | 浏览器验收 13/13(§4) |

## 2. 实测记录(Rust)

`cargo test -p conex-host`(2026-11-18,全绿):

```text
Running unittests src/lib.rs        test result: ok. 81 passed   (含 connection_stats 5 + 挂点 2)
Running tests/connection_stats.rs   test result: ok. 5 passed
    the_route_requires_a_private_session            → 无 cookie 401
    a_fresh_process_reports_zero_counters_...       → 七字段全为十进制字符串,初值 0
    a_refused_handshake_counts_neither_...          → 垃圾 bootstrap 帧后 accepted/closed 均不动
    an_accepted_link_counts_once_and_its_close_once → accept=1 → close=1,client/status 同读数,
                                                      投影不带任何 per-link 身份
    two_links_then_one_close_keeps_the_open_count_honest → accept=2 在线=2 → 关一条 → closed=1 在线=1
(conex-host 全量 266 通过 / 0 失败;workspace --locked 624 通过 / 0 失败)
```

计数语义由测试钉住的关键事实:**握手失败(唯一提前返回点)不计 accepted 也不计
closed**,因此 `accepted ≥ closed` 是不变量,差值即当前打开的链路数;closed 在
`handle_connection` 函数尾唯一计数点,任何结束原因(干净关闭/出错/撤销/超时)恰好计一次。

## 3. 实测记录(浏览器验收,真实 Chrome + hub + 节点)

环境:hub `target/debug/conex-host /tmp/conex-chrome/hub.toml`(127.0.0.1:18787,`[private]`
部署)+ chrome-node(target/release/conex-agent,发布链 `ws://127.0.0.1:18787/wss`,直连入口
127.0.0.1:7461)。前端改动后重建 `web/dist` 并**重启 hub**(静态资源启动时缓存进内存)。

```text
CONEX_VERIFY_ORIGIN=http://127.0.0.1:18787 CONEX_HOST_BIN=target/debug/conex-host \
CONEX_HUB_CONFIG=/tmp/conex-chrome/hub.toml bun scripts/verify-connection-stats.ts

ok   the overview renders the 连接 card after login
ok   在线 readout is a non-empty number (got "0")      ← 节点发布链路已 accept 但不计在线(角色语义)
ok   累计接受 readout is a non-empty number (got "1")  ← 节点发布链路计入累计
ok   累计关闭 readout is a non-empty number (got "0")
ok   问候往返 readout is a non-empty number (got "0")
ok   共享文件 readout is a non-empty number (got "0 个 / 0 字节")
ok   the tab's own hub link counts itself online (在线=1)
ok   the second tab's own card shows 在线=2 (two links on one cookie)
ok   the first tab's card follows the same single source (在线=2)
ok   累计接受 +1 for the second link
ok   在线回落到 1 after the second tab closes
ok   累计关闭 +1 for the closed link
ok   accepted(4) >= closed(2) invariant holds

13/13 checks passed
```

截图:`docs/verification/assets/connection-stats-01-overview.png`(单标签,五读数)、
`connection-stats-02-second-tab.png`(双标签,在线=2)。累计=4 的构成:节点发布链 1 +
场景一标签 1 + 场景二两标签 2;closed=2:两场景各自的第二条链路结束。每场景结束带 CSRF
调 `/web/logout` 释放会话槽位。

## 4. 门禁结果(逐行)

- `cargo fmt --all -- --check`:过(clean)。
- `cargo clippy --workspace --all-targets --locked -- -D warnings`:过(0 warning)。
- `bun run typecheck`(sdk + web,`tsc --noEmit`):过。
- `bun test sdk/typescript/tests`:168 pass / 2 skip / 0 fail(含新增 private-connections.test.ts 3 条)。
- `cargo test --workspace --locked`:624 pass / 0 fail(其中 conex-host 266)。
- `cargo run -p xtask --locked -- e2e --suite client-plane`:8/8 ok(刀11 交付回归,未受影响)。
- `cargo xtask generate --check`:过(生成产物字节一致)。
- 浏览器验收:`bun scripts/verify-connection-stats.ts` 13/13(§3)。
- 未 commit、未 push;工作树中刀11 的未提交文件(examples/client-plane/、xtask/client_plane_e2e.rs、
  xtask 三处注册、docs/verification/client-plane.md)保持原样。

## 5. 影响分析与实现说明

codebase-memory-mcp 本会话未连接;影响分析以 grep 全量枚举替代(全部调用点已核对):

- **改动的共享符号与调用点数**:
  - `BrokerDeps`(结构体加字段):构造点 6——`serve.rs` 装配 1 + 测试 5
    (s1_calls/s1_registration/s1_state/blob_ownership/p1_e2e),全部补 `connection_stats`。
  - `HttpState`(加字段):构造点 2——`serve.rs` 装配 + `tests/http.rs`,已补。
  - `WssState`(加字段,`Option`,None 不计数):构造点 6——两个 `WssState::new*` 构造器、
    `ws_handler_with_state` 装配(production 恒 Some)、测试 s1_registration.rs 3 处(直构,保持
    None,无需改动)。
  - `handle_connection`:调用点 2(`/wss` 的 ticket 路径与 bearer 路径 handler),计数钩子在
    函数体内单一位置,两个入口自动一致;`conex-agent/src/direct_api.rs` 的同名函数是节点侧
    独立实现,未触碰。
  - `ClientRegistry::record_round_trip`:生产调用点 1(`send_hello` 完成路径),钩子加在函数内,
    签名不变;测试调用点照常编译。
  - `ShareStore::admit`:生产调用点 2(`share_http/mod.rs` 一次性上传、`share_http/uploads.rs`
    分块提交),钩子加在成功路径内,签名不变;share.rs 测试 20+ 调用点无需改动。
  - `client/status` wire 扩展:顶层加五字段,组行与既有字段零改动;消费方 = tests/share.rs
    (组行断言)、xtask client_plane_e2e CP-07(顶层 clientsOnline/groupsOnline 不变)、
    web legacy-hello(边界处 `Number()` 转换,兼容)、SDK 生成类型(修正)。
  - `/private/*` 路由:只增 `/private/connections` 一条,既有 handler 未触碰。
- **在线数只有一个来源**:`ClientRegistry::online_count`(clients.rs:604),`/private/connections`
  的 `clientsOnline` 直接读它;ConnectionStats 不存任何在线状态,`accepted - closed` 只是
  计数的算术性质,不是第二个在线登记。
- **语义决定(均有测试钉住)**:
  1. accepted = JSON-RPC bootstrap 握手完成(WS 升级之后);握手失败/超时既不计 accepted
     也不计 closed。
  2. 累计含全部角色(ui/service/agent):连接是进程事实;在线数仍只含 ui 链路——节点发布
     链路使"累计接受=1、在线=0"同时成立(§3 实测第一行即此)。
  3. 文件/字节累计只在 `admit` 成功路径计数,配额拒绝不是共享。
  4. 重启清零是明确口径:进程生命周期累计、无持久化;模块文档与卡片文案双写。
- **工作台行为变化(方案 A,超出原交付清单的必要补充)**:私有工作台此前不打开任何 hub
  WSS 链路,`ClientRegistry` 里没有工作台标签页的踪迹,验收场景"第二标签页 → 在线+1"在
  原状下不可能成立,连接卡的在线读数也永远为 0。现按登录页(legacy-hello)同款模式,
  `use-workbench` 为每个标签页建立一条 hub client 链路(`/web/session` 恢复 CSRF → SDK
  `ConexWsClient` 票据 + `/wss`,自带退避重连,失败状态如实保存)。改动集中在
  `use-workbench.ts` 一个 effect + 三个返回字段;票据按标签页铸造、同 cookie 两标签两链路
  是 host 既有语义(web_auth/share 注释原文)。链路不设置 client profile、不发 hello——
  只承载在线事实。
- **dashboard.ts 类型修正曾尝试、已回退**(评审后裁决):曾把 `ClientStatusResponse`/`GroupStatus`
  的 counter 字段手改为 string,但该文件是生成产物——`generate --check` 判漂移,且正解只能落在
  契约面(proto 口径或 ts-proto long 选项),不属本刀边界。已回退生成文件,代之以值层面的契约缺口
  钉子(`private-connections.test.ts` 第三条):uint32 counter 生成类型 number 而 wire 是字符串
  (fromJSON 以 Number 化容忍,uint32 量程内无损;类型声明与真实 wire 不符);uint64 字段
  (sharedBytes 等)生成类型本就是 string,wire 直传无损。wire 不变(新增累计字段仍按 broker
  惯例字符串上 wire)。

## 6. 明确未交付(诚实清单)

- **持久化累计未做**:重启清零是本刀的明确语义(进程生命周期口径),不是待办。
- **节点侧直连连接计数未做**:那是 operator 面(metrics 模块/节点直连 WSS),本刀只计 hub
  进程的 WSS 链路;servers-view 与 metrics 模块未动。
- **每链瞬态与审计口径未并入**:`UiLinkRegistry.calls_total`、core audit(按调用)保持原样,
  未与累计计数合并或改写。
- **broker 字符串化 wire 与 uint32 counter 生成类型的口径不一致(候选刀13)——已由刀13 解决**:
  见 docs/verification/counter-wire-canon.md;uint32 计数改发 JSON 数字,uint64 保持字符串,
  proto 补齐刀12 五个累计字段与 ClientSummary.files_shared/shared_bytes 声明。本页记录的
  `/private/connections` 全字符串形状不变(独立手写契约,p0-wire §1 已注明口径分界)。
- **重启清零未做浏览器级自动化**:语义由 ConnectionStats 单测 + 代码注释 + 卡片文案钉住;
  浏览器脚本只覆盖运行期 accept/close 动态。
- **工作台 hub 链路未设置 client profile**:默认 profile(可见、组 "")落在空组,不影响任何
  分组隔离;且 `[private]` 与 `[web_guest]` 配置互斥,私有 hub 上不存在落地面访客共组的场景。
  若未来允许同 hub 共存,需先评估该默认 profile 的可见性。
- **`/private/connections` 在非私有部署显式 404**(照 `/private/directory` 惯例):guest 落地
  部署的连接统计仍走 `client/status`,未加第二投影。
