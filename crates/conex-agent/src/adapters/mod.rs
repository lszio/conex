//! Agent 后端适配器（docs/plans/2026-10-31-conex-mvp-p3.md、-p4.md）。适配器是
//! 普通节点模块：`conex.agent/1` 契约的方法经既有 invoke 路径分派，不新增顶层
//! JSON-RPC 方法；领域状态机以节点 SQLite 为唯一权威，后端帧只提供观察。
pub mod codex;
pub(crate) mod common;
pub mod omp;

/// 调用方权限判定：字面点号形式（counter/read -> counter.read）或 agent 权限类。
/// agent 权限类单源 [`conex_proto::agent_domain::required_permission`]（契约
/// §1，刀9 分派单源；此前这里手抄一份 18 项映射，proto 死表借此获得活消费
/// 方）。方法名与权限类不一致时不允许字面点号权限绕过语义：权限类与操作
/// 一一对应，未映射的操作必须拒绝。node.rs 的两个 invoke 路径与 assembly
/// 的 exposed_methods 过滤共用此判定。
pub fn method_allowed<'a, I>(permissions: I, method: &str) -> bool
where
    I: IntoIterator<Item = &'a String>,
{
    let dotted = method.replace('/', ".");
    let class = conex_proto::agent_domain::required_permission(method);
    let mut matched = false;
    for permission in permissions {
        if *permission == dotted {
            matched = true;
        }
        if class.is_some_and(|class| *permission == class) {
            matched = true;
        }
    }
    matched
}

#[cfg(test)]
mod tests {
    use super::method_allowed;
    use std::collections::BTreeSet;

    #[test]
    fn agent_methods_require_contract_permission_classes() {
        let mut permissions = BTreeSet::new();
        permissions.insert("counter.read".to_string());
        assert!(!method_allowed(&permissions, "agent/executions/submit"));
        assert!(!method_allowed(&permissions, "counter/add"));
        permissions.insert("agent.execute".to_string());
        assert!(method_allowed(&permissions, "agent/executions/submit"));
        assert!(!method_allowed(&permissions, "agent/executions/cancel"));
        // 未映射的方法没有权限类，不能靠泛化前缀放行。
        assert!(!method_allowed(&permissions, "agent/executions/unknown"));
        permissions.insert("agent.interact".to_string());
        assert!(method_allowed(&permissions, "agent/interactions/respond"));
        let literal = ["agent.endpoints.list".to_string()]
            .into_iter()
            .collect::<BTreeSet<_>>();
        assert!(method_allowed(&literal, "agent/endpoints/list"));
    }
}
