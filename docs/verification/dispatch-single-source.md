# 刀9:分派单源 —— 验证记录

> 状态:已实施(2026-11-19,基于 dev@5c46c4f)。本页只记录实际执行并通过的结果;
> 未执行项在"明确未交付"如实标注。权威:per-kind provider 知识单源
> `conex_assembly::provider_kinds`;agent 领域方法目录与权限类单源
> `conex_proto::agent_domain`(AGENT_METHODS / required_permission);适配器词表
> 单源同文件 ADAPTER_OMP/ADAPTER_CODEX/ADAPTER_BUILTIN/ADAPTERS;UI 方法集单源
> `conex_host::web_auth::UI_METHODS`。

## 1. 交付范围与断言清单

| 项 | 交付 | 断言 |
|---|---|---|
| B4 | agent 目录三抄合一:conex-agent `agent_registry_contracts` 的 18 字面量改为 `AGENT_METHODS` 派生;`agent_contract` 的 18 个方法键改引 proto 具名常量;`agent_permission_class`(18 项权限映射手抄)删除,`method_allowed` 及两个适配器测试直接消费 `conex_proto::agent_domain::required_permission` | 三份抄本与 proto 权威比对一致(§2);proto 权威表获得生产活消费者(A3 激活);omp/codex 的 `registry_names_match_installed_contract` 测试继续强制注册表 = 契约键 |
| B2 | per-kind 描述表 `conex-assembly/src/provider_kinds.rs`:`kind + attachment_kind + factory + validate + build + accepts_agent_id`;host 三调用点(config.rs 校验、serve.rs build_installation、catalog.rs attachment_kind)统一查表;`factories()` 由表派生;source-remote 的 validate 入表、路由特例与 build 保留 host 侧(注释钉明);`CredentialBackend`/`CredentialBinding` 迁至 conex-core(装配表可产出绑定);删 `FACTORY_KIND` 死常量 | provider JSON 逐字节不变(§5);校验错误文本逐条保留;新增 kind = 表加一项,漏改 host 调用点即查表失败 |
| UI | `web_auth::UI_METHODS` 常量单源;`allowed_ui_method` 与 tickets.rs 能力清单都消费它 | 两处比对一致(§2);WSS 门禁与 ticket 能力发放永远同步 |
| B1 | proto `ADAPTERS` 改 pub 并拆出具名常量;omp/codex `ADAPTER` 别名、metrics/relations `builtin`、assembly.rs 注册名全部改引常量 | 新增适配器时:词表、适配器实现、装配注册三处必须同步,漏改即编译失败或词表校验拒绝 |
| P1 | `P1_PROVIDES` 加权威化注释(逐项钉 method_family 族归属、agent/register|heartbeat 手写原因、stream/* transport-only);ws_transport stream 分派加同款一行;broker dispatch_access/dispatch_client 补 http.rs exposure 总述交叉引用 | 不派生、不改清单内容;注释即映射关系契约 |

## 2. 三处"替换前比对"结果(硬纪律,先比对后改)

**比对方式**:dev@5c46c4f 工作树逐字面量人工比对,逐项列名核对;发现漂移即停刀。
结果:**三处全部一致,无漂移,未发生"停下报告"分支**。

1. **agent 方法目录/权限类**:proto `AGENT_METHODS`(18)≡ `agent_registry_contracts`
   18 个名字(集合相等,仅顺序不同)≡ `agent_contract` 18 个方法键(集合相等);
   proto `required_permission` ≡ `agent_permission_class`(12 read → agent.read、
   create → agent.create、submit|steer → agent.execute、cancel|subagents-cancel →
   agent.cancel、respond → agent.interact;对任意输入含未知方法逐分支等价)。
2. **UI 方法集**:`tickets.rs` 9 项能力清单 ≡ `web_auth::allowed_ui_method` 9 项
   (endpoint/list、connection/list、client/list、client/profile、client/status、
   client/hello、source/list、source/read、source/search)。
3. **适配器词表**:omp/codex `ADAPTER`、metrics/relations `builtin`、assembly
   注册名与 proto `ADAPTERS` 拼写一致(本处无两份可运行抄本可比,为引用改写前
   的拼写核对)。

## 3. grep 影响分析(mcp 未连接声明)

**影响分析方式声明**:codebase-memory-mcp 未连接,本刀影响分析为全仓 grep
逐符号枚举调用方,非图分析;以下清单为改动前实测 grep 结果。

| 共享符号 | 改动前调用方(grep 全量) | 处置 |
|---|---|---|
| `agent_permission_class` | adapters/mod.rs(自身+method_allowed)、omp.rs:372(测试)、codex.rs:1266(测试) | 删除,三个调用点改引 proto `required_permission` |
| `method_allowed` | adapters/mod.rs:34(定义)、node.rs:518、node.rs:579、assembly.rs:284、mod.rs 测试 | 函数保留,内部换源;调用点零改动 |
| `agent_registry_contracts` | common.rs(定义)、assembly.rs:122、assembly.rs:141、omp.rs:337/367(测试)、codex.rs:1237/1264(测试) | 函数保留改派生;调用点零改动 |
| `AGENT_METHODS`/`required_permission` | 仅 proto 内部(定义+同文件 :664 测试,生产引用 0 处) | 新增生产消费者(见 B4 行) |
| `allowed_ui_method` | web_auth.rs(定义)、ws_transport.rs:1176 | 函数保留改查表;调用点零改动 |
| `SUPPORTED_KINDS`/`SUPPORTED_REMOTE_METHODS` | config.rs:11(定义)、config.rs:569、config.rs:623 | 删除,并入装配表;全仓无其他引用 |
| `attachment_kind`(host catalog.rs 私有 fn) | catalog.rs:53(唯一消费点) | 保留函数壳,实现改查表 |
| `FACTORY_KIND`(provider-http-catalog) | 全仓 0 引用(死常量) | 删除 |
| `CredentialBackend`/`CredentialBinding` | host credentials.rs(定义)、serve.rs:28/682/684、host tests/credentials.rs、provider-http-catalog tests/support/mod.rs:15 | 迁至 conex-core::types,host `pub use` 再导出,`conex_host::` 路径不变,全部既有引用零改动 |
| `host_of` | serve.rs:752(定义)、serve.rs:651(唯一调用) | 迁入装配表 build(唯一使用方随之迁移) |
| `"omp"`/`"codex"`/`"builtin"` 字面量 | omp.rs:37、codex.rs:42、metrics.rs:139、relations.rs:32、assembly.rs:120/139 | 改引 proto 常量;omp.rs:343、codex.rs:1248 的 `backend_binary` 是后端二进制名,不是 adapter 词表,保留字面量 |
| `factories()`/`register_all` | assembly lib.rs(定义)、serve.rs:73(register_all)、assembly tests/assembly.rs | 签名不变,实现改表派生;调用点零改动 |

## 4. B2 表设计选择:struct 表(静态函数指针数组),不用 trait

选择 `static PROVIDER_KINDS: [ProviderKindEntry; 3]`(struct of `fn` 指针)而非
trait 对象/泛型,理由:

- **依赖方向**:host 的 `EndpointConfig`、`CredentialBackend` 不可能反向进入
  conex-assembly;表只能以"装配侧输入视图"(`EndpointSpec`/`AgentSpec`,由 host
  在校验与构建入口各构造一次)+ core 类型(`Target`/`CredentialKey`)为语言。
  trait 泛型无法跨这条依赖缝, dyn 对象徒增间接层。
- **编译器强制**:静态表项必须给全 `kind/attachment_kind/factory/validate/build/
  accepts_agent_id`,新增 kind 漏任何一项即编译失败;`factory: Option` 与
  `build: Option` 的 None 语义被表内不变式钉死(测试断言两者同时为 None,即
  反向路径),`factories()` 只派生 `factory: Some` 项。
- **改动面最小**:三个 host match 全部换成查表,行为逐分支等价;`factories()`
  从手写两项变为表派生,注册根自述("the only place provider factories are
  registered")保持成立。

## 5. wire 逐字节不变证据

- provider JSON 构造逐分支原样迁移:source-fs `{"root": ...}`;source-http-catalog
  `{}` + 可选 `maxResponseBytes`;source-remote `{}`(host 侧 None 分支)。
  Target/TlsTrust/CredentialKey 字段逐一照抄,含 `env:`/`file:` 前缀解析与
  "credential_name and credential_backend must be provided together" 的安装期
  错误语义。
- 校验错误文本逐条保留(config 校验带 endpoint id,build 侧不带),错误码同为
  `ErrorCode::Internal`(host `invalid()` 原样复用)。
- 钉子:host 全部安装相关集成测试原样未改且全绿(agent_link、share、blob_ownership、
  remote_source、endpoint_catalog、deploy_config、s1_* 等,§6);assembly
  tests/assembly.rs(注册 kind 清单)原样绿;新增 provider_kinds 单测 4 条
  (表覆盖不变式、fs JSON 形状钉、remote validate 全分支、host_of)。

## 6. 门禁实测(2026-11-19,全部通过)

```text
cargo fmt --all -- --check                                     ok
cargo clippy --workspace --all-targets --locked -- -D warnings  ok
cargo test --workspace --locked                                 exit 0;89 个测试二进制,635 passed / 0 failed
bun run typecheck (sdk/typescript + web tsc --noEmit)           exit 0
bun test sdk/typescript/tests                                   173 pass / 2 skip / 0 fail(两个 skip 为既有行为)
cargo run -p xtask --locked -- generate --check                 generated artifacts are up to date
cargo run -p xtask --locked -- conformance --vectors conformance/vectors/p0
                                                                Rust and TS agree on conformance/vectors/p0
cargo run -p xtask --locked -- e2e --suite s1-capabilities      exit 0;A01..A12 全 ok;TS 107 pass / 0 fail;rust 侧钉子测试通过
cargo run -p xtask --locked -- e2e --suite module-principals    exit 0;M-A01..M-A06 全 ok(agent 目录消费方:agent_registry_contracts/权限类单源路径)
cargo run -p xtask --locked -- e2e --suite client-plane         exit 0;CP-01..CP-08 全 ok(UI_METHODS 单源路径:ticket 能力清单 + WSS allowed_ui_method)
```

说明:`generate --check` 虽未动 schema/生成物(本刀只改手写 Rust),因触碰
conex-proto 源文件仍按任务门禁执行,结果 up to date。TS 镜像
(sdk/typescript/src/agent-domain.ts)本刀未改,一致性由 conformance vectors 仲裁
(p0 向量通过)。

## 7. 明确未交付

- **validate_agent_output 未接入生产发布路径**:proto 侧 output 严格校验仍是
  conformance/测试专用;接入发布属行为变更,超出本刀(方向性:后续刀若接,应
  在 host invoke 返回前挂 `conex_proto::agent_domain::validate_agent_output`,
  并补向量)。
- **source-remote 路由特例保留 host 侧(理由)**:反连路由由 host 私有的
  `crate::remote::routes` 构造,依赖 HostSide 连接注册表与运行时连接管理,
  装配层不可见;故表内 `factory`/`build` 为 None,特例以注释钉在 serve.rs
  (授权接线与路由安装两处),validate(纯 config 知识)入表。
- **stream/* transport-only 文档化(不派生)**:`P1_PROVIDES` 与
  `method_family` 均不含 stream/*,仅在 serve.rs 与 ws_transport.rs 双向注释;
  任何一侧改动都以注释互指为核对义务,未建派生机制。
- **assembly.rs:158/:179(node-metrics/node-relations 注册名)**:该二名是装配
  实现 id,不属于 proto 适配器词表,无 proto 权威常量可引;按"注册字符串同改"
  的精神改为实现模块自身常量(`modules::metrics::IMPLEMENTATION_ID`/
  `modules::relations::IMPLEMENTATION_ID`),单源落地但不进 proto。若后续刀
  认为内置模块 id 应升入契约词表,另议。
- **assembly 的 P0_PROTOCOL/P0_VERSION 与 core registry 常量重复**:本刀未合并
  (公开 API 面变化,超范围);装配表派生 factories() 后该重复的影响面已限于
  两处常量。
