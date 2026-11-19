# 刀10:workspace 清单卫生 —— 验证记录

> 状态:已实施(2026-11-19)。前置重勘后本刀从三子项收敛为一项,另两项是伪前提/已解决,核实记录如下。

## 1. 重勘结论(逐项)

- **A1(host dev-dep provider-http-catalog)**:伪前提——`git log -S` 证实 host 清单历史上从未有该 dev-dep;真实方向早已翻转(catalog 的 dev-deps 依赖 host,测试环在 catalog 自己的 tests/ 内)。刀9 已把 CredentialKey/Backend/Binding 迁 `conex-core::types`。**不做**;遗留的 catalog 测试经 host 再导出拿 `EnvFileStore`/`SecretReader` 属结构性下沉问题,不属卫生刀量级(记录为方向性)。
- **C6(codegen.lock 漂移)**:前提过时——仓库无 codegen.lock 文件,锁定由 `--locked` + generate --check 内容对比实现;`generate --check` 绿、257 个生成物全部入库、git 干净。**不做**。
- **A9(清单双向漂移)**:两项原认定一条仍成立一条已过时——members 显式缺 `crates/conex-assembly`(实际经 host 依赖隐式入会,cargo metadata 14 成员 vs 显式 13 行);agent 的 agent-domain 依赖已在(但裸 path 未走 workspace 继承,是 f93f7b9 约定的唯一例外);另发现 workspace.dependencies 的 `conex-agent` 条目全仓零引用(死条目)。

## 2. 实际改动(4 行)

- 根 `Cargo.toml` members 显式加 `crates/conex-assembly`。
- 根 `Cargo.toml` workspace.dependencies:`conex-agent` 死条目 → 换成 `conex-agent-domain` 声明。
- `crates/conex-agent/Cargo.toml`:`conex-agent-domain` 改 `.workspace = true`(补完继承约定)。

## 3. 验证

- `cargo check -p conex-agent --locked`:过(--locked 即 Cargo.lock 无漂移,清单改动未触碰依赖图)。
- 并入全门禁 `cargo xtask check`(与刀13 同批,见 docs/verification/counter-wire-canon.md §4)。

## 4. 明确未交付

- catalog 测试对 host `EnvFileStore`/`SecretReader` 的依赖下沉(独立 crate 或 core)——结构性改动,待后续刀。
- A9 中 agent 侧 `conex-assembly` 依赖:agent/src 零引用,不添加(非漂移)。
