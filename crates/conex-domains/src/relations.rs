use async_trait::async_trait;
use conex_proto::domains::relations::{EntityEdge, EntityNode, RelationGraph, RelationSource};
use conex_proto::{ConexError, ExportPolicy};
use conex_runtime::{CapabilityRegistry, Module, call_fn};

/// Publishes entity relationships with explicit provenance (`Backend` / `Config` / `UserAnnotation`).
pub struct RelationsModule {
    node_id: String,
    export: ExportPolicy,
}

impl RelationsModule {
    pub fn new(node_id: impl Into<String>, export: ExportPolicy) -> Self {
        Self {
            node_id: node_id.into(),
            export,
        }
    }
}

#[async_trait]
impl Module for RelationsModule {
    fn name(&self) -> &str {
        "relations"
    }

    fn register(&self, registry: &mut CapabilityRegistry) -> Result<(), ConexError> {
        let node_id = self.node_id.clone();
        registry.register(call_fn(
            "relations/graph",
            self.export,
            "Return the entity relationship graph reported by this node",
            false,
            move |_ctx, _input: serde_json::Value| {
                let node_id = node_id.clone();
                async move {
                    Ok(RelationGraph {
                        nodes: vec![
                            EntityNode {
                                id: node_id.clone(),
                                kind: "node".into(),
                                label: node_id.clone(),
                                status: "online".into(),
                                tags: vec!["private".into()],
                            },
                            EntityNode {
                                id: format!("{node_id}:agent"),
                                kind: "agent".into(),
                                label: "Local Agent".into(),
                                status: "ready".into(),
                                tags: vec!["omp".into()],
                            },
                        ],
                        edges: vec![EntityEdge {
                            from: format!("{node_id}:agent"),
                            to: node_id,
                            relation: "runs_on".into(),
                            source: RelationSource::Config,
                        }],
                    })
                }
            },
        ))
    }
}
