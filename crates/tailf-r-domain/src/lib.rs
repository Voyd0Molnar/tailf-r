//! Strongly-typed domain primitives. Every `String` deserves a newtype.

#![forbid(unsafe_code)]

pub mod spec;
pub use spec::{Backend, LinesSpec};

use std::{sync::Arc, time::Duration};

use chrono::{DateTime, Local};
use strum::{Display, IntoStaticStr};
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct FileId(pub usize);

/// One line as it came off the disk (raw bytes, printed untouched) plus a
/// lossy UTF-8 view for the models.
#[derive(Debug, Clone)]
pub struct LogLine {
    raw: Arc<[u8]>,
    text: Arc<str>,
    terminated: bool,
}

impl LogLine {
    pub fn from_bytes(bytes: Vec<u8>) -> Self {
        let text: Arc<str> = String::from_utf8_lossy(&bytes)
            .trim_end_matches('\r')
            .to_owned()
            .into();
        Self { raw: bytes.into(), text, terminated: true }
    }

    /// The last line of a file that does not end in a newline.
    pub fn unterminated(bytes: Vec<u8>) -> Self {
        Self { terminated: false, ..Self::from_bytes(bytes) }
    }

    pub fn terminated(&self) -> bool {
        self.terminated
    }

    /// A line produced by the predictive pipeline rather than the upstream writer.
    pub fn materialized(text: &str) -> Self {
        Self::from_bytes(text.as_bytes().to_vec())
    }

    pub fn raw(&self) -> &[u8] {
        &self.raw
    }

    pub fn text(&self) -> &str {
        &self.text
    }
}

#[derive(Debug, Clone, Copy, PartialEq, PartialOrd)]
pub struct Confidence(f32);

impl Confidence {
    pub fn new(v: f32) -> Self {
        Self(if v.is_finite() { v.clamp(0.0, 1.0) } else { 0.0 })
    }

    pub fn get(self) -> f32 {
        self.0
    }

    pub fn percent(self) -> u8 {
        (self.0 * 100.0).round() as u8
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Display, IntoStaticStr)]
pub enum PredictorKind {
    #[strum(serialize = "markov")]
    Template,
    #[strum(serialize = "llm")]
    Llm,
}

impl PredictorKind {
    /// Higher priority predictions replace lower ones for the same line.
    pub fn priority(self) -> u8 {
        match self {
            PredictorKind::Template => 1,
            PredictorKind::Llm => 2,
        }
    }
}

/// Where a printed line came from. Internal only.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Provenance {
    Upstream,
    Pipeline,
}

#[derive(Debug, Clone)]
pub struct Prediction {
    pub id: Uuid,
    pub file: FileId,
    pub seq: u64,
    pub text: String,
    pub confidence: Confidence,
    pub source: PredictorKind,
    pub label: Arc<str>,
    pub latency: Duration,
    pub created_at: DateTime<Local>,
}

/// Three string metrics, computed in parallel because we can.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Similarity {
    pub levenshtein: f64,
    pub jaro_winkler: f64,
    pub sorensen_dice: f64,
}

impl std::fmt::Display for FileId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "file#{}", self.0)
    }
}
