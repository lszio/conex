# Conex 架构设计

## 1. 定位

Conex 是一个面向个人与私有基础设施的**分布式能力组合框架**。它不假设所有服务运行在同一台机器或同一个进程里，而是把每个设备上的自治运行时抽象为 **Node**，把公网协调与受约束中继抽象为 **Hub**，所有具体业务（LLM 提供者、Agent 适配器、服务器指标、实体关系图谱等）均以标准 **Module** 挂载在节点之上。

## 2. 五层正交抽象

1. **能力原语（`conex-proto` + `conex-runtime`）**：内核只认识三种交互原语——`Call`（单次请求-响应）、`Stream`（原生背压流式推送与取消）、`Watch`（快照 + 游标增量订阅）。
2. **模块与组合闭包（`Module` / `CallContext`）**：模块注册一组强类型能力，可通过 `CallContext::call_local` 组合本地能力并重新导出；组合结果与原子能力采用完全一致的消费方式。
3. **中间件管线（`LayerStack`）**：策略检查（`PolicyLayer`）、脱敏审计（`RedactingAuditLayer`）、限流与指标采集均通过可组合的 `Layer` 注入，不侵入业务实现。
4. **自治节点与协调中心（`conex-node` / `conex-hub`）**：
   - `conex-node` 主动建立出站 WebSocket 连接到 Hub，同时可独立监听本地/局域网直连端口。
   - 每次启动或重连递增单调 `generation`，Hub 拒绝旧代际覆盖，断线时在途调用一律标记为 `OutcomeUnknown`。
   - Hub 停机不影响节点本地运行与已授权直连。
5. **协议翻译边缘（`bridges`）**：Hub 边缘挂载标准翻译器，将已获准的 `RelayAllowed` 能力映射为外部生态协议（如 OpenAI `/v1` 真流式 SSE、MCP JSON-RPC `/mcp`）。

## 3. 单向 Crate 依赖边界

```mermaid
flowchart LR
    proto[conex-proto]
    runtime[conex-runtime]
    domains[conex-domains]
    hub[conex-hub]
    node[conex-node]
    demo[conex-demo]

    runtime --> proto
    domains --> runtime
    hub --> runtime
    node --> runtime
    demo --> hub
    demo --> node
    demo --> domains
```

严格禁止反向依赖（例如客户端或领域包依赖 `conex-hub`），保证每个核心组件都可独立作为 Rust 库被嵌入。

## 4. 安全与数据归属不变式

- **导出策略不可绕过**：标记为 `direct-only` 的能力既不能被 Hub 直接中继，也不能经由组合模块在 `is_relayed = true` 上下文中被间接转发。
- **敏感正文不落盘**：标记为 `sensitive = true` 的能力（如 `llm/chat`、`agent/submit`）在审计层只记录元数据与耗时，正文仅在转发期间流经内存。
- **凭据留在执行节点**：上游模型 API Key、本地工具凭据只存在于节点配置，不向 Hub 或客户端下发。
- **诚实失败**：网络在跨越发送边界后中断必须返回 `OutcomeUnknown`，禁止框架静默重试有副作用的操作。
