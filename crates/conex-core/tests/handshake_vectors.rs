//! C2(刀8b):共享握手向量 `conformance/vectors/p0/handshake.json`。
//!
//! 每个用例都是一段可执行的握手场景,帧内容由真实实现
//! (`ServerHandshake`/`ClientHandshake`)跑出 —— 生成器(下方 `#[ignore]`
//! 的 `regenerate_handshake_vectors`)驱动两侧真实状态机并记录帧与判定,
//! 禁止手编。消费方:
//!
//! - Rust:`handshake_vectors_drive_both_sides`(本文件,逐条驱动两侧);
//! - TS:`sdk/typescript/tests/handshake-vectors.test.ts`(假 WS server 逐条
//!   重放 client 侧用例,与 ConexWsClient 对断言);
//! - 门禁:`cargo xtask conformance --vectors conformance/vectors/p0` 将两侧
//!   一并纳入。
//!
//! `@helloId` 占位符:client 侧用例帧中的 hello 请求 id。Rust 消费方以
//! `with_id_source` 注入固定 ULID 并替换占位符;TS 消费方用 SDK 实际铸造的
//! id 替换。server 生成的 negotiation/binding id 是具体字面量,永不替换。

use serde_json::{Value, json};

use conex_core::transport_ws::{
    BootstrapError, BootstrapFrame, BootstrapState, ClientHandshake, ProfileId, ServerHandshake,
};

const ULID_HELLO: &str = "01ARZ3NDEKTSV4RRFFQ69G5FAV";
const ULID_OTHER: &str = "01ARZ3NDEKTSV4RRFFQ69G5FBB";
const ULID_NEG: &str = "01ARZ3NDEKTSV4RRFFQ69G5FAW";
const ULID_BIND: &str = "01ARZ3NDEKTSV4RRFFQ69G5FBB";
const HELLO_ID_PLACEHOLDER: &str = "@helloId";
const VECTOR_PATH: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../conformance/vectors/p0/handshake.json"
);

fn server_limits_s1() -> conex_proto::Limits {
    conex_proto::Limits {
        max_frame_bytes: 262_144,
        max_inflight: 16,
        max_queued_bytes: 1_048_576,
        timeout_ms: 5_000,
        max_subscriptions: 16,
        max_modules: 16,
    }
}

fn client_limits_s1() -> conex_proto::Limits {
    conex_proto::Limits {
        max_frame_bytes: 131_072,
        timeout_ms: 4_000,
        ..server_limits_s1()
    }
}

/// transport_ws::default_limits 的同值镜像(legacy 握手的 limits 恒为它)。
fn legacy_limits() -> conex_proto::Limits {
    conex_proto::Limits {
        max_frame_bytes: 1_048_576,
        max_inflight: 4,
        max_queued_bytes: 8_388_608,
        timeout_ms: 8_000,
        max_subscriptions: 0,
        max_modules: 0,
    }
}

const SERVER_PROVIDES_LEGACY: [&str; 2] = ["source/list", "source/read"];
const SERVER_PROVIDES_S1: [&str; 7] = [
    "module/list",
    "module/invoke",
    "module/cancel",
    "state/subscribe",
    "state/unsubscribe",
    "module/register",
    "module/unregister",
];
const CLIENT_PROVIDES_S1: [&str; 4] = [
    "module/invoke",
    "module/cancel",
    "state/subscribe",
    "state/unsubscribe",
];

fn limits_value(limits: conex_proto::Limits) -> Value {
    let mut value = json!({
        "maxFrameBytes": limits.max_frame_bytes,
        "maxInflight": limits.max_inflight,
        "maxQueuedBytes": limits.max_queued_bytes,
        "timeoutMs": limits.timeout_ms,
    });
    if limits.max_subscriptions != 0 {
        value["maxSubscriptions"] = limits.max_subscriptions.into();
    }
    if limits.max_modules != 0 {
        value["maxModules"] = limits.max_modules.into();
    }
    value
}

// ---- 真实状态机驱动(生成器与消费方共用)--------------------------------

fn legacy_server() -> ServerHandshake {
    let mut server = ServerHandshake::new_with_profiles_and_capabilities(
        &[ProfileId::JsonRpc2Wss],
        conex_proto::Plane::Broker,
        SERVER_PROVIDES_LEGACY
            .iter()
            .copied()
            .map(str::to_owned)
            .collect(),
        ULID_NEG.to_owned(),
    );
    // Legacy hello/ready 的 limits 恒为默认值(见 transport_ws),这里只注入
    // 可读的 linkIdentity。
    server.configure_s1(
        legacy_limits(),
        conex_proto::LinkIdentity {
            link_id: ULID_NEG.to_owned(),
            peer_id: "hub-a".to_owned(),
            tenant_id: "tenant-a".to_owned(),
        },
    );
    server
}

fn s1_server() -> ServerHandshake {
    let mut server = ServerHandshake::new_with_profiles_and_capabilities(
        &[ProfileId::JsonRpc2Wss],
        conex_proto::Plane::Broker,
        SERVER_PROVIDES_S1
            .iter()
            .copied()
            .map(str::to_owned)
            .collect(),
        ULID_BIND.to_owned(),
    );
    server.configure_s1(
        server_limits_s1(),
        conex_proto::LinkIdentity {
            link_id: ULID_BIND.to_owned(),
            peer_id: "node-a".to_owned(),
            tenant_id: "tenant-a".to_owned(),
        },
    );
    server
}

fn legacy_client() -> ClientHandshake {
    ClientHandshake::new().with_id_source(|| ULID_HELLO.to_owned())
}

fn s1_client() -> ClientHandshake {
    ClientHandshake::new()
        .with_client_limits(client_limits_s1())
        .with_id_source(|| ULID_HELLO.to_owned())
}

fn frame(value: &Value) -> BootstrapFrame {
    BootstrapFrame {
        json: value.to_string(),
    }
}

fn parse(frame: &BootstrapFrame) -> Value {
    serde_json::from_str(&frame.json).expect("frame json")
}

fn error_name(error: &BootstrapError) -> &'static str {
    match error {
        BootstrapError::EarlyBusiness => "early_business",
        BootstrapError::MalformedEnvelope(_) => "malformed_envelope",
        BootstrapError::UnknownMethod(_) => "unknown_method",
        BootstrapError::UnsupportedProfile(_) => "unsupported_profile",
        BootstrapError::UnsupportedCapability(_) => "unsupported_capability",
        BootstrapError::LimitsMismatch => "limits_mismatch",
        BootstrapError::RepeatedReady => "repeated_ready",
        BootstrapError::NegotiationIdMismatch => "negotiation_id_mismatch",
        BootstrapError::HelloResultIdMismatch => "hello_result_id_mismatch",
        BootstrapError::ReadyResultIdMismatch => "ready_result_id_mismatch",
        BootstrapError::Timeout => "timeout",
        BootstrapError::BufferExceeded => "buffer_exceeded",
        BootstrapError::MissingPlane => "missing_plane",
        BootstrapError::PlaneMismatch { .. } => "plane_mismatch",
    }
}

fn error_out(error: &BootstrapError) -> Value {
    json!({"kind": "error", "error": error_name(error), "message": error.to_string()})
}

fn replace_string(value: &mut Value, from: &str, to: &str) {
    match value {
        Value::String(text) if text == from => *text = to.to_owned(),
        Value::Array(items) => items
            .iter_mut()
            .for_each(|item| replace_string(item, from, to)),
        Value::Object(map) => map
            .values_mut()
            .for_each(|item| replace_string(item, from, to)),
        _ => {}
    }
}

/// 把帧里的 hello 请求 id 换成占位符(client 侧用例)。
fn placeholder_hello_id(frame_value: &Value) -> Value {
    let mut copy = frame_value.clone();
    replace_string(&mut copy, ULID_HELLO, HELLO_ID_PLACEHOLDER);
    copy
}

/// 把占位符换回具体 ULID(Rust 消费方)。
fn resolve_hello_id(frame_value: &Value) -> Value {
    let mut copy = frame_value.clone();
    replace_string(&mut copy, HELLO_ID_PLACEHOLDER, ULID_HELLO);
    copy
}

#[test]
#[ignore = "regenerates conformance/vectors/p0/handshake.json from the real state machines"]
fn regenerate_handshake_vectors() {
    // ---- 真实实现跑出四帧 × {legacy, S1} ----
    let build_legacy = || {
        let mut client = legacy_client();
        let hello = client
            .build_hello(
                ProfileId::JsonRpc2Wss,
                conex_proto::Plane::Broker,
                Vec::new(),
                Vec::new(),
            )
            .expect("build hello");
        (client, hello)
    };
    let build_s1 = || {
        let mut client = s1_client();
        let hello = client
            .build_hello(
                ProfileId::JsonRpc2Wss,
                conex_proto::Plane::Broker,
                CLIENT_PROVIDES_S1
                    .iter()
                    .copied()
                    .map(str::to_owned)
                    .collect(),
                vec!["module/invoke".to_owned()],
            )
            .expect("build hello");
        (client, hello)
    };

    let (mut client, hello) = build_legacy();
    let mut server = legacy_server();
    let legacy_hello_req = parse(&hello);
    let legacy_hello_res = parse(&server.ingest(hello).expect("server hello"));
    let ready = client
        .ingest(frame(&legacy_hello_res))
        .expect("client hello result");
    let legacy_ready_req = parse(&client.build_ready_frame(&ready).expect("build ready"));
    let legacy_ready_res = parse(
        &server
            .ingest(frame(&legacy_ready_req))
            .expect("server ready"),
    );
    client
        .ingest(frame(&legacy_ready_res))
        .expect("client ready result");
    assert!(matches!(client.state(), BootstrapState::Ready { .. }));

    let (mut client, hello) = build_s1();
    let mut server = s1_server();
    let s1_hello_req = parse(&hello);
    let s1_hello_res = parse(&server.ingest(hello).expect("server hello"));
    let ready = client
        .ingest(frame(&s1_hello_res))
        .expect("client hello result");
    let s1_ready_req = parse(&client.build_ready_frame(&ready).expect("build ready"));
    let s1_ready_res = parse(&server.ingest(frame(&s1_ready_req)).expect("server ready"));
    client
        .ingest(frame(&s1_ready_res))
        .expect("client ready result");
    assert!(matches!(client.state(), BootstrapState::Ready { .. }));

    // ---- server 侧非法变体:真实帧最小变异 + 真实判定 ----
    let mut hello_missing_id = legacy_hello_req.clone();
    hello_missing_id.as_object_mut().unwrap().remove("id");
    let missing_id_error = legacy_server()
        .ingest(frame(&hello_missing_id))
        .expect_err("missing id must be rejected");

    let mut hello_not_ulid = legacy_hello_req.clone();
    hello_not_ulid["id"] = json!("not-a-ulid");
    let not_ulid_error = legacy_server()
        .ingest(frame(&hello_not_ulid))
        .expect_err("non-ULID id must be rejected");

    let mut ready_neg_mismatch = legacy_ready_req.clone();
    ready_neg_mismatch["params"]["negotiationId"] = json!("spoofed");
    let mut server = legacy_server();
    server
        .ingest(frame(&legacy_hello_req))
        .expect("preamble hello");
    let neg_mismatch_error = server
        .ingest(frame(&ready_neg_mismatch))
        .expect_err("negotiation mismatch must be rejected");

    let mut ready_raised = s1_ready_req.clone();
    ready_raised["params"]["limits"]["maxFrameBytes"] = json!(262_145u64);
    let mut server = s1_server();
    server.ingest(frame(&s1_hello_req)).expect("preamble hello");
    let raised_error = server
        .ingest(frame(&ready_raised))
        .expect_err("raised limits must be rejected");

    // ---- client 侧非法变体:真实帧最小变异 + 真实判定 ----
    let mut hello_wrong_id = legacy_hello_res.clone();
    hello_wrong_id["id"] = json!(ULID_OTHER);
    let hello_wrong_id_error = {
        let (mut client, _) = build_legacy();
        client
            .ingest(frame(&hello_wrong_id))
            .expect_err("hello result id mismatch must be rejected")
    };

    let mut ready_wrong_id = legacy_ready_res.clone();
    ready_wrong_id["id"] = json!(ULID_OTHER);
    let ready_wrong_id_error = {
        let (mut client, _) = build_legacy();
        client
            .ingest(frame(&legacy_hello_res))
            .expect("hello result accepted");
        client
            .ingest(frame(&ready_wrong_id))
            .expect_err("ready result id mismatch must be rejected")
    };

    let mut binding_not_ulid = s1_hello_res.clone();
    binding_not_ulid["result"]["bindingId"] = json!("not-a-ulid");
    let binding_not_ulid_error = {
        let (mut client, _) = build_s1();
        client
            .ingest(frame(&binding_not_ulid))
            .expect_err("non-ULID binding must be rejected")
    };

    let mut ready_result_raised = s1_ready_res.clone();
    ready_result_raised["result"]["limits"]["maxFrameBytes"] = json!(262_145u64);
    let ready_result_raised_error = {
        let (mut client, _) = build_s1();
        client
            .ingest(frame(&s1_hello_res))
            .expect("hello result accepted");
        client
            .ingest(frame(&ready_result_raised))
            .expect_err("raised ready result limits must be rejected")
    };

    // ---- client 侧用例帧:hello 请求 id 换占位符 ----
    let legacy_hello_res_c = placeholder_hello_id(&legacy_hello_res);
    let legacy_ready_req_c = placeholder_hello_id(&legacy_ready_req);
    let legacy_ready_res_c = placeholder_hello_id(&legacy_ready_res);
    let s1_hello_res_c = placeholder_hello_id(&s1_hello_res);
    let s1_ready_req_c = placeholder_hello_id(&s1_ready_req);
    let s1_ready_res_c = placeholder_hello_id(&s1_ready_res);
    let hello_wrong_id_c = placeholder_hello_id(&hello_wrong_id);
    let ready_wrong_id_c = placeholder_hello_id(&ready_wrong_id);
    let binding_not_ulid_c = placeholder_hello_id(&binding_not_ulid);
    let ready_result_raised_c = placeholder_hello_id(&ready_result_raised);

    let server_setup_legacy = json!({
        "profiles": ["conex-jsonrpc2-wss"],
        "plane": "broker",
        "provides": SERVER_PROVIDES_LEGACY,
        "negotiationId": ULID_NEG,
        "limits": null,
        "identity": {"linkId": ULID_NEG, "peerId": "hub-a", "tenantId": "tenant-a"},
    });
    let server_setup_s1 = json!({
        "profiles": ["conex-jsonrpc2-wss"],
        "plane": "broker",
        "provides": SERVER_PROVIDES_S1,
        "negotiationId": ULID_BIND,
        "limits": limits_value(server_limits_s1()),
        "identity": {"linkId": ULID_BIND, "peerId": "node-a", "tenantId": "tenant-a"},
    });
    let client_setup_legacy = json!({
        "helloId": HELLO_ID_PLACEHOLDER,
        "profile": "conex-jsonrpc2-wss",
        "plane": "broker",
        "provides": [],
        "requires": [],
        "clientLimits": null,
    });
    let client_setup_s1 = json!({
        "helloId": HELLO_ID_PLACEHOLDER,
        "profile": "conex-jsonrpc2-wss",
        "plane": "broker",
        "provides": CLIENT_PROVIDES_S1,
        "requires": ["module/invoke"],
        "clientLimits": limits_value(client_limits_s1()),
    });

    let cases = vec![
        json!({
            "name": "legacy_server_handshake_accepts",
            "side": "server",
            "mode": "legacy",
            "summary": "legacy 全握手:hello→结果、ready→结果,帧为真实实现的逐字节输出",
            "setup": server_setup_legacy,
            "preamble": [],
            "steps": [
                {"in": legacy_hello_req.clone(), "out": {"kind": "frame", "frame": legacy_hello_res.clone()}},
                {"in": legacy_ready_req.clone(), "out": {"kind": "frame", "frame": legacy_ready_res.clone()}},
            ],
        }),
        json!({
            "name": "s1_server_handshake_accepts",
            "side": "server",
            "mode": "s1",
            "summary": "S1 全握手:pbjson 投影(bindingId/PLANE_BROKER/linkIdentity),ready 提案为客户端上限下取",
            "setup": server_setup_s1,
            "preamble": [],
            "steps": [
                {"in": s1_hello_req.clone(), "out": {"kind": "frame", "frame": s1_hello_res.clone()}},
                {"in": s1_ready_req.clone(), "out": {"kind": "frame", "frame": s1_ready_res.clone()}},
            ],
        }),
        json!({
            "name": "legacy_server_hello_rejects_missing_id",
            "side": "server",
            "mode": "legacy",
            "summary": "hello 请求缺 id → malformed_envelope(bootstrap 帧必须有非空 id)",
            "setup": server_setup_legacy,
            "preamble": [],
            "steps": [
                {"in": hello_missing_id.clone(), "out": error_out(&missing_id_error)},
            ],
        }),
        json!({
            "name": "legacy_server_hello_rejects_non_ulid_id",
            "side": "server",
            "mode": "legacy",
            "summary": "hello 请求 id 非 ULID → malformed_envelope(p0-wire §1 bootstrap id 条款)",
            "setup": server_setup_legacy,
            "preamble": [],
            "steps": [
                {"in": hello_not_ulid.clone(), "out": error_out(&not_ulid_error)},
            ],
        }),
        json!({
            "name": "legacy_server_ready_rejects_negotiation_id_mismatch",
            "side": "server",
            "mode": "legacy",
            "summary": "ready 的 negotiationId 与服务器一次性 id 不符 → negotiation_id_mismatch",
            "setup": server_setup_legacy,
            "preamble": [{"frame": legacy_hello_req.clone()}],
            "steps": [
                {"in": ready_neg_mismatch.clone(), "out": error_out(&neg_mismatch_error)},
            ],
        }),
        json!({
            "name": "s1_server_ready_rejects_raised_limits",
            "side": "server",
            "mode": "s1",
            "summary": "S1 ready 把 maxFrameBytes 抬到 offer 之上(262145>262144)→ limits_mismatch(「回包不升」)",
            "setup": server_setup_s1,
            "preamble": [{"frame": s1_hello_req.clone()}],
            "steps": [
                {"in": ready_raised.clone(), "out": error_out(&raised_error)},
            ],
        }),
        json!({
            "name": "legacy_client_handshake_accepts",
            "side": "client",
            "mode": "legacy",
            "summary": "legacy 客户端:hello 结果→ready 帧(回显服务器 provides/limits,id 复用)、ready 结果→完成",
            "setup": client_setup_legacy,
            "preamble": [],
            "steps": [
                {"in": legacy_hello_res_c, "out": {"kind": "frame", "frame": legacy_ready_req_c.clone()}},
                {"in": legacy_ready_res_c, "out": {"kind": "complete"}},
            ],
        }),
        json!({
            "name": "s1_client_handshake_lowers_limits_and_reuses_id",
            "side": "client",
            "mode": "s1",
            "summary": "S1 客户端(刀8a 对齐场景):id 复用 + lower_limits(client, offer) + 客户端自身 provides 集合",
            "setup": client_setup_s1,
            "preamble": [],
            "steps": [
                {"in": s1_hello_res_c, "out": {"kind": "frame", "frame": s1_ready_req_c.clone()}},
                {"in": s1_ready_res_c, "out": {"kind": "complete"}},
            ],
        }),
        json!({
            "name": "legacy_client_rejects_hello_result_id_mismatch",
            "side": "client",
            "mode": "legacy",
            "summary": "hello 结果 id 换成另一合法 ULID → hello_result_id_mismatch(TS routeHandshake 同语义)",
            "setup": client_setup_legacy,
            "preamble": [],
            "steps": [
                {"in": hello_wrong_id_c.clone(), "out": error_out(&hello_wrong_id_error)},
            ],
        }),
        json!({
            "name": "legacy_client_rejects_ready_result_id_mismatch",
            "side": "client",
            "mode": "legacy",
            "summary": "ready 结果 id 换成另一合法 ULID → ready_result_id_mismatch(ready 帧 id 复用仍被断言)",
            "setup": client_setup_legacy,
            "preamble": [],
            "steps": [
                {"in": legacy_hello_res_c.clone(), "out": {"kind": "frame", "frame": legacy_ready_req_c}},
                {"in": ready_wrong_id_c.clone(), "out": error_out(&ready_wrong_id_error)},
            ],
        }),
        json!({
            "name": "s1_client_rejects_non_ulid_binding",
            "side": "client",
            "mode": "s1",
            "summary": "S1 hello 结果 bindingId 非 ULID → malformed_envelope(S1 binding 必为 ULID)",
            "setup": client_setup_s1,
            "preamble": [],
            "steps": [
                {"in": binding_not_ulid_c.clone(), "out": error_out(&binding_not_ulid_error)},
            ],
        }),
        json!({
            "name": "s1_client_rejects_raised_ready_result_limits",
            "side": "client",
            "mode": "s1",
            "summary": "ready 结果把 maxFrameBytes 抬到 offer 之上 → limits_mismatch(TS 同语义拒绝)",
            "setup": client_setup_s1,
            "preamble": [],
            "steps": [
                {"in": s1_hello_res_c.clone(), "out": {"kind": "frame", "frame": s1_ready_req_c}},
                {"in": ready_result_raised_c.clone(), "out": error_out(&ready_result_raised_error)},
            ],
        }),
    ];

    let document = json!({
        "title": "WSS bootstrap handshake vectors (刀8b C2)",
        "source": "Generated by the Rust core handshake state machine (crates/conex-core/src/transport_ws). Regenerate: cargo test -p conex-core --test handshake_vectors -- --ignored regenerate_handshake_vectors",
        "conventions": {
            "@helloId": "Placeholder for the client hello request id (a Crockford ULID). The Rust consumer pins it via ClientHandshake::with_id_source and substitutes it; the TS consumer substitutes the id the SDK actually minted. Server-generated negotiation/binding ids are concrete literals and are never substituted.",
            "errors": "out.error names map BootstrapError variants; out.message is the Display text the Rust core produces. TS consumers assert rejection (ConexError code -32600) instead of the Rust variant name.",
        },
        "cases": cases,
    });
    std::fs::write(
        VECTOR_PATH,
        format!("{}\n", serde_json::to_string_pretty(&document).unwrap()),
    )
    .expect("write handshake vectors");
    println!("wrote {VECTOR_PATH} with {} cases", cases.len());
}

// ---- Rust 消费方:逐条驱动两侧真实状态机 --------------------------------

fn step_msg(kind: &str, name: &str, index: usize) -> String {
    format!("{name}: step {index} {kind}")
}

fn build_hello_msg(name: &str) -> String {
    format!("{name}: build hello")
}

fn build_ready_msg(name: &str) -> String {
    format!("{name}: build ready")
}

fn limits_from_setup(value: &Value) -> conex_proto::Limits {
    let number = |field: &str| {
        value
            .get(field)
            .and_then(Value::as_u64)
            .and_then(|v| u32::try_from(v).ok().filter(|v| *v > 0))
            .unwrap_or_else(|| panic!("invalid limits.{field}"))
    };
    conex_proto::Limits {
        max_frame_bytes: number("maxFrameBytes"),
        max_inflight: number("maxInflight"),
        max_queued_bytes: number("maxQueuedBytes"),
        timeout_ms: number("timeoutMs"),
        max_subscriptions: value
            .get("maxSubscriptions")
            .map(|_| number("maxSubscriptions"))
            .unwrap_or(0),
        max_modules: value
            .get("maxModules")
            .map(|_| number("maxModules"))
            .unwrap_or(0),
    }
}

fn server_from_setup(setup: &Value) -> ServerHandshake {
    let profiles: Vec<ProfileId> = setup["profiles"]
        .as_array()
        .expect("profiles")
        .iter()
        .map(|profile| match profile.as_str().expect("profile strings") {
            "conex-jsonrpc2-wss" => ProfileId::JsonRpc2Wss,
            "conex-protobuf-wss" => ProfileId::ProtobufWss,
            other => panic!("unknown profile {other}"),
        })
        .collect();
    let plane = match setup["plane"].as_str().expect("plane") {
        "broker" => conex_proto::Plane::Broker,
        "relay" => conex_proto::Plane::Relay,
        other => panic!("unknown plane {other}"),
    };
    let provides: Vec<String> = setup["provides"]
        .as_array()
        .expect("provides")
        .iter()
        .map(|value| value.as_str().expect("provides strings").to_owned())
        .collect();
    let negotiation_id = setup["negotiationId"]
        .as_str()
        .expect("negotiationId")
        .to_owned();
    let mut server = ServerHandshake::new_with_profiles_and_capabilities(
        &profiles,
        plane,
        provides,
        negotiation_id,
    );
    let limits = &setup["limits"];
    let identity = &setup["identity"];
    if !limits.is_null() || !identity.is_null() {
        let limits = if limits.is_null() {
            legacy_limits()
        } else {
            limits_from_setup(limits)
        };
        let identity = if identity.is_null() {
            conex_proto::LinkIdentity::default()
        } else {
            conex_proto::LinkIdentity {
                link_id: identity["linkId"].as_str().unwrap_or_default().to_owned(),
                peer_id: identity["peerId"].as_str().unwrap_or_default().to_owned(),
                tenant_id: identity["tenantId"].as_str().unwrap_or_default().to_owned(),
            }
        };
        server.configure_s1(limits, identity);
    }
    server
}

fn assert_error(actual: BootstrapError, expect: &Value, case: &str) {
    assert_eq!(
        error_name(&actual),
        expect["error"].as_str().unwrap_or_default(),
        "{case}: error variant"
    );
    assert_eq!(
        actual.to_string(),
        expect["message"].as_str().unwrap_or_default(),
        "{case}: error message"
    );
}

#[test]
fn handshake_vectors_drive_both_sides() {
    let text = std::fs::read_to_string(VECTOR_PATH)
        .expect("read conformance/vectors/p0/handshake.json (run the ignored regenerate test after handshake changes)");
    let document: Value = serde_json::from_str(&text).expect("parse handshake vectors");
    let cases = document["cases"].as_array().expect("cases");
    assert!(!cases.is_empty(), "vector file has cases");

    for case in cases {
        let name = case["name"].as_str().expect("case name").to_owned();
        let side = case["side"].as_str().expect("side");
        let preamble = case["preamble"].as_array().expect("preamble");
        let steps = case["steps"].as_array().expect("steps");
        match side {
            "server" => {
                let mut server = server_from_setup(&case["setup"]);
                let preamble_msg = format!("{name}: preamble accepted");
                for entry in preamble {
                    server
                        .ingest(frame(&entry["frame"]))
                        .expect(preamble_msg.as_str());
                }
                for (index, step) in steps.iter().enumerate() {
                    let outcome = server.ingest(frame(&step["in"]));
                    match &step["out"] {
                        out if out["kind"] == "frame" => {
                            let accept_msg = step_msg("accept", &name, index);
                            let frame_value =
                                outcome.unwrap_or_else(|error| panic!("{accept_msg}: {error:?}"));
                            assert_eq!(
                                parse(&frame_value),
                                out["frame"],
                                "{name}: step {index} response frame"
                            );
                        }
                        out if out["kind"] == "error" => {
                            let reject_msg = step_msg("reject", &name, index);
                            let error = outcome.expect_err(reject_msg.as_str());
                            assert_error(error, out, &name);
                        }
                        other => panic!("{name}: unknown out kind {other}"),
                    }
                }
            }
            "client" => {
                let setup = &case["setup"];
                let profile = match setup["profile"].as_str().expect("profile") {
                    "conex-jsonrpc2-wss" => ProfileId::JsonRpc2Wss,
                    "conex-protobuf-wss" => ProfileId::ProtobufWss,
                    other => panic!("unknown profile {other}"),
                };
                let plane = match setup["plane"].as_str().expect("plane") {
                    "broker" => conex_proto::Plane::Broker,
                    "relay" => conex_proto::Plane::Relay,
                    other => panic!("unknown plane {other}"),
                };
                let provides: Vec<String> = setup["provides"]
                    .as_array()
                    .expect("provides")
                    .iter()
                    .map(|value| value.as_str().expect("provides strings").to_owned())
                    .collect();
                let requires: Vec<String> = setup["requires"]
                    .as_array()
                    .expect("requires")
                    .iter()
                    .map(|value| value.as_str().expect("requires strings").to_owned())
                    .collect();
                let mut client = ClientHandshake::new().with_id_source(|| ULID_HELLO.to_owned());
                if !setup["clientLimits"].is_null() {
                    client = client.with_client_limits(limits_from_setup(&setup["clientLimits"]));
                }
                let hello_msg = build_hello_msg(&name);
                client
                    .build_hello(profile, plane, provides, requires)
                    .expect(hello_msg.as_str());
                for (index, step) in steps.iter().enumerate() {
                    // 占位符替换为注入的 ULID(与 with_id_source 一致)。
                    let input = resolve_hello_id(&step["in"]);
                    let outcome = client.ingest(frame(&input));
                    match &step["out"] {
                        out if out["kind"] == "frame" => {
                            let accept_msg = step_msg("accept", &name, index);
                            let ready = outcome.expect(accept_msg.as_str());
                            let ready_msg = build_ready_msg(&name);
                            let sent = client.build_ready_frame(&ready).expect(ready_msg.as_str());
                            assert_eq!(
                                parse(&sent),
                                resolve_hello_id(&out["frame"]),
                                "{name}: step {index} ready frame"
                            );
                        }
                        out if out["kind"] == "complete" => {
                            let accept_msg = step_msg("accept", &name, index);
                            outcome.unwrap_or_else(|error| panic!("{accept_msg}: {error:?}"));
                            assert!(
                                matches!(client.state(), BootstrapState::Ready { .. }),
                                "{name}: final state ready"
                            );
                        }
                        out if out["kind"] == "error" => {
                            let reject_msg = step_msg("reject", &name, index);
                            let error = outcome.expect_err(reject_msg.as_str());
                            assert_error(error, out, &name);
                        }
                        other => panic!("{name}: unknown out kind {other}"),
                    }
                }
            }
            other => panic!("unknown side {other}"),
        }
    }
}
