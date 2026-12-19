//! The event loop: real lines in, guesses out.

#![forbid(unsafe_code)]

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use parking_lot::RwLock;
use tokio::sync::mpsc;
use tracing::{debug, trace};
use typed_builder::TypedBuilder;

use tailf_r_domain::{FileId, LogLine, Prediction, Provenance, Similarity};
use tailf_r_ledger::{Ledger, LedgerEntry};
use tailf_r_oracle::{PredictionContext, PredictorRegistry, TemplateModel};
use tailf_r_render::Renderer;
use tailf_r_source::SourceEvent;
use tailf_r_telemetry::SharedStats;

#[derive(Debug, Clone, TypedBuilder)]
pub struct EngineConfig {
    follow: bool,
    context: usize,
    temperature: f32,
    oracle_timeout: Duration,
    /// Predictive Log Streaming latency budget.
    pls_budget: Option<Duration>,
    prefetch_depth: usize,
    score: bool,
    stats: bool,
}

struct FileState {
    display: String,
    model: Arc<RwLock<TemplateModel>>,
    seq: u64,
    seq_started: Instant,
    eof: bool,
}

struct OracleOutcome {
    file: FileId,
    seq: u64,
    result: Result<Option<Prediction>, String>,
}

pub struct Engine {
    cfg: EngineConfig,
    files: Vec<FileState>,
    registry: PredictorRegistry,
    renderer: Renderer,
    stats: SharedStats,
    ledger: Option<Arc<Ledger>>,
    ghost: Option<Prediction>,
    active: Option<FileId>,
    last_activity: Instant,
    oracle_inflight: bool,
    oracle_dirty: bool,
    oracle_settled: Option<(FileId, u64)>,
    oracle_warned: bool,
    oracle_tx: mpsc::UnboundedSender<OracleOutcome>,
    oracle_rx: Option<mpsc::UnboundedReceiver<OracleOutcome>>,
    partial_tx: mpsc::UnboundedSender<Prediction>,
    partial_rx: Option<mpsc::UnboundedReceiver<Prediction>>,
    frames_left: usize,
    had_error: bool,
}

impl Engine {
    pub fn new(
        cfg: EngineConfig,
        displays: Vec<String>,
        registry: PredictorRegistry,
        renderer: Renderer,
        stats: SharedStats,
        ledger: Option<Arc<Ledger>>,
    ) -> Self {
        let (oracle_tx, oracle_rx) = mpsc::unbounded_channel();
        let (partial_tx, partial_rx) = mpsc::unbounded_channel();
        let files = displays
            .into_iter()
            .map(|display| FileState {
                display,
                model: Arc::new(RwLock::new(TemplateModel::new(cfg.context))),
                seq: 0,
                seq_started: Instant::now(),
                eof: false,
            })
            .collect();
        let frames_left = if cfg.pls_budget.is_some() && !cfg.follow { cfg.prefetch_depth } else { 0 };
        Self {
            cfg,
            files,
            registry,
            renderer,
            stats,
            ledger,
            ghost: None,
            active: None,
            last_activity: Instant::now(),
            oracle_inflight: false,
            oracle_dirty: false,
            oracle_settled: None,
            oracle_warned: false,
            oracle_tx,
            oracle_rx: Some(oracle_rx),
            partial_tx,
            partial_rx: Some(partial_rx),
            frames_left,
            had_error: false,
        }
    }

    /// Whether anyone will ever see a prediction.
    fn predictions_wanted(&self) -> bool {
        !self.registry.is_empty()
            && (self.renderer.ghosts_enabled()
                || self.cfg.pls_budget.is_some()
                || (self.cfg.follow && (self.cfg.score || self.cfg.stats)))
    }

    fn temperature(&self) -> f32 {
        if self.cfg.pls_budget.is_some() { self.cfg.temperature.max(0.7) } else { self.cfg.temperature }
    }

    pub async fn run(mut self, mut sources: mpsc::Receiver<SourceEvent>) -> i32 {
        let mut oracle_rx = self.oracle_rx.take().expect("run once");
        let mut partial_rx = self.partial_rx.take().expect("run once");
        let mut tick = tokio::time::interval(Duration::from_millis(100));
        let ctrl_c = tokio::signal::ctrl_c();
        tokio::pin!(ctrl_c);
        let mut sources_open = true;

        loop {
            tokio::select! {
                biased;
                _ = &mut ctrl_c => {
                    self.shutdown(true);
                    return 130;
                }
                ev = sources.recv(), if sources_open => match ev {
                    Some(ev) => self.on_source(ev).await,
                    None => sources_open = false,
                },
                Some(o) = oracle_rx.recv() => self.on_oracle(o),
                Some(p) = partial_rx.recv() => self.on_partial(p),
                _ = tick.tick() => {}
            }
            self.maybe_deliver_predictive_frame().await;
            if self.finished() {
                self.shutdown(false);
                return i32::from(self.had_error);
            }
        }
    }

    async fn on_source(&mut self, ev: SourceEvent) {
        match ev {
            SourceEvent::Train { file, lines } => {
                let mut m = self.files[file.0].model.write();
                for l in &lines {
                    m.observe(l);
                }
            }
            SourceEvent::Line { file, line, live } => self.emit(file, line, live, Provenance::Upstream).await,
            SourceEvent::CaughtUp { file } => {
                if self.active.is_none() || self.active == Some(file) {
                    self.active = Some(file);
                    self.request_predictions(file).await;
                }
            }
            SourceEvent::Notice { file, message, error } => {
                debug!(file = file.0, error, %message, "source notice");
                self.had_error |= error;
                self.renderer.notice(&message);
            }
            SourceEvent::Eof { file } => self.files[file.0].eof = true,
        }
    }

    async fn emit(&mut self, file: FileId, line: LogLine, live: bool, provenance: Provenance) {
        let mut score = None;
        if provenance == Provenance::Upstream && live {
            if let Some(g) = &self.ghost {
                if g.file == file && g.seq == self.files[file.0].seq {
                    let sim = similarity(&g.text, line.text());
                    let s = sim.levenshtein;
                    self.stats.write().record_score(s, g, line.text());
                    if let Some(ledger) = &self.ledger {
                        ledger.record(LedgerEntry {
                            source_file: &self.files[file.0].display,
                            prediction: g,
                            actual: Some(line.text()),
                            similarity: Some(sim),
                            provenance: Provenance::Upstream,
                        });
                    }
                    trace!(score = s, guess = %g.text, actual = %line.text(), "scored");
                    score = Some(s);
                }
            }
        }
        let fs = &mut self.files[file.0];
        self.renderer.print_line(file, &fs.display, &line, score, provenance);
        fs.model.write().observe(line.text());
        fs.seq += 1;
        fs.seq_started = Instant::now();
        self.ghost = None;
        self.active = Some(file);
        if live || provenance == Provenance::Pipeline {
            self.last_activity = Instant::now();
            self.request_predictions(file).await;
        }
    }

    fn context_for(&self, file: FileId) -> PredictionContext {
        let fs = &self.files[file.0];
        let recent: Arc<[String]> = fs.model.read().recent_lines(self.cfg.context).into();
        PredictionContext {
            file,
            seq: fs.seq,
            model: fs.model.clone(),
            recent,
            temperature: self.temperature(),
            hint: None,
            progress: self.renderer.ghosts_enabled().then(|| self.partial_tx.clone()),
        }
    }

    async fn request_predictions(&mut self, file: FileId) {
        if !self.predictions_wanted() {
            return;
        }
        let mut ctx = self.context_for(file);
        if let Some(fast) = &self.registry.fast {
            if let Ok(Some(p)) = fast.predict(&ctx).await {
                ctx.hint = Some(p.text.clone());
                self.on_prediction(p);
            }
        }
        self.spawn_oracle(ctx);
    }

    fn spawn_oracle(&mut self, ctx: PredictionContext) {
        let Some(oracle) = self.registry.oracle.clone() else { return };
        if self.oracle_inflight {
            self.oracle_dirty = true;
            return;
        }
        self.oracle_inflight = true;
        let tx = self.oracle_tx.clone();
        tokio::spawn(async move {
            let result = oracle.predict(&ctx).await.map_err(|e| e.to_string());
            let _ = tx.send(OracleOutcome { file: ctx.file, seq: ctx.seq, result });
        });
    }

    fn on_oracle(&mut self, o: OracleOutcome) {
        self.oracle_inflight = false;
        match o.result {
            Ok(p) => {
                self.stats.write().record_oracle(p.as_ref(), false);
                if let Some(p) = p {
                    self.on_prediction(p);
                }
            }
            Err(e) => {
                self.stats.write().record_oracle(None, true);
                debug!(error = %e, "oracle failed");
                if !self.oracle_warned {
                    self.oracle_warned = true;
                    self.renderer.notice(&format!("oracle unavailable ({e}); using the on-device model"));
                }
            }
        }
        self.oracle_settled = Some((o.file, o.seq));
        if std::mem::take(&mut self.oracle_dirty) {
            if let Some(file) = self.active {
                let mut ctx = self.context_for(file);
                ctx.hint = self.ghost.as_ref().map(|g| g.text.clone());
                self.spawn_oracle(ctx);
            }
        }
    }

    fn on_prediction(&mut self, p: Prediction) {
        if self.active != Some(p.file) || p.seq != self.files[p.file.0].seq {
            self.stats.write().stale += 1;
            return;
        }
        let replace = match &self.ghost {
            None => true,
            Some(g) => g.file != p.file || g.seq != p.seq || p.source.priority() >= g.source.priority(),
        };
        if replace {
            trace!(
                id = %p.id,
                at = %p.created_at.format("%H:%M:%S%.3f"),
                confidence = p.confidence.get(),
                source = %p.source,
                latency_ms = p.latency.as_millis() as u64,
                "prediction accepted"
            );
            self.stats.write().predictions += 1;
            self.renderer.show_ghost(&p);
            self.ghost = Some(p);
        }
    }

    /// A half-written LLM guess: shown, never scored or committed.
    fn on_partial(&mut self, p: Prediction) {
        if self.active != Some(p.file) || p.seq != self.files[p.file.0].seq {
            return;
        }
        if self.ghost.as_ref().is_some_and(|g| g.seq == p.seq && g.source.priority() >= p.source.priority()) {
            return;
        }
        self.renderer.show_ghost(&p);
    }

    /// The best guess for the current line is as good as it is going to get.
    fn settled(&self) -> bool {
        let Some(file) = self.active else { return true };
        let fs = &self.files[file.0];
        let timeout = if self.cfg.follow { self.cfg.oracle_timeout } else { self.cfg.oracle_timeout.min(Duration::from_secs(3)) };
        self.registry.oracle.is_none()
            || self.ghost.as_ref().is_some_and(|g| g.source.priority() >= 2)
            || self.oracle_settled == Some((file, fs.seq))
            || fs.seq_started.elapsed() >= timeout
    }

    fn all_eof(&self) -> bool {
        self.files.iter().all(|f| f.eof)
    }

    async fn maybe_deliver_predictive_frame(&mut self) {
        let Some(budget) = self.cfg.pls_budget else { return };
        if !self.cfg.follow && (!self.all_eof() || self.frames_left == 0) {
            return;
        }
        let budget = if self.cfg.follow { budget } else { Duration::ZERO };
        if self.last_activity.elapsed() < budget || !self.settled() {
            return;
        }
        let Some(frame) = self.ghost.clone() else { return };
        self.frames_left = self.frames_left.saturating_sub(1);
        self.stats.write().pipeline_frames += 1;
        if let Some(ledger) = &self.ledger {
            ledger.record(LedgerEntry {
                source_file: &self.files[frame.file.0].display,
                prediction: &frame,
                actual: None,
                similarity: None,
                provenance: Provenance::Pipeline,
            });
        }
        self.emit(frame.file, LogLine::materialized(&frame.text), true, Provenance::Pipeline).await;
    }

    fn finished(&self) -> bool {
        if !self.all_eof() {
            return false;
        }
        if self.cfg.follow {
            // Upstream is gone. The pipeline is not.
            return self.cfg.pls_budget.is_none();
        }
        if self.frames_left > 0 && self.ghost.is_some() {
            return false;
        }
        !self.renderer.ghosts_enabled() || self.ghost.is_none() || self.settled()
    }

    fn shutdown(&mut self, interrupted: bool) {
        if interrupted || self.cfg.follow {
            self.renderer.clear_ghost();
        } else {
            // A half-typed LLM guess may be on screen: leave the settled one instead.
            if let Some(g) = self.ghost.clone() {
                self.renderer.show_ghost(&g);
            }
            self.renderer.persist_ghost();
        }
        self.renderer.forget_ghost();
        if self.cfg.stats {
            self.stats.read().print();
        }
    }
}

/// Three similarity metrics on a work-stealing thread pool. For two strings.
fn similarity(guess: &str, actual: &str) -> Similarity {
    let ((levenshtein, jaro_winkler), sorensen_dice) = rayon::join(
        || rayon::join(|| strsim::normalized_levenshtein(guess, actual), || strsim::jaro_winkler(guess, actual)),
        || strsim::sorensen_dice(guess, actual),
    );
    Similarity { levenshtein, jaro_winkler, sorensen_dice }
}
