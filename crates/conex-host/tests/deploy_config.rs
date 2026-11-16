//! 部署配置防漂移:Dokploy 构建的 hub 用的是 docker/host.toml（Dockerfile
//! 直接 COPY 到 /etc/conex/host.toml）。P10 网关段先合入代码、后补配置文件
//! 之间只靠线上 404 才暴露。本测试把这份确切文件钉在当前 schema 上——配置
//! 结构漂移（新增必填键、字段改名、校验收紧）在 CI 失败，而不是上线后。
//!
//! 只做 load 期校验（来源格式、键、取值范围、publish/consume/契约交叉验
//! 证）；签名钥是 `env64:` 来源，值在运行期才解析，load 不需要环境变量。

#[test]
fn docker_host_toml_loads_and_validates() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docker/host.toml");
    let outcome = conex_host::config::HostConfig::load(&path);
    if let Err(error) = outcome {
        panic!("docker/host.toml must load against the current schema: {error:?}");
    }
}
