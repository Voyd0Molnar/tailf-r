//! Telemetry nobody asked for.

pub mod http;
pub mod stats;

pub use stats::{SharedStats, Stats, StatsSnapshot};
