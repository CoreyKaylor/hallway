//! Lock-free atomic metrics rendered in Prometheus text exposition format (`0.0.4`).

use std::fmt::Write as _;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};

#[derive(Default, Debug)]
pub struct Metrics {
    pub active_channels: AtomicI64,
    pub active_streams: AtomicI64,
    pub channels_created: AtomicU64,
    pub channels_evicted: AtomicU64,
    pub validations_ok: AtomicU64,
    pub validations_rejected: AtomicU64,
    pub webhooks_accepted: AtomicU64,
    pub webhooks_rejected: AtomicU64,
    pub webhooks_rate_limited: AtomicU64,
    pub tenant_webhooks_accepted: AtomicU64,
    pub tenant_webhooks_rejected: AtomicU64,
    pub pokes_sent: AtomicU64,
    pub resyncs_sent: AtomicU64,
}

impl Metrics {
    pub fn render_prometheus(&self) -> String {
        let mut out = String::with_capacity(1024);
        let _ = writeln!(out, "# HELP hallway_relay_active_channels Currently registered channels.");
        let _ = writeln!(out, "# TYPE hallway_relay_active_channels gauge");
        let _ = writeln!(out, "hallway_relay_active_channels {}", self.active_channels.load(Ordering::Relaxed));

        let _ = writeln!(out, "# HELP hallway_relay_active_streams Currently connected SSE client streams.");
        let _ = writeln!(out, "# TYPE hallway_relay_active_streams gauge");
        let _ = writeln!(out, "hallway_relay_active_streams {}", self.active_streams.load(Ordering::Relaxed));

        let _ = writeln!(out, "# HELP hallway_relay_channels_created_total Total channels registered.");
        let _ = writeln!(out, "# TYPE hallway_relay_channels_created_total counter");
        let _ = writeln!(out, "hallway_relay_channels_created_total {}", self.channels_created.load(Ordering::Relaxed));

        let _ = writeln!(out, "# HELP hallway_relay_channels_evicted_total Total idle or expired channels evicted.");
        let _ = writeln!(out, "# TYPE hallway_relay_channels_evicted_total counter");
        let _ = writeln!(out, "hallway_relay_channels_evicted_total {}", self.channels_evicted.load(Ordering::Relaxed));

        let _ = writeln!(out, "# HELP hallway_relay_validations_total Microsoft Graph validationToken handshakes.");
        let _ = writeln!(out, "# TYPE hallway_relay_validations_total counter");
        let _ = writeln!(out, "hallway_relay_validations_total{{result=\"ok\"}} {}", self.validations_ok.load(Ordering::Relaxed));
        let _ = writeln!(out, "hallway_relay_validations_total{{result=\"rejected\"}} {}", self.validations_rejected.load(Ordering::Relaxed));

        let _ = writeln!(out, "# HELP hallway_relay_webhooks_total Microsoft Graph webhook deliveries.");
        let _ = writeln!(out, "# TYPE hallway_relay_webhooks_total counter");
        let _ = writeln!(out, "hallway_relay_webhooks_total{{result=\"accepted\"}} {}", self.webhooks_accepted.load(Ordering::Relaxed));
        let _ = writeln!(out, "hallway_relay_webhooks_total{{result=\"rejected\"}} {}", self.webhooks_rejected.load(Ordering::Relaxed));
        let _ = writeln!(out, "hallway_relay_webhooks_total{{result=\"rate_limited\"}} {}", self.webhooks_rate_limited.load(Ordering::Relaxed));

        let _ = writeln!(out, "# HELP hallway_relay_resyncs_sent_total SSE resync frames emitted due to lag or replay gaps.");
        let _ = writeln!(out, "# TYPE hallway_relay_resyncs_sent_total counter");
        let _ = writeln!(out, "hallway_relay_resyncs_sent_total {}", self.resyncs_sent.load(Ordering::Relaxed));

        let _ = writeln!(out, "# HELP hallway_relay_tenant_webhooks_total Org fan-out Graph webhook deliveries.");
        let _ = writeln!(out, "# TYPE hallway_relay_tenant_webhooks_total counter");
        let _ = writeln!(out, "hallway_relay_tenant_webhooks_total{{result=\"accepted\"}} {}", self.tenant_webhooks_accepted.load(Ordering::Relaxed));
        let _ = writeln!(out, "hallway_relay_tenant_webhooks_total{{result=\"rejected\"}} {}", self.tenant_webhooks_rejected.load(Ordering::Relaxed));

        let _ = writeln!(out, "# HELP hallway_relay_pokes_sent_total Lightweight conversation pokes fanned out to watching channels.");
        let _ = writeln!(out, "# TYPE hallway_relay_pokes_sent_total counter");
        let _ = writeln!(out, "hallway_relay_pokes_sent_total {}", self.pokes_sent.load(Ordering::Relaxed));

        out
    }
}
