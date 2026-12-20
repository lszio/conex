use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use ts_rs::TS;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema, TS)]
pub struct SystemMetrics {
    pub hostname: String,
    pub sampled_at_ms: u64,
    pub uptime_secs: u64,
    pub load_avg_1m: f64,
    pub mem_total_bytes: u64,
    pub mem_available_bytes: u64,
    pub cpu_cores: u32,
}
