# tailf-r 🦀

![Rewritten in Rust](https://img.shields.io/badge/rewritten%20in-Rust%20🦀-orange)
![Memory safe](https://img.shields.io/badge/memory-safe-brightgreen)
![Blazingly fast](https://img.shields.io/badge/blazingly-fast*-red)
![unsafe](https://img.shields.io/badge/unsafe-0%20lines%20(ours)-blue)
![AI](https://img.shields.io/badge/AI-powered-blueviolet)
![Dependencies](https://img.shields.io/badge/dependencies-378-yellow)
![License](https://img.shields.io/badge/license-WTFPL-lightgrey)

> **`tail(1)`, rewritten in Rust.** Memory-safe. Blazingly fast.\* Fearless concurrency. Zero-cost abstractions.
> Now with AI: a language model predicts the next line of your log **before the program writes it**.

For 40 years, the world has trusted its logs to a `tail` written in C, a language where any line could be a
buffer overflow waiting to happen. Not anymore. tailf-r brings the guarantees of Rust's ownership model, the
borrow checker and `#![forbid(unsafe_code)]` to the last frontier of systems programming: printing the
end of a file.

Now in a 10-crate Cargo workspace with 378 transitive dependencies.

```
$ tailf-r -f /var/log/app.log
2026-12-19 05:57:43 INFO  [worker-2] GET /api/items/1004 200 6ms
2026-12-19 05:57:43 INFO  [worker-3] GET /api/items/1005 200 7ms  ‹🔮 76% markov›   <- dimmed guess, replaced by the real line
```

It behaves like GNU tail: `-n N`, `-n +N`, `-f`, `-F` (rotation, truncation), `--retry`, `-s`, `-q`, `-v`,
several files with `==> name <==` headers, standard input, `| head`, and the same exit codes. When stdout is not a
terminal it prints exactly what tail prints.

## Why Rust?

| | GNU tail | tailf-r 🦀 |
|---|---|---|
| Language | C (unsafe 😱) | Rust (memory safe 🦀) |
| `unsafe` in our own code | the whole file | 0 lines, enforced by `#![forbid(unsafe_code)]` in every crate |
| `unsafe` in dependencies | n/a | not our problem |
| Binary size | 102 KB | 12.6 MB (**123× more features**) |
| Dependencies | libc | 378 crates, all of them blazingly fast |
| `tail -n 10` on 100 000 lines | 0.25 ms | 2.74 ms\* |
| Knows the next line | no | yes, sometimes |
| Prometheus endpoint | no | yes |
| Fearless concurrency | no | tokio, rayon, 4 thread kinds, one `Turnstile` |
| Can be rewritten in Rust | yes | already done |

\* *Blazingly fast compared to waiting for the program to actually write the line. Measured on a
Ryzen 7 7840HS, 50 runs each, including the time it takes to start a multi-threaded async runtime, install
two panic hooks and merge a layered configuration before printing 10 lines.*

### Rust guarantees

- 🦀 **Memory safety**: no use-after-free, no data races, no buffer overflows in a program that reads a file
  and prints it.
- ⚡ **Zero-cost abstractions**: every `String` has a newtype, every newtype has a builder, every builder has a
  trait, and it all compiles away (in 2 minutes, with fat LTO).
- 🧵 **Fearless concurrency**: three string-similarity metrics computed in parallel on a work-stealing thread
  pool. For two strings.
- 🛡️ **Fearless error handling**: two error-reporting frameworks (miette *and* color-eyre), so no error goes
  unreported twice.
- 📦 **Fearless dependencies**: `cargo build` downloads 378 crates you will never read.
- 🔮 **Fearless predictions**: the borrow checker cannot stop a language model from hallucinating, but it
  makes sure the hallucination is memory-safe.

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
