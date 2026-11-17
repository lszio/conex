# 刀11:client 平面可验证示例 —— 验证记录

> 状态:已实施(2026-11-18)。本页只记录实际执行并通过的结果;未执行项在"明确未交付"如实标注。
> 交付物:`examples/client-plane/`(host.toml + client-a.ts + client-b.ts + README + .gitignore)、
> `xtask/src/client_plane_e2e.rs`(注册于 `xtask/src/e2e.rs` "client-plane",门禁步骤在
> `xtask/src/check.rs` STEPS "client-plane (real host + two ui-role clients)")。

## 1. 交付范围

| 项 | 交付 | 证据 |
|---|---|---|
| E1 | examples/client-plane:两个无头 ui 客户端(Bun + SDK ConexWsClient)完成 join → 互致问候(ask=false 自动应答 / ask=true 真应答)→ A 上传 → B 收推送+下载比对 → 双方 status 断言 → A 断开 → B 确认 clientsOnline=1 与文件回收;每步一行结构化 JSON 事件 | §2 实测事件序列 |
| E2 | xtask e2e 套件 `client-plane`(Rust rig:reqwest + tokio-tungstenite,三个 ui 访客,含组外隔离) | §3 实际输出 |
| E3 | host.toml 开发专用配置(127.0.0.1:8790、两个 ui token 摘要、web_origin、.runtime/ gitignore);README 含令牌配方与无头环境实验结论 | examples/client-plane/README.md |
| E4 | SDK/host 核心代码零改动(本刀不改共享代码;grep 影响分析见 §5) | git status 仅新增文件 + xtask 三处注册 |

## 2. 示例手工运行记录(真实进程)

中心:`./target/debug/conex-host examples/client-plane/host.toml`(2026-11-18);A/B 各一终端,
`CONEX_TOKEN=conex-client-plane-dev-token-{a,b}`。两侧全绿退出(非零码即 error 事件),实际输出:

client-a(完整):

```text
{"event":"start","client":"client-a","origin":"http://127.0.0.1:8790","group":"dev-lounge","peer":"client-b","principal":"client-a"}
{"event":"session","client":"client-a","role":"ui","principalId":"client-a"}
{"event":"ready","client":"client-a","linkId":"SSYmwcJCxhQ"}
{"event":"profile","client":"client-a","displayName":"client-a","groupKey":"b8db1d4788d2ab88","visible":true}
{"event":"discover","client":"client-a","target":"p5ID7jm1sc8","peerName":"client-b"}
{"event":"hello","client":"client-a","target":"p5ID7jm1sc8","ask":false,"reply":"pong","roundTripMs":"0"}
{"event":"hello-question","client":"client-a","fromName":"client-b","text":"what is your status?","payload":{"askedBy":"client-b","ready":"status?"}}
{"event":"hello-answered","client":"client-a","replyId":"1","answer":{"status":"online","shared":"client-plane demo","answeredBy":"client-a"}}
{"event":"upload","client":"client-a","fileId":"f1","name":"client-plane-notes.txt","mime":"text/plain","bytes":2448}
{"event":"status","client":"client-a","clientsOnline":"2","groupsOnline":"1","group":{"clientsOnline":"2","roundTrips":"4","filesShared":"1","sharedBytes":"2448"}}
{"event":"bye-received","client":"client-a","phase":"done"}
{"event":"done","client":"client-a"}
```

client-b(完整):

```text
{"event":"start","client":"client-b","origin":"http://127.0.0.1:8790","group":"dev-lounge","peer":"client-a","principal":"client-b"}
{"event":"session","client":"client-b","role":"ui","principalId":"client-b"}
{"event":"ready","client":"client-b","linkId":"p5ID7jm1sc8"}
{"event":"profile","client":"client-b","displayName":"client-b","groupKey":"b8db1d4788d2ab88","visible":true}
{"event":"discover","client":"client-b","target":"SSYmwcJCxhQ","peerName":"client-a"}
{"event":"hello-received","client":"client-b","fromName":"client-a","text":"hello from client-a","ask":false}
{"event":"hello-question","client":"client-b","target":"SSYmwcJCxhQ","ask":true,"answer":{"answeredBy":"client-a","shared":"client-plane demo","status":"online"},"roundTripMs":"0"}
{"event":"share-changed","client":"client-b"}
{"event":"files-listed","client":"client-b","count":1,"fileId":"f1","name":"client-plane-notes.txt","owner":"client-a","size":"2448"}
{"event":"downloaded","client":"client-b","fileId":"f1","bytes":2448,"matches":true}
{"event":"status","client":"client-b","clientsOnline":"2","groupsOnline":"1","group":{"clientsOnline":"2","roundTrips":"4","filesShared":"1","sharedBytes":"2448"}}
{"event":"bye-sent","client":"client-b","target":"SSYmwcJCxhQ"}
{"event":"peer-gone","client":"client-b","clientsOnline":"1","filesShared":"0"}
{"event":"done","client":"client-b"}
```

脚本内断言逐条成立:ask=false 自动应答 reply="pong";ask=true 的 answer
逐字段回到发送方;B 在 `conex/share-changed` 推送之后才列表;下载 2448 字节
与上传逐字节一致;`clientsOnline="2"`、`filesShared="1"`、`sharedBytes="2448"`、
`roundTrips="4"`(两次问候、两端计数;uint64 十进制字符串过 JSON 面);
A 断开后 `clientsOnline="1"` 且 A 的文件随链路回收(`filesShared="0"`,
下载 404 由 e2e 断言)。`roundTripMs="0"` 为亚毫秒环回的真实测量(渲染为
"<1 ms"),非未测量。

## 3. e2e 实际输出(真实进程)

`cargo run -p xtask --locked -- e2e --suite client-plane`(2026-11-18):

```text
CP-01 expected=three ui-role visitors via login/session/ticket/wss actual=joined links 4oNig24bqy8 hCsuAPgTulY H6m799ToU2M ok
CP-02 expected=list scoped to own group, group text never echoed actual=alice 2 rows, outsider 1 row ok
CP-03 expected=ask=false hello auto-acknowledged actual=reply=pong roundTripMs="0" ok
CP-04 expected=ask=true hello carries the target's answer actual=answer={"answeredBy":"client-a","status":"online"} ok
CP-05 expected=cross-group hello forbidden, target never pushed actual=code=-32002 target-clean ok
CP-06 expected=push to peer, outsider silent, byte-exact download actual=4096 bytes, listing 1 row ok
CP-07 expected=connection/list own link; status clientsOnline=3 groups=2, own row 2 clients / 1 file / 4096B actual=ok
CP-08 expected=disconnect reclaims files and drops count actual=download=404 clientsOnline=2 filesShared=0 ok
client-plane: two ui-role clients greeted, shared and asserted; cross-group hello refused (links 4oNig24bqy8, hCsuAPgTulY)
```

| 场景 | 覆盖 | 备注 |
|---|---|---|
| CP-01 | ui 准入四步:`/web/login`(Bearer+Origin)→ `/web/session`(cookie+Origin)→ `/tickets`(cookie+Origin+CSRF,每票一链路)→ `/wss?ticket` Origin 绑定 + hello/ready | 三个访客各自独立 cookie/链路 |
| CP-02 | `client/list` 组隔离;组文本是加入密钥、永不回显(含 caller 自己);组外只见自己 | clients.rs 组键语义 |
| CP-03 | ask=false 问候被目标 SDK 自动应答(reply=pong),往返实测 | broker.rs hello 参数 ask=false |
| CP-04 | ask=true 问候:目标进程作答,answer 逐字段回到发送方 | SDK 对 ask=true 不代答 |
| CP-05 | 组外 hello Forbidden(-32002),目标零推送 | 组是隔离边界,在 send_hello 判定 |
| CP-06 | 同组推送三角:上传 → 对端收 `conex/share-changed` → 列表归因(ownerName/size)→ 下载逐字节一致;组外不推送 | share_http + clients.notify_group |
| CP-07 | `connection/list`(ui 角色)只含本人链路;`client/status` clientsOnline=3、groupsOnline=2、本组行 clientsOnline=2/roundTrips≥2/filesShared=1/sharedBytes=4096、label 恒空 | broker.rs 状态投影 |
| CP-08 | 断开回收:文件行随链路消失(下载 404,与未知 id 不可区分)、clientsOnline=3→2、组内 filesShared=0 | share.remove_owner 语义 |

## 4. 门禁与其他检查

- `cargo fmt --all -- --check`:过。
- `cargo clippy --workspace --all-targets --locked -- -D warnings`:过(含新增文件)。
- `bun run typecheck`(sdk + web):过。
- `bun install --frozen-lockfile`:无变化(示例零新增 npm 依赖)。
- `bun test sdk/typescript/tests`(ws-client 6/6 等):过。
- 示例与 e2e 均未 push、未 commit,留待统一审查。

## 5. 影响分析与实现说明

- **本刀未改任何 host/SDK 共享代码**。改动面:`xtask/src/{main,e2e,check}.rs` 三处
  纯注册(新 mod、match 分支、STEPS 追加一项),`xtask/src/client_plane_e2e.rs` 全新
  自包含(依赖 xtask 既有 crate:reqwest/tokio-tungstenite/futures/tokio/serde_json/
  sha2/hex/tempfile/conex-proto,Cargo.lock 无新增)。
- codebase-memory-mcp 本会话未连接;影响分析以 grep 全量枚举替代:新增调用点只有
  `e2e.rs::run` 的 match 分支与 `check.rs::STEPS`(两者均为枚举式注册,无动态分发),
  host 侧被测面(`/web/login`、`/web/session`、`/tickets`、`/wss`、`client/*`、
  `/web/files*`)全部只读调用,未调用任何未导出符号。
- **无头环境实验结论**(已写入 examples/client-plane/README.md,供后续刀复用):
  Bun 的 fetch 接受显式 `cookie`/`origin` 受限头;Bun 的 WebSocket 接受
  `{ headers: { origin } }` 选项(SDK `createWebSocket` 逃生口)。因此示例零第三方
  依赖;Node.js 环境的退路(npm `ws` 包 / undici)同样写在 README。这一路径与既有
  `xtask e2e --suite connected-landing-web` 的做法一致。
- ui 会话令牌路径而非访客路径:示例惯例要求 CONEX_TOKEN + host.toml 摘要;访客路径
  (`[web_guest]` + 无 cookie 的 `/web/session` 自发会话)同为 ui 角色且可用,README
  如实记录了两条路径的关系。

## 6. 明确未交付(诚实清单)

- **浏览器双标签场景未自动化**:两个"客户端"由两个无头进程扮演;真实浏览器里
  "同 cookie 两标签 = 两链路"的 UI 路径由 `crates/conex-host/tests/web_auth.rs` 与
  `ui_links.rs` 单元级覆盖,但没有 Playwright 级别的端到端自动化。
- **累计/聚合计数属刀12**:`client/status` 的 host 生命周期累计口径(如会话总数、
  历史往返)未在本刀断言;本刀只断言在线时点计数( clientsOnline/groupsOnline/
  roundTrips/filesShared/sharedBytes)。
- **分块上传与 Range 预览未进示例**:`/web/files/uploads/*`、Range/304/ETag 语义由
  `crates/conex-host/tests/share.rs` 既有测试覆盖;示例只走一次性 `POST /web/files`
  与整段下载。
- **e2e 未覆盖 cp 级"hidden 客户端"分支**:`visible=false` 的隐藏语义(host 单元与
  broker 判定已覆盖)未编入本套件场景,避免与既有测试重复;如需可加 CP-09。
- **示例脚本未纳入 `bun run typecheck` 范围**(tsconfig include 仅 sdk/typescript 与
  web);两个脚本按 strict 风格书写并人工核对,未挂进门禁。
