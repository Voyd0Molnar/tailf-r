# tailf-r

`tail(1)`, but a language model predicts the next line of your log **before the program writes it**.
Now in a 10-crate Cargo workspace with 378 transitive dependencies.

```
$ tailf-r -f /var/log/app.log
2026-12-19 05:57:43 INFO  [worker-2] GET /api/items/1004 200 6ms
2026-12-19 05:57:43 INFO  [worker-3] GET /api/items/1005 200 7ms  ‹🔮 76% markov›   <- dimmed guess, replaced by the real line
```

It behaves like GNU tail: `-n N`, `-n +N`, `-f`, `-F` (rotation, truncation), `--retry`, `-s`, `-q`, `-v`,
several files with `==> name <==` headers, standard input, `| head`, and the same exit codes. When stdout is not a
terminal it prints exactly what tail prints.

## The Oracle

On a terminal, two predictors guess the next line:

* **markov**: an on-device model that turns lines into templates, runs an order-2 chain over them, and
  extrapolates the numbers (counters go up, round-robin columns wrap, timestamps are copied). Instant.
* **llm**: a local model through Ollama (`OLLAMA_HOST`, `--model`). The guess types itself into the ghost line token by token
  and replaces the markov guess when it is done, if reality has not overtaken it by then.

`--score` grades every real line against its guess, and `--stats` prints a report on exit.
Similarity is computed as three metrics (Levenshtein, Jaro-Winkler, Sørensen-Dice) in parallel on a rayon
work-stealing pool. For two strings.

## Predictive Log Streaming (beta)

```
tailf-r -f app.log --predictive-streaming        # or --pls, or --pls=1.5
```

Predictive Log Streaming cuts the perceived latency between log writes. Once the upstream writer goes past the
latency budget (default 2.5 s), the predictive pipeline delivers high-confidence lines straight into the stream,
so your terminal never sits idle. Without `-f`, `--prefetch-depth N` appends N predictive frames after the
historical window. It works in pipes, too.

`--provenance-markers` adds provenance metadata to lines from the pipeline.

## Enterprise Edition

| Capability | Flag |
|---|---|
| Prometheus scrape target, `/healthz`, JSON API at `/v1/stats` (axum + tower-http, CORS: permissive) | `--metrics-addr 127.0.0.1:9898` |
| Content-addressed prediction ledger in SQLite (WAL), SHA-256 attestation of every guess and outcome | `--ledger [--ledger-path PATH]` |
| Layered configuration: defaults < `~/.config/tailf-r/config.toml` < `TAILF_R_*` < CLI (figment) | |
| Build provenance and a software bill of materials in `--version` | `tailf-r --version` |
| Two error-reporting frameworks (miette and color-eyre) | always on |

```toml
# ~/.config/tailf-r/config.toml
model = "qwen2.5:14b-instruct-q6_K"
temperature = 0.2
metrics_addr = "127.0.0.1:9898"
ledger = true
```

## Architecture

```
tailf-r                 the binary: CLI, config merge, wiring
crates/
  tailf-r-error         TailError, miette diagnostics, strerror(3) emulation
  tailf-r-domain        FileId, LogLine, Confidence, Prediction, Provenance, LinesSpec, Backend
  tailf-r-source        files, stdin, inotify, rotation, the Turnstile
  tailf-r-oracle        NextLinePredictor, PredictorRegistryFactory, template model, Ollama
  tailf-r-render        the ghost line
  tailf-r-telemetry     Stats, Prometheus exposition, HTTP control plane
  tailf-r-ledger        SQLite prediction ledger
  tailf-r-config        figment settings
  tailf-r-engine        the event loop
```

## Demo

```
bash demo/demo.sh
```

Four acts, about three minutes, in a real terminal: a plain tail, `-f` with the oracle (fast log, then slow
log), Predictive Log Streaming after the program goes quiet, and the Enterprise Edition.

## Build

```
cargo build --release      # fat LTO, one codegen unit, 378 crates: get a coffee
cargo install --path .
```

## License

[WTFPL](LICENSE). You just do what you want to. Predictive Log Streaming included.
