//! Telemetry nobody asked for.

#![forbid(unsafe_code)]

pub mod http;
pub mod stats;

pub use stats::{SharedStats, Stats, StatsSnapshot};
