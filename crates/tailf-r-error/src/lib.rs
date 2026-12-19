//! Error types for the tailf-r platform.

#![forbid(unsafe_code)]

use miette::Diagnostic;
use thiserror::Error;

#[derive(Debug, Error, Diagnostic)]
pub enum TailError {
    #[error("cannot open '{path}' for reading: {reason}")]
    #[diagnostic(code(tailf_r::io::open), help("check the path, or use -F to wait for it"))]
    Open { path: String, reason: String },

    #[error("invalid number of lines: '{0}'")]
    #[diagnostic(code(tailf_r::cli::lines), help("use N, -N or +N"))]
    InvalidLines(String),

    #[error("the oracle at {endpoint} did not answer: {reason}")]
    #[diagnostic(
        code(tailf_r::oracle::unreachable),
        help("start it with `ollama serve`, or pass --backend markov")
    )]
    OracleUnreachable { endpoint: String, reason: String },

    #[error("the oracle has no models installed")]
    #[diagnostic(code(tailf_r::oracle::no_models), help("`ollama pull qwen2.5:3b`, or pass --model"))]
    NoModels,

    #[error(transparent)]
    #[diagnostic(code(tailf_r::io))]
    Io(#[from] std::io::Error),

    #[error("prediction ledger: {0}")]
    #[diagnostic(code(tailf_r::ledger), help("check --ledger-path, or run without --ledger"))]
    Ledger(#[from] rusqlite::Error),

    #[error(transparent)]
    #[diagnostic(code(tailf_r::http))]
    Http(#[from] reqwest::Error),
}

pub type Result<T, E = TailError> = std::result::Result<T, E>;

/// `io::Error` as strerror(3) would say it, without Rust's "(os error N)".
pub fn strerror(e: &std::io::Error) -> String {
    let s = e.to_string();
    match s.rfind(" (os error ") {
        Some(i) => s[..i].to_owned(),
        None => s,
    }
}
