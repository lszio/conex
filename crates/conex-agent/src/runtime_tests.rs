use serde_json::json;

use conex_proto;
use conex_proto::wire::{decode_wire, encode_wire};

use super::{EndpointProvider, dispatch_local};
use crate::config::EndpointConfig;

fn endpoint(dir: &std::path::Path, methods: Vec<&str>) -> EndpointConfig {
    EndpointConfig {
        endpoint_id: "notes".into(),
        root: dir.into(),
        methods: methods.into_iter().map(String::from).collect(),
        resources: vec!["*".into()],
    }
}

#[tokio::test]
async fn local_read_routes_through_provider_handlers() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("hello.md"), "hello agent").expect("write fixture");
    let provider =
        EndpointProvider::new(&endpoint(dir.path(), vec!["source/read"])).expect("provider");
    let value = dispatch_local(
        &[provider],
        "source/read",
        json!({"resourceId":"hello.md"}),
        "notes",
        "alice",
        "tenant-a",
    )
    .await
    .expect("read");
    assert_eq!(value["text"].as_str(), Some("hello agent"));
    assert!(value["resource"]["revision"].as_str().is_some());
}

#[tokio::test]
async fn local_provider_rejects_traversal_unknown_endpoint_and_disabled_methods() {
    let dir = tempfile::tempdir().expect("tempdir");
    let provider =
        EndpointProvider::new(&endpoint(dir.path(), vec!["source/read"])).expect("provider");
    let traversal = dispatch_local(
        &[provider],
        "source/read",
        json!({"resourceId":"../secret"}),
        "notes",
        "alice",
        "tenant-a",
    )
    .await;
    assert!(traversal.is_err());
    let disabled = dispatch_local(
        &[],
        "source/read",
        json!({"resourceId":"a.md"}),
        "notes",
        "alice",
        "tenant-a",
    )
    .await;
    assert!(disabled.is_err());
    // Method not enabled on the endpoint config.
    let dir2 = tempfile::tempdir().expect("tempdir");
    let provider =
        EndpointProvider::new(&endpoint(dir2.path(), vec!["source/read"])).expect("provider");
    let wrong_method = dispatch_local(
        &[provider],
        "source/list",
        json!({"root":""}),
        "notes",
        "alice",
        "tenant-a",
    )
    .await;
    assert!(wrong_method.is_err());
}

#[test]
fn registration_payload_carries_per_endpoint_claims() {
    // 刀8b A2 wire 不变的常驻证据:generated `conex.AgentRegisterRequest` 的
    // pbjson 投影与改型前手写 json!(runtime.rs 旧实现,逐字保留在下)产出的
    // JSON Value 逐字段相等,装配进 protobuf 信封后 encode_wire 投影字节一致
    // (before/after 十六进制实测见 docs/verification/handshake-single-source.md
    // §7;serde_json::Value 键序为 BTreeMap 排序,与写入次序无关)。
    let legacy = json!({
        "agentId": "agent-a",
        "endpoints": [{"endpointId": "notes-a", "root": "*", "methods": ["source/read"]}],
        "hostOrigin": "conex://host.local",
    });
    let generated = serde_json::to_value(&conex_proto::AgentRegisterRequest {
        agent_id: "agent-a".into(),
        endpoints: vec![conex_proto::AgentEndpoint {
            endpoint_id: "notes-a".into(),
            root: "*".into(),
            methods: vec!["source/read".into()],
        }],
        host_origin: Some("conex://host.local".into()),
    })
    .expect("serialize");
    assert_eq!(generated, legacy);
    assert_eq!(
        serde_json::to_string(&generated).unwrap(),
        serde_json::to_string(&legacy).unwrap()
    );
    let endpoints = legacy["endpoints"].as_array().expect("endpoints");
    assert_eq!(endpoints[0]["endpointId"], "notes-a");
    assert_eq!(endpoints[0]["root"], "*");

    // The wire round-trips through the same envelope the host parses, and the
    // envelope projection is byte-identical for both constructions.
    let envelope = |input: serde_json::Value| {
        let request = conex_proto::Message {
            body: Some(conex_proto::message::Body::Request(conex_proto::Request {
                request_id: "01ARZ3NDEKTSV4RRFFQ69G5FAV".into(),
                method: "agent/register".into(),
                params: Some(conex_proto::CallParams {
                    context: Some(conex_proto::RequestContext {
                        provider_endpoint_id: "agent-mgr".into(),
                        plane: conex_proto::Plane::Broker as i32,
                        binding_id: None,
                        principal_id: String::new(),
                        tenant_id: String::new(),
                        space_id: String::new(),
                        registration_id: String::new(),
                        consumer_module: String::new(),
                    }),
                    timeout_budget_ms: 8_000,
                    input: Some(serde_json::from_value(input).unwrap()),
                }),
            })),
        };
        encode_wire(&request).expect("encode")
    };
    let legacy_encoded = envelope(legacy.clone());
    let generated_encoded = envelope(generated.clone());
    assert_eq!(legacy_encoded, generated_encoded, "wire projection changed");
    let decoded = decode_wire(&generated_encoded).expect("decode");
    match decoded.body.expect("body") {
        conex_proto::message::Body::Request(request) => {
            let input = request.params.expect("params").input.expect("input");
            let value = serde_json::to_value(&input).expect("json");
            assert_eq!(value["endpoints"][0]["endpointId"], "notes-a");
            // The host's strict decode (dispatch_agent) accepts the frame.
            let parsed: conex_proto::AgentRegisterRequest =
                serde_json::from_value(value).expect("host decode");
            assert_eq!(parsed.agent_id, "agent-a");
        }
        other => panic!("expected request, got {other:?}"),
    }
}

#[test]
fn inventory_payload_advertises_browser_endpoint_only_when_configured() {
    // The browser-facing direct entry rides the same inventory announcement
    // as the instance list; without configuration the key is absent so the
    // workbench sees "not advertised", never an empty string.
    let instances = json!([{"id": "inst", "modules": []}]);
    let advertised =
        super::inventory_payload(instances.clone(), Some("https://conex-node.lszio.space"));
    assert_eq!(advertised["instances"], instances);
    assert_eq!(
        advertised["browserEndpoint"],
        "https://conex-node.lszio.space"
    );
    let bare = super::inventory_payload(instances.clone(), None);
    assert_eq!(bare, json!({"instances": instances}));
    assert!(bare.get("browserEndpoint").is_none());
}

#[test]
fn heartbeat_and_empty_endpoints_keep_the_legacy_wire_shape() {
    // Heartbeat: `{"agentId": ...}` exactly as the handwritten json! sent.
    let heartbeat = serde_json::to_value(&conex_proto::AgentHeartbeatRequest {
        agent_id: "agent-a".into(),
    })
    .expect("serialize heartbeat");
    assert_eq!(heartbeat, json!({"agentId": "agent-a"}));

    // Degenerate empty-endpoints config: pbjson omits empty repeated fields,
    // so the runtime adapter re-inserts `"endpoints": []` to keep the wire
    // shape the host has always received (runtime.rs connect_once).
    let mut empty = serde_json::to_value(&conex_proto::AgentRegisterRequest {
        agent_id: "agent-a".into(),
        endpoints: Vec::new(),
        host_origin: Some("conex://host.local".into()),
    })
    .expect("serialize");
    assert!(empty.get("endpoints").is_none());
    if empty.get("endpoints").is_none() {
        empty["endpoints"] = json!([]);
    }
    assert_eq!(
        empty,
        json!({
            "agentId": "agent-a",
            "endpoints": [],
            "hostOrigin": "conex://host.local",
        })
    );

    // The host's register echo decodes strictly into the generated result
    // (generation is a JSON number on the wire, hence the u32 field).
    let echo = json!({
        "agentId": "agent-a",
        "generation": 3,
        "acceptedEndpointIds": ["notes-a"],
        "rejectedCapabilities": [],
    });
    let decoded: conex_proto::AgentRegisterResult =
        serde_json::from_value(echo).expect("decode echo");
    assert_eq!(decoded.accepted_endpoint_ids, ["notes-a"]);
    assert_eq!(decoded.generation, 3.0);

    // Heartbeat echo: uint64 maps to the canonical decimal string — the same
    // shape the handwritten `timestamp.to_string()` produced.
    let heartbeat_echo = serde_json::to_value(&conex_proto::AgentHeartbeatResult {
        agent_id: "agent-a".into(),
        heartbeat_at_ms: 1_700_000_000_000,
    })
    .expect("serialize heartbeat echo");
    assert_eq!(
        heartbeat_echo,
        json!({"agentId": "agent-a", "heartbeatAtMs": "1700000000000"})
    );
}
