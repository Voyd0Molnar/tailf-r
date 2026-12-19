//! Telemetry nobody asked for.

use std::{collections::HashMap, sync::Arc, time::{Duration, Instant}};

use itertools::Itertools;
use parking_lot::RwLock;
use serde::Serialize;

use comfy_table::{presets::UTF8_FULL_CONDENSED, Cell, ContentArrangement, Table};

use tailf_r_domain::{Prediction, PredictorKind};

pub struct Stats {
    started: Instant,
    pub predictions: u64,
    pub stale: u64,
    scored: u64,
    score_sum: f64,
    exact: u64,
    best: Option<(f64, String)>,
    worst: Option<(f64, String, String)>,
    by_source: HashMap<PredictorKind, (u64, f64)>,
    pub pipeline_frames: u64,
    pub oracle_calls: u64,
    pub oracle_errors: u64,
    oracle_latency: Duration,
    oracle_chars: u64,
}

impl Default for Stats {
    fn default() -> Self {
        Self {
            started: Instant::now(),
            predictions: 0,
            stale: 0,
            scored: 0,
            score_sum: 0.0,
            exact: 0,
            best: None,
            worst: None,
            by_source: HashMap::new(),
            pipeline_frames: 0,
            oracle_calls: 0,
            oracle_errors: 0,
            oracle_latency: Duration::ZERO,
            oracle_chars: 0,
        }
    }
}

impl Stats {
    pub fn record_score(&mut self, score: f64, guess: &Prediction, actual: &str) {
        self.scored += 1;
        self.score_sum += score;
        if score >= 0.999 {
            self.exact += 1;
        }
        let e = self.by_source.entry(guess.source).or_default();
        e.0 += 1;
        e.1 += score;
        if self.best.as_ref().is_none_or(|(s, _)| score > *s) {
            self.best = Some((score, actual.to_owned()));
        }
        if self.worst.as_ref().is_none_or(|(s, _, _)| score < *s) {
            self.worst = Some((score, guess.text.clone(), actual.to_owned()));
        }
    }

    pub fn record_oracle(&mut self, p: Option<&Prediction>, failed: bool) {
        self.oracle_calls += 1;
        if failed {
            self.oracle_errors += 1;
        }
        if let Some(p) = p {
            self.oracle_latency += p.latency;
            self.oracle_chars += p.text.len() as u64;
        }
    }

    pub fn print(&self) {
        let mut t = Table::new();
        t.load_style(UTF8_FULL_CONDENSED)
            .set_content_arrangement(ContentArrangement::Dynamic)
            .set_width(tailf_r_render::term_width() as u16)
            .set_header(vec![Cell::new("tailf-r report"), Cell::new("")]);
        let pct = |x: f64| format!("{:.1}%", x * 100.0);
        let avg = if self.scored > 0 { self.score_sum / self.scored as f64 } else { 0.0 };
        t.add_row(vec!["session".into(), humantime::format_duration(Duration::from_secs(self.started.elapsed().as_secs())).to_string()]);
        t.add_row(vec!["predictions shown".into(), self.predictions.to_string()]);
        t.add_row(vec!["predictions outrun by reality".into(), self.stale.to_string()]);
        t.add_row(vec!["lines scored".into(), self.scored.to_string()]);
        t.add_row(vec!["mean similarity".into(), pct(avg)]);
        t.add_row(vec!["exact hits".into(), self.exact.to_string()]);
        for (k, (n, sum)) in self.by_source.iter().sorted_by_key(|(k, _)| k.priority()) {
            t.add_row(vec![format!("  via {k}"), format!("{} over {n}", pct(sum / *n as f64))]);
        }
        if self.oracle_calls > 0 {
            let mean = self.oracle_latency / (self.oracle_calls - self.oracle_errors).max(1) as u32;
            t.add_row(vec!["oracle calls (errors)".into(), format!("{} ({})", self.oracle_calls, self.oracle_errors)]);
            t.add_row(vec!["oracle mean latency".into(), format!("{} ms", mean.as_millis())]);
            t.add_row(vec!["tokens burned (est.)".into(), (self.oracle_chars / 4 + self.oracle_calls * 400).to_string()]);
        }
        t.add_row(vec!["predictive frames delivered".into(), self.pipeline_frames.to_string()]);
        if let Some((s, line)) = &self.best {
            t.add_row(vec![format!("best guess ({})", pct(*s)), line.clone()]);
        }
        if let Some((s, guess, actual)) = &self.worst {
            t.add_row(vec![format!("worst guess ({})", pct(*s)), format!("{guess}\n→ {actual}")]);
        }
        eprintln!("{t}");
    }
}

pub type SharedStats = Arc<RwLock<Stats>>;

#[derive(Debug, Clone, Serialize)]
pub struct StatsSnapshot {
    pub uptime_seconds: u64,
    pub predictions_shown: u64,
    pub predictions_stale: u64,
    pub lines_scored: u64,
    pub mean_similarity: f64,
    pub exact_hits: u64,
    pub predictive_frames: u64,
    pub oracle_calls: u64,
    pub oracle_errors: u64,
    pub oracle_mean_latency_ms: u64,
    pub accuracy_by_source: HashMap<String, f64>,
}

impl Stats {
    pub fn shared() -> SharedStats {
        Arc::new(RwLock::new(Stats::default()))
    }

    pub fn snapshot(&self) -> StatsSnapshot {
        let ok_calls = (self.oracle_calls - self.oracle_errors).max(1) as u32;
        StatsSnapshot {
            uptime_seconds: self.started.elapsed().as_secs(),
            predictions_shown: self.predictions,
            predictions_stale: self.stale,
            lines_scored: self.scored,
            mean_similarity: if self.scored > 0 { self.score_sum / self.scored as f64 } else { 0.0 },
            exact_hits: self.exact,
            predictive_frames: self.pipeline_frames,
            oracle_calls: self.oracle_calls,
            oracle_errors: self.oracle_errors,
            oracle_mean_latency_ms: (self.oracle_latency / ok_calls).as_millis() as u64,
            accuracy_by_source: self
                .by_source
                .iter()
                .map(|(k, (n, sum))| (k.to_string(), sum / (*n).max(1) as f64))
                .collect(),
        }
    }

    /// Prometheus text exposition format 0.0.4.
    pub fn prometheus(&self) -> String {
        let s = self.snapshot();
        let mut out = String::new();
        let mut metric = |name: &str, kind: &str, help: &str, value: String| {
            out.push_str(&format!("# HELP tailf_r_{name} {help}\n# TYPE tailf_r_{name} {kind}\n tailf_r_{name} {value}\n").replace("\n tailf", "\ntailf"));
        };
        metric("uptime_seconds", "gauge", "Seconds since the oracle was consulted first.", s.uptime_seconds.to_string());
        metric("predictions_shown_total", "counter", "Predictions rendered as ghost lines.", s.predictions_shown.to_string());
        metric("predictions_stale_total", "counter", "Predictions outrun by reality.", s.predictions_stale.to_string());
        metric("lines_scored_total", "counter", "Real lines compared against a prediction.", s.lines_scored.to_string());
        metric("mean_similarity_ratio", "gauge", "Mean normalized Levenshtein similarity.", format!("{:.6}", s.mean_similarity));
        metric("exact_hits_total", "counter", "Predictions that were exactly right.", s.exact_hits.to_string());
        metric("predictive_frames_total", "counter", "Lines delivered by Predictive Log Streaming.", s.predictive_frames.to_string());
        metric("oracle_calls_total", "counter", "Requests made to the LLM oracle.", s.oracle_calls.to_string());
        metric("oracle_errors_total", "counter", "Failed LLM oracle requests.", s.oracle_errors.to_string());
        metric("oracle_latency_ms", "gauge", "Mean LLM oracle latency.", s.oracle_mean_latency_ms.to_string());
        for (source, acc) in s.accuracy_by_source.iter().sorted_by(|a, b| a.0.cmp(b.0)) {
            out.push_str(&format!("tailf_r_accuracy_ratio{{source=\"{source}\"}} {acc:.6}\n"));
        }
        out
    }
}
