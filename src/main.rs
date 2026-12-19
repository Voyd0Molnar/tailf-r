//! tailf-r: Predictive Log Streaming platform. Also a tail.

#![forbid(unsafe_code)]

mod build_info;
mod cli;

use std::{io::IsTerminal, path::Path, sync::Arc, time::Duration};

use clap::{parser::ValueSource, ArgMatches, CommandFactory, FromArgMatches};
use futures::future::OptionFuture;
use indicatif::{ProgressBar, ProgressStyle};
use tailf_r_config::Settings;
use tailf_r_domain::FileId;
use tailf_r_engine::{Engine, EngineConfig};
use tailf_r_ledger::Ledger;
use tailf_r_oracle::{PredictorRegistry, PredictorRegistryFactory};
use tailf_r_render::Renderer;
use tailf_r_source::{FollowOptions, SourceKind, SourceSpec, Turnstile};
use tailf_r_telemetry::Stats;
use tokio::sync::mpsc;
use tracing_subscriber::EnvFilter;

use crate::cli::{Backend, Cli, ColorWhen};

#[tokio::main(flavor = "multi_thread")]
async fn main() -> miette::Result<()> {
    // Two error-reporting frameworks are better than one.
    color_eyre::install().map_err(|e| miette::miette!("{e}"))?;
    let matches = Cli::command().get_matches();
    let mut cli = Cli::from_arg_matches(&matches).unwrap_or_else(|e| e.exit());
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_env("TAILF_R_LOG").unwrap_or_else(|_| EnvFilter::new("off")))
        .with_writer(std::io::stderr)
        .init();
    let settings = Settings::load().map_err(|e| miette::miette!("config: {e}"))?;
    apply_settings(&mut cli, &matches, settings);
    let code = run(cli).await?;
    std::process::exit(code);
}

/// The CLI wins, unless the user left the flag at its default.
fn apply_settings(cli: &mut Cli, m: &ArgMatches, s: Settings) {
    let defaulted = |id: &str| matches!(m.value_source(id), None | Some(ValueSource::DefaultValue));
    if defaulted("model") && s.model.is_some() {
        cli.model = s.model;
    }
    if let (true, Some(e)) = (defaulted("endpoint"), s.endpoint) {
        cli.endpoint = e;
    }
    if let (true, Some(t)) = (defaulted("temperature"), s.temperature) {
        cli.temperature = t;
    }
    if let (true, Some(c)) = (defaulted("context"), s.context) {
        cli.context = c;
    }
    if let (true, Some(a)) = (defaulted("metrics_addr"), s.metrics_addr.and_then(|a| a.parse().ok())) {
        cli.metrics_addr = Some(a);
    }
    if defaulted("ledger") && s.ledger == Some(true) {
        cli.ledger = true;
    }
    if defaulted("ledger_path") && s.ledger_path.is_some() {
        cli.ledger_path = s.ledger_path;
    }
    if defaulted("predictive_streaming") && s.predictive_streaming.is_some() {
        cli.predictive_streaming = s.predictive_streaming;
    }
}

async fn run(cli: Cli) -> miette::Result<i32> {
    let follow = cli.follow || cli.follow_name;
    let tty = std::io::stdout().is_terminal();
    let color = match cli.color {
        ColorWhen::Always => true,
        ColorWhen::Never => false,
        ColorWhen::Auto => tty && std::env::var_os("NO_COLOR").is_none(),
    };

    let mut specs: Vec<SourceSpec> = cli
        .files
        .iter()
        .enumerate()
        .map(|(i, p)| {
            let stdin = p == Path::new("-");
            SourceSpec {
                id: FileId(i),
                display: if stdin { "standard input".into() } else { p.display().to_string() },
                kind: if stdin { SourceKind::Stdin } else { SourceKind::Path(p.clone()) },
            }
        })
        .collect();
    if specs.is_empty() {
        specs.push(SourceSpec { id: FileId(0), display: "standard input".into(), kind: SourceKind::Stdin });
    }

    let renderer = Renderer::builder()
        .tty(tty)
        .color(color)
        .ghosts(tty && !cli.no_ghost)
        .score(cli.score)
        .provenance_markers(cli.provenance_markers)
        .show_headers(cli.verbose || (specs.len() > 1 && !cli.quiet))
        .build();

    let pls_budget = cli.predictive_streaming.map(|s| Duration::from_secs_f64(s.max(0.0)));
    let observed = cli.metrics_addr.is_some() || cli.ledger;
    let wants_predictions = (renderer.tty() && !cli.no_ghost)
        || pls_budget.is_some()
        || (follow && (cli.score || cli.stats || observed));
    let consult = wants_predictions && cli.backend != Backend::None;

    let spinner = (consult && std::io::stderr().is_terminal()).then(|| {
        let pb = ProgressBar::new_spinner().with_message("Calibrating Predictive Log Streaming…");
        pb.set_style(ProgressStyle::with_template("{spinner} {msg}").expect("static template"));
        pb.enable_steady_tick(Duration::from_millis(80));
        pb
    });
    let endpoint = cli.normalized_endpoint();
    let registry = OptionFuture::from(
        consult.then(|| PredictorRegistryFactory::build(cli.backend, &endpoint, cli.model.clone())),
    )
    .await
    .transpose()?
    .unwrap_or_else(PredictorRegistry::empty);
    if let Some(pb) = spinner {
        pb.finish_and_clear();
    }

    let stats = Stats::shared();
    if let Some(addr) = cli.metrics_addr {
        tailf_r_telemetry::http::serve(addr, stats.clone())
            .await
            .map_err(|e| miette::miette!("cannot bind telemetry control plane on {addr}: {e}"))?;
    }

    let ledger = if cli.ledger {
        let path = cli
            .ledger_path
            .clone()
            .or_else(Ledger::default_path)
            .ok_or_else(|| miette::miette!("no data directory for the prediction ledger; pass --ledger-path"))?;
        Some(Arc::new(Ledger::open(&path)?))
    } else {
        None
    };

    let cfg = EngineConfig::builder()
        .follow(follow)
        .context(cli.context.max(1))
        .temperature(cli.temperature)
        .oracle_timeout(cli.oracle_timeout)
        .pls_budget(pls_budget)
        .prefetch_depth(cli.prefetch_depth)
        .score(cli.score)
        .stats(cli.stats)
        .build();

    let opts = FollowOptions::builder()
        .lines(cli.lines)
        .follow(follow)
        .follow_name(cli.follow_name)
        .retry(cli.retry || cli.follow_name)
        .sleep(Duration::from_secs_f64(cli.sleep_interval.max(0.01)))
        .train_lines(cli.train_lines)
        .build();

    let (tx, rx) = mpsc::channel(4096);
    let turnstile = Arc::new(Turnstile::default());
    let displays = specs.iter().map(|s| s.display.clone()).collect();
    for spec in specs {
        tailf_r_source::spawn(spec, opts.clone(), turnstile.clone(), tx.clone());
    }
    drop(tx);

    Ok(Engine::new(cfg, displays, registry, renderer, stats, ledger).run(rx).await)
}
