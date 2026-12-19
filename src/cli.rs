//! Command-line surface. Mirrors the parts of GNU tail(1) people actually type,
//! plus the enterprise-grade Oracle™ layer on top.

use std::{path::PathBuf, time::Duration};

use clap::{Parser, ValueEnum};

pub use tailf_r_domain::{Backend, LinesSpec};

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ColorWhen {
    Auto,
    Always,
    Never,
}

#[derive(Debug, Parser)]
#[command(
    name = "tailf-r",
    version,
    long_version = crate::build_info::LONG_VERSION.as_str(),
    about = "Print the last lines of files — and the next one, before it is written.",
    long_about = "tailf-r behaves like tail(1). On a terminal, a language model also shows a \
                  dimmed guess of the next line each file will receive, and replaces it with \
                  the real line when the real line arrives.",
    after_help = "Standard input is read when FILE is '-' or omitted. With -f, standard input is \
                  streamed live.\n\nEnvironment: OLLAMA_HOST, TAILF_R_MODEL, TAILF_R_BACKEND, \
                  TAILF_R_LOG (tracing filter, e.g. debug)."
)]
pub struct Cli {
    /// Files to read
    #[arg(value_name = "FILE")]
    pub files: Vec<PathBuf>,

    /// Output the last NUM lines; use +NUM to output starting with line NUM
    #[arg(short = 'n', long = "lines", value_name = "NUM", default_value = "10", allow_hyphen_values = true)]
    pub lines: LinesSpec,

    /// Output appended data as the file grows
    #[arg(short = 'f', long)]
    pub follow: bool,

    /// Follow by name and retry: survives log rotation (like tail -F)
    #[arg(short = 'F')]
    pub follow_name: bool,

    /// Keep trying to open a file if it is inaccessible
    #[arg(long)]
    pub retry: bool,

    /// With -f, check the file at least every N seconds (inotify wakes sooner)
    #[arg(short = 's', long = "sleep-interval", value_name = "N", default_value_t = 1.0)]
    pub sleep_interval: f64,

    /// Never output headers giving file names
    #[arg(short = 'q', long, visible_alias = "silent")]
    pub quiet: bool,

    /// Always output headers giving file names
    #[arg(short = 'v', long)]
    pub verbose: bool,

    /// Prediction backend
    #[arg(long, value_enum, default_value_t = Backend::Auto, env = "TAILF_R_BACKEND", help_heading = "Oracle")]
    pub backend: Backend,

    /// Ollama model (default: the first one installed)
    #[arg(long, env = "TAILF_R_MODEL", help_heading = "Oracle")]
    pub model: Option<String>,

    /// Ollama endpoint
    #[arg(long, env = "OLLAMA_HOST", default_value = "http://127.0.0.1:11434", help_heading = "Oracle")]
    pub endpoint: String,

    /// Lines of history shown to the LLM
    #[arg(long, value_name = "LINES", default_value_t = 12, help_heading = "Oracle")]
    pub context: usize,

    /// Lines read back from the file to train the on-device model
    #[arg(long, value_name = "LINES", default_value_t = 5000, help_heading = "Oracle")]
    pub train_lines: usize,

    /// Sampling temperature
    #[arg(long, default_value_t = 0.2, help_heading = "Oracle")]
    pub temperature: f32,

    /// How long to wait for the LLM before trusting the on-device guess
    #[arg(long, value_name = "DURATION", value_parser = humantime::parse_duration, default_value = "8s", help_heading = "Oracle")]
    pub oracle_timeout: Duration,

    /// Enable Predictive Log Streaming: removes perceived latency between log writes by
    /// delivering high-confidence lines through the predictive pipeline once the upstream
    /// writer exceeds the latency budget (seconds)
    #[arg(
        long = "predictive-streaming",
        visible_alias = "pls",
        value_name = "LATENCY_BUDGET",
        num_args = 0..=1,
        require_equals = true,
        default_missing_value = "2.5",
        help_heading = "Predictive Log Streaming (beta)"
    )]
    pub predictive_streaming: Option<f64>,

    /// Without -f: number of predictive frames appended after the historical window
    #[arg(long, value_name = "N", default_value_t = 3, help_heading = "Predictive Log Streaming (beta)")]
    pub prefetch_depth: usize,

    /// Annotate predictively delivered lines with provenance metadata
    #[arg(long, help_heading = "Predictive Log Streaming (beta)")]
    pub provenance_markers: bool,

    /// Serve Prometheus metrics, a health probe and a JSON API on this address
    #[arg(long, value_name = "ADDR", help_heading = "Observability")]
    pub metrics_addr: Option<std::net::SocketAddr>,

    /// Record every prediction and outcome in the SQLite prediction ledger
    #[arg(long, help_heading = "Compliance")]
    pub ledger: bool,

    /// Ledger location (default: $XDG_DATA_HOME/tailf-r/ledger.sqlite3)
    #[arg(long, value_name = "PATH", help_heading = "Compliance")]
    pub ledger_path: Option<PathBuf>,

    /// Show how close each guess was to the real line
    #[arg(long, help_heading = "Display")]
    pub score: bool,

    /// Print an accuracy report on exit (to stderr)
    #[arg(long, help_heading = "Display")]
    pub stats: bool,

    /// Don't draw the dimmed guess line
    #[arg(long, help_heading = "Display")]
    pub no_ghost: bool,

    /// When to use colors
    #[arg(long, value_enum, default_value_t = ColorWhen::Auto, help_heading = "Display")]
    pub color: ColorWhen,
}

impl Cli {
    pub fn normalized_endpoint(&self) -> String {
        let mut e = self.endpoint.trim().trim_end_matches('/').to_owned();
        if !e.contains("://") {
            e = format!("http://{e}");
        }
        e.replace("://0.0.0.0", "://127.0.0.1")
    }
}

