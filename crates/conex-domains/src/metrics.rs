use std::time::{SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use conex_proto::domains::metrics::SystemMetrics;
use conex_proto::{ConexError, ExportPolicy};
use conex_runtime::{CapabilityRegistry, Module, call_fn};

/// Collects real host metrics on Linux (`/proc/meminfo`, `/proc/loadavg`, `/proc/uptime`).
pub struct MetricsModule {
    export: ExportPolicy,
}

impl MetricsModule {
    pub fn new(export: ExportPolicy) -> Self {
        Self { export }
    }
}

#[async_trait]
impl Module for MetricsModule {
    fn name(&self) -> &str {
        "metrics"
    }

    fn register(&self, registry: &mut CapabilityRegistry) -> Result<(), ConexError> {
        registry.register(call_fn(
            "metrics/snapshot",
            self.export,
            "Return current host CPU, memory, uptime, and load average snapshot",
            false,
            |_ctx, _input: serde_json::Value| async move { Ok(collect_linux_metrics()) },
        ))
    }
}

pub fn collect_linux_metrics() -> SystemMetrics {
    let sampled_at_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);

    let hostname = std::fs::read_to_string("/etc/hostname")
        .map(|s| s.trim().to_string())
        .unwrap_or_else(|_| "unknown-host".to_string());

    let uptime_secs = std::fs::read_to_string("/proc/uptime")
        .ok()
        .and_then(|s| s.split_whitespace().next()?.parse::<f64>().ok())
        .map(|v| v as u64)
        .unwrap_or(0);

    let load_avg_1m = std::fs::read_to_string("/proc/loadavg")
        .ok()
        .and_then(|s| s.split_whitespace().next()?.parse::<f64>().ok())
        .unwrap_or(0.0);

    let (mem_total_bytes, mem_available_bytes) = parse_meminfo();
    let cpu_cores = std::thread::available_parallelism()
        .map(|n| n.get() as u32)
        .unwrap_or(1);

    SystemMetrics {
        hostname,
        sampled_at_ms,
        uptime_secs,
        load_avg_1m,
        mem_total_bytes,
        mem_available_bytes,
        cpu_cores,
    }
}

fn parse_meminfo() -> (u64, u64) {
    let Ok(content) = std::fs::read_to_string("/proc/meminfo") else {
        return (0, 0);
    };
    let mut total = 0u64;
    let mut avail = 0u64;
    for line in content.lines() {
        if let Some(rest) = line.strip_prefix("MemTotal:") {
            total = parse_kb(rest) * 1024;
        } else if let Some(rest) = line.strip_prefix("MemAvailable:") {
            avail = parse_kb(rest) * 1024;
        }
    }
    (total, avail)
}

fn parse_kb(s: &str) -> u64 {
    s.split_whitespace()
        .next()
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(0)
}
