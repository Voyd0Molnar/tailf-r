//! Content-addressed prediction ledger. Every guess, every outcome, forever,
//! in SQLite, with SHA-256 attestations. For compliance.

#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};

use parking_lot::Mutex;
use rusqlite::{params, Connection};
use sha2::{Digest, Sha256};
use tailf_r_domain::{Prediction, Provenance, Similarity};
use tailf_r_error::Result;
use tracing::warn;

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS predictions (
    id              TEXT PRIMARY KEY,
    created_at      TEXT NOT NULL,
    source_file     TEXT NOT NULL,
    seq             INTEGER NOT NULL,
    predictor       TEXT NOT NULL,
    label           TEXT NOT NULL,
    confidence      REAL NOT NULL,
    latency_ms      INTEGER NOT NULL,
    guess           TEXT NOT NULL,
    guess_sha256    TEXT NOT NULL,
    actual          TEXT,
    actual_sha256   TEXT,
    levenshtein     REAL,
    jaro_winkler    REAL,
    sorensen_dice   REAL,
    provenance      TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS predictions_by_time ON predictions(created_at);
";

pub struct LedgerEntry<'a> {
    pub source_file: &'a str,
    pub prediction: &'a Prediction,
    pub actual: Option<&'a str>,
    pub similarity: Option<Similarity>,
    pub provenance: Provenance,
}

pub struct Ledger {
    conn: Mutex<Connection>,
    path: PathBuf,
}

fn sha256(s: &str) -> String {
    hex::encode(Sha256::digest(s.as_bytes()))
}

impl Ledger {
    pub fn default_path() -> Option<PathBuf> {
        directories::ProjectDirs::from("", "", "tailf-r").map(|d| d.data_dir().join("ledger.sqlite3"))
    }

    pub fn open(path: &Path) -> Result<Self> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let conn = Connection::open(path)?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.execute_batch(SCHEMA)?;
        Ok(Self { conn: Mutex::new(conn), path: path.to_path_buf() })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn record(&self, e: LedgerEntry<'_>) {
        let p = e.prediction;
        let provenance = match e.provenance {
            Provenance::Upstream => "upstream",
            Provenance::Pipeline => "pipeline",
        };
        let r = self.conn.lock().execute(
            "INSERT OR REPLACE INTO predictions VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16)",
            params![
                p.id.to_string(),
                p.created_at.to_rfc3339(),
                e.source_file,
                p.seq as i64,
                p.source.to_string(),
                p.label.as_ref(),
                p.confidence.get() as f64,
                p.latency.as_millis() as i64,
                p.text,
                sha256(&p.text),
                e.actual,
                e.actual.map(sha256),
                e.similarity.map(|s| s.levenshtein),
                e.similarity.map(|s| s.jaro_winkler),
                e.similarity.map(|s| s.sorensen_dice),
                provenance,
            ],
        );
        if let Err(err) = r {
            warn!(%err, "ledger write failed");
        }
    }

    pub fn len(&self) -> u64 {
        self.conn
            .lock()
            .query_row("SELECT COUNT(*) FROM predictions", [], |r| r.get::<_, i64>(0))
            .map(|n| n as u64)
            .unwrap_or(0)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}
