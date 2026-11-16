# 直连入口多地址 + 工作台总览 + LLM 网关部署 验证记录

> 日期：2026-11-15。范围：节点 `direct_listen` 多地址化与 bind fail-fast（P5.3 修正）、
> 工作台「总览」默认视图与直连自检（设计增补 §6）、hub 侧 LLM 网关部署配置
> （`docker/host.toml`）与防漂移测试、节点侧 llm 模块接线。
> 上游：[私有 MVP 运行手册](../runbooks/private-mvp.md) §0/§2/§4、
> [MVP 架构基线](../design/2026-10-29-conex-private-platform.md)、
> [LLM 提供者架构增补](../design/2026-11-12-conex-llm-provider-relay.md)。
> 运行人：李书志 / 工作目录 `/Volumes/Data/Projects/conex`（macOS arm64）。

## 0. 命令清单（实际运行顺序）

```bash
cargo test -p conex-agent --offline                  # §1 全套件（含 node_config 新用例）
cargo test -p conex-host --offline --test deploy_config   # §2 部署配置防漂移
# §3 本地挂载验证：docker/host.toml 路径改写副本实启 hub + curl 探测
cargo xtask e2e --suite private-network              # §4 直连/授权路径回归
cargo xtask e2e --suite private-llm                  # §4 网关端到端（真实 hub+node+fixture 上游）
bun run typecheck && bun run build:web               # §5
# §6 线上节点重启（release）+ 双地址绑定/快照核对
# §7 真实 Chrome：scripts/verify-private-workbench.ts（本地 hub+node 环境运行）
#    截图写 docs/verification/assets/direct-*.png（本记录自有前缀，不覆盖 P7 的 p7-*.png）
```

## 1. `cargo test -p conex-agent --offline`

```text
running 53 tests
test result: ok. 53 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.96s
```

node_config 新增 5 例（`direct_listen` 由 `String` 改为 `Vec<String>`，单值/数组二合一）：

- `direct_listen_accepts_single_string_backward_compatible` —— 旧单值 TOML 语义不变
- `direct_listen_accepts_loopback_and_remote_list` —— loopback+LAN 数组 + `allow_remote_direct` 通过
- `direct_listen_rejects_remote_address_without_ack` —— 非 loopback 无确认开关拒绝
- `direct_listen_rejects_empty_bad_and_duplicate_entries` —— 空列表 / 非法地址 / 重复条目拒绝

配套改动：`DirectApi::spawn` 改收已绑定 `TcpListener`（bind 移出 task）；`node.direct_settings()`
返回 `Vec` 且 verifier 失败成为启动错误；`run_node` 逐地址先 bind 后 spawn，任一失败拒绝启动
——修复此前「bind 失败只在收尾才被 await 到、直连入口静默消失」的缺陷。

## 2. 部署配置防漂移（新增 `crates/conex-host/tests/deploy_config.rs`）

```text
running 1 test
test docker_host_toml_loads_and_validates ... ok
test result: ok. 1 passed; 0 failed
```

把 Dokploy 实际使用的 `docker/host.toml` 钉在当前 schema 上（load 期完整校验：
键、取值范围、publish/consume 与契约交叉验证）；签名钥是 `env64:` 来源、值在运行期才
解析，load 不需要环境变量。动机：P10 网关代码先合入、部署配置后补，期间唯一的暴露
信号是线上 `/v1/models` 404。

## 3. 本地挂载验证（`docker/host.toml` 的网关段真实挂载）

路径改写副本（`/tmp`、listen 127.0.0.1:18787、web_root=web/dist、dummy 签名钥）实启 hub：

```text
--- /v1/models (无凭据) ---  401  {"error":{"message":"missing bearer credential","type":"authentication_error"}}
--- / (web) ---              200
--- /private/directory ---   401
```

401 = 网关路由挂载且等待 API key（线上当前 404 = 未挂载；push 后即翻转）。同时证明
`docker/host.toml` 的 conex.llm 契约 / publish / consume / `[llm_gateway]` 全部通过
load 期交叉校验。API key：明文一次写入 `~/.conex/home-node/llm-keys.txt`（0600），
config 只存 sha256（已核对一致）。

## 4. e2e 两套件

```text
$ cargo xtask e2e --suite private-network
private-network acceptance: all scenarios passed

$ cargo xtask e2e --suite private-llm
llm L04 relay /v1/models ok models=["fixture-mini"]
llm L01 stream=false ok content=String("hello from fixture")
private-llm acceptance: all scenarios passed
```

两套件均在改动后的 agent crate（多监听 + fail-fast）之上以真实 hub + 真实节点进程运行；
private-llm 覆盖 L01–L04 可自动化部分。

## 5. TS 门禁与构建

```text
$ bun run typecheck   # sdk + web tsc --noEmit，exit 0
$ bun run build:web   # dist/app.js + style.css 产出，exit 0
```

`cargo clippy -p conex-host --all-targets` 与 `-p conex-agent` 无警告。

## 6. 线上节点（home-node）重启与新形态核对

- 清理两个周五遗留的 debug `conex-agent`（`/tmp/conex-llm-*` e2e 残留，独立数据目录）。
- `cargo build --release -p conex-agent` 后经 `start.sh` 重启。
- `lsof`：**`localhost:7451` 与 `mac.lan:7451` 同时 LISTEN**（多地址生效），hub 链路
  ESTABLISHED；两地址 `curl /wss` 均 400（入口在，需升级头）。
- operator socket 快照：`startupErrors: []`；workbench 包 4 模块 ——
  agent gen7（unpublished=direct-only）、metrics gen7、relations gen7、
  **llm gen2 / conex.llm / publication=registering**（hub 侧批准尚未上线前的如实投影，
  push 后翻转）。
- 期间发现并修正：`file:` 凭据在应用包**解析期**校验，key 文件不存在导致整个应用包
  拒绝启动（agent/metrics/relations 一起消失）。`api_key_backend` 改为注释占位，与
  `base_url` 一起由用户启用（node.toml TODO 注释已写明该约束）。

## 7. 真实 Chrome 验收（适配总览默认视图）

环境：本地真实 hub（`docker/host.toml` 路径改写副本，含 `[llm_gateway]`）+ 本地真实
节点（OMP/metrics/relations，直连 `127.0.0.1:7461`）。`scripts/verify-private-workbench.ts`
为总览默认视图做了适配：登录流补齐 P7 之后加入的建号/重密表单（引导码登录必然先过
provision/reset 才进工作台）、直连自检改为显式断言（`data-testid` 徽标）、地址对齐
helper（`CONEX_VERIFY_NODE_ADDRESS`）、失败诊断环（console 错误 + 正文尾部 + 截图）。

```text
ok   login view accepts the bootstrap code and renders the workbench
ok   overview is the default view after login
ok   directory shows the registered node identity
ok   module inventory lists the agent contract
ok   test connection establishes the direct channel end to end
ok   agent endpoint and workspaces discovered over the direct channel
ok   conversation created; composer enabled
ok   real model streaming completed and the assistant reply rendered
ok   pending interaction surfaced in the approval banner
ok   deny answer resolved the interaction and the turn completed
ok   cancel reached the cancelled terminal state in the projection
ok   server metrics render real live samples from the node
ok   graph view tags the conversation through the relations module

13/13 checks passed
```

截图（本记录自有前缀 `direct-*.png`）：`direct-01-overview.png`（总览默认视图）、
`direct-02-conversation.png`、`direct-03-interaction.png`、`direct-04-servers.png`、
`direct-05-graph.png`。P7 的 `p7-*.png` 仍是 web-p7.md 当时拍下的历史证据，未被本次
覆盖——证据是历史记录，一轮验收不得改写另一轮记录的截图。

过程中确认的三个环境坑（非产品缺陷，验收惯例归档）：

1. 中途崩溃的场景不 logout → 每主体 8 个 web 会话槽耗尽（429
   web session capacity exceeded），重启 hub 清空（会话在 hub 内存）——P7 证据页同款坑，
   本次因多次中断重跑再次踩中。
2. 被中断场景留下的 OMP 活动会话占满 `max_concurrent_sessions` → 新提交被拒
   （"omp concurrent session limit reached; active sessions are not preempted"，A13
   语义正确行为）——重启节点清槽。
3. `file:` 凭据在应用包**解析期**校验（见 §6），与 §4 的 llm 配置启用顺序约束。

## 8. 首轮验收暴露并修掉的真实缺陷：换地址后旧报错不消失

首轮拍下的总览截图里，页眉是绿色「直连」、地址是 `127.0.0.1:7461`，正文上方却挂着一条
红色 `Failed to fetch`——同一屏里既说连上了又说失败。原因是 `use-workbench.ts` 的
`loadError` 只在**成功**时被清空，地址变化时没人作废它：地址从默认的 `127.0.0.1:7451`
改成 `:7461` 之后，旧地址下失败的 invoke 留下的报错仍挂在页面上，直到下一次成功调用
才被覆盖。总览的职责就是「如实呈现」，挂着过期报错等于拿旧结论冒充现状。

修法：地址或节点变化时，与旧通道、旧通道状态一起把 `loadError` 清空——错误属于它发生
时的那个地址，换了地址就作废（`web/src/hooks/use-workbench.ts`）。

复验：改动后重跑本记录 §7 的全部场景，13/13 通过，截图重拍，红色 `Failed to fetch`
不再出现。

同一轮还发现并修掉一处**证据归属**问题：验收脚本把截图写死到 `p7-*.png`，直接覆盖了
`web-p7.md` 引用的 P7 历史证据（`p7-02`…`p7-05` 全被改写）。证据是历史记录，一轮验收
不该改写另一轮记录的截图。已把本记录截图改用自有前缀 `direct-*.png`，P7 的 `p7-*.png`
按原样恢复（字节一致）。

## 未验证项 / 待用户执行

1. **push dev 上线 hub 配置**：上线前线上 `/v1/models` 仍 404、llm 模块 publication 停在
   registering；上线后 `/v1/models` 无凭据应 401、总览中继探针应显示已挂载。
2. **omniroute 实接**（node.toml `base_url` + `omniroute-api-key.txt` 0600）：填好后
   provider 健康转 live、外部 OpenAI 兼容客户端以 primary key 调 `/v1/chat/completions`
   才算 L07 半边落地。
3. **`conex-node.lszio.space` TLS 证书链**（家庭反代侧）：curl 报 unable to get local
   issuer certificate，且本机 DNS 经 fake-IP 代理有干扰；修复前跨机直连不可用，
   失败详情可在总览「测试连接」查看。
4. **两机公网 live（L05–L07 全量）与 PNA**：仍未执行，归属不变。
5. hub 静态资源 `no-store` 缓存策略未改（已知 pitfall，单独一轮）。
