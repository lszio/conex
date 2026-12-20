# Conex 框架开发指南

## 1. 编写一个强类型模块

使用 `conex_runtime::call_fn` 与 `stream_fn` 注册能力，输入输出类型只需派生 `Serialize` / `Deserialize` / `JsonSchema`，框架会自动完成反序列化校验与 JSON Schema 导出：

```rust
use async_trait::async_trait;
use conex_proto::{ConexError, ExportPolicy};
use conex_runtime::{CapabilityRegistry, Module, call_fn};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Deserialize, JsonSchema)]
struct GreetIn { name: String }

#[derive(Serialize, JsonSchema)]
struct GreetOut { message: String }

pub struct GreetModule;

#[async_trait]
impl Module for GreetModule {
    fn name(&self) -> &str { "greet" }

    fn register(&self, reg: &mut CapabilityRegistry) -> Result<(), ConexError> {
        reg.register(call_fn(
            "greet/hello",
            ExportPolicy::RelayAllowed,
            "Return a greeting message",
            false,
            |_ctx, input: GreetIn| async move {
                Ok(GreetOut { message: format!("Hello, {}!", input.name) })
            },
        ))
    }
}
```

## 2. 组合闭包（Composition）

任何能力处理器都可以通过 `ctx.call_local("metrics/snapshot", &input).await` 消费同节点上的其他能力，并将派生结果作为普通能力再导出。`CallContext` 会自动透传 `is_relayed`，因此无法通过组合模块绕过 `direct-only` 策略。完整代码见 `examples/02-composition/`。

## 3. 添加自定义中间件 `Layer`

实现 `conex_runtime::Layer` 并通过 `ConexNode::builder(cfg).with_layers(...)` 挂载，可在所有能力调用前后执行统一鉴权、限流、计量或脱敏逻辑。

## 4. 协议翻译边缘（Bridges）

Hub 内置两个标准 Bridge 作为范例：
- **OpenAI Bridge（`crates/conex-hub/src/bridges/openai.rs`）**：将 `llm/providers` 与原生流式 `llm/chat` 翻译为 `/v1/models` 和真 SSE `/v1/chat/completions`。
- **MCP Bridge（`crates/conex-hub/src/bridges/mcp.rs`）**：自动把所有在线 `RelayAllowed` 能力投影为 MCP `tools/list` 与 `tools/call`。

## 5. 示例与脚手架模板

- `crates/conex-demo`：零配置一键演示栈（Hub + 双节点 + OpenAI SSE + MCP + 内嵌工作台）。
- `examples/01-minimal-module`：50 行编写 `Call` + `Stream` 节点。
- `examples/02-composition`：基于 `metrics/snapshot` 组合导出 `summary/health`。
- `templates/module-rust`：新建自定义领域模块的最小 crate 模板。
- `templates/deploy-private`：公网 Hub Docker Compose + `hub.toml`/`node.toml` 部署模板。
