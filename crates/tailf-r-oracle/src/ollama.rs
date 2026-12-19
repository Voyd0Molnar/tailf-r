//! The Oracle: a local LLM served by Ollama.

use std::{sync::Arc, time::{Duration, Instant}};

use async_trait::async_trait;
use futures::StreamExt;
use lazy_static::lazy_static;
use chrono::Local;
use serde::{Deserialize, Serialize};
use tracing::{debug, instrument};
use uuid::Uuid;

use super::{NextLinePredictor, PredictionContext};
use crate::{
    domain::{Confidence, Prediction, PredictorKind},
    error::{Result, TailError},
};

lazy_static! {
    static ref USER_AGENT: String =
        format!("tailf-r/{} (+predictive-log-streaming; enterprise)", env!("CARGO_PKG_VERSION"));
}

const SYSTEM_PROMPT: &str = "You predict log files. You are shown the most recent lines of a \
log that is being followed with tail -f. Reply with exactly one line: the next line the program \
will write, verbatim, in the same format, with plausible timestamps and values. No quotes, no \
code fences, no explanation.";

#[derive(Deserialize)]
struct TagsResponse {
    models: Vec<TagModel>,
}

#[derive(Deserialize)]
struct TagModel {
    name: String,
}

#[derive(Serialize)]
struct GenerateRequest<'a> {
    model: &'a str,
    prompt: String,
    system: &'a str,
    stream: bool,
    keep_alive: &'a str,
    options: GenerateOptions,
}

#[derive(Serialize)]
struct GenerateOptions {
    temperature: f32,
    top_p: f32,
    num_predict: i32,
}

#[derive(Deserialize)]
struct GenerateResponse {
    #[serde(default)]
    response: String,
    #[serde(default)]
    done: bool,
}

pub struct OllamaOracle {
    client: reqwest::Client,
    endpoint: String,
    model: String,
    label: Arc<str>,
}

impl OllamaOracle {
    pub async fn connect(endpoint: &str, model: Option<String>) -> Result<Self> {
        let client = reqwest::Client::builder()
            .user_agent(USER_AGENT.as_str())
            .timeout(Duration::from_secs(120))
            .build()?;
        let unreachable = |e: reqwest::Error| TailError::OracleUnreachable {
            endpoint: endpoint.to_owned(),
            reason: e.to_string(),
        };
        let tags: TagsResponse = client
            .get(format!("{endpoint}/api/tags"))
            .timeout(Duration::from_millis(800))
            .send()
            .await
            .map_err(unreachable)?
            .error_for_status()
            .map_err(unreachable)?
            .json()
            .await?;
        let model = match model {
            Some(m) => m,
            None => tags.models.first().ok_or(TailError::NoModels)?.name.clone(),
        };
        let label: Arc<str> = model.split(':').next().unwrap_or(&model).to_owned().into();
        let oracle = Self { client, endpoint: endpoint.to_owned(), model, label };
        oracle.warm_up();
        Ok(oracle)
    }

    /// A generate request without a prompt makes Ollama load the model now,
    /// instead of on the first real guess.
    fn warm_up(&self) {
        let client = self.client.clone();
        let url = format!("{}/api/generate", self.endpoint);
        let body = serde_json::json!({ "model": self.model, "keep_alive": "15m" });
        tokio::spawn(async move {
            let r = client.post(url).json(&body).send().await;
            debug!(ok = r.is_ok(), "oracle warm-up");
        });
    }

    fn extract_line(response: &str) -> Option<String> {
        response
            .lines()
            .map(|l| l.trim_end())
            .filter(|l| !l.trim().is_empty() && !l.trim_start().starts_with("```"))
            .map(|l| {
                let l = l.strip_prefix("Next line:").map(str::trim_start).unwrap_or(l);
                l.trim_matches('`').to_owned()
            })
            .find(|l| !l.is_empty())
    }
}

#[async_trait]
impl NextLinePredictor for OllamaOracle {
    fn kind(&self) -> PredictorKind {
        PredictorKind::Llm
    }

    fn label(&self) -> Arc<str> {
        self.label.clone()
    }

    #[instrument(skip_all, fields(file = ctx.file.0, seq = ctx.seq, model = %self.model))]
    async fn predict(&self, ctx: &PredictionContext) -> Result<Option<Prediction>> {
        let started = Instant::now();
        let mut prompt = String::from("<log>\n");
        for l in ctx.recent.iter() {
            prompt.push_str(l);
            prompt.push('\n');
        }
        prompt.push_str("</log>\nNext line:");

        let req = GenerateRequest {
            model: &self.model,
            prompt,
            system: SYSTEM_PROMPT,
            stream: true,
            keep_alive: "15m",
            options: GenerateOptions { temperature: ctx.temperature, top_p: 0.9, num_predict: 96 },
        };
        let resp = self
            .client
            .post(format!("{}/api/generate", self.endpoint))
            .json(&req)
            .send()
            .await?
            .error_for_status()?;

        // NDJSON stream. Stop as soon as one full line exists: dropping the
        // stream closes the connection and Ollama stops generating.
        let mut stream = resp.bytes_stream();
        let mut pending: Vec<u8> = Vec::new();
        let mut generated = String::new();
        let mut shown = String::new();
        'outer: while let Some(chunk) = stream.next().await {
            pending.extend_from_slice(&chunk?);
            while let Some(nl) = pending.iter().position(|&b| b == b'\n') {
                let frame: Vec<u8> = pending.drain(..=nl).collect();
                let Ok(frame) = serde_json::from_slice::<GenerateResponse>(&frame) else { continue };
                generated.push_str(&frame.response);
                let complete = generated.trim_start().contains('\n') || frame.done;
                if complete {
                    break 'outer;
                }
                if let (Some(tx), Some(partial)) = (&ctx.progress, Self::extract_line(&generated)) {
                    if partial != shown {
                        shown.clone_from(&partial);
                        let _ = tx.send(Prediction {
                            id: Uuid::new_v4(),
                            file: ctx.file,
                            seq: ctx.seq,
                            text: partial,
                            confidence: Confidence::new(0.0),
                            source: self.kind(),
                            label: format!("{}…", self.label).into(),
                            latency: started.elapsed(),
                            created_at: Local::now(),
                        });
                    }
                }
            }
        }
        drop(stream);

        let Some(text) = Self::extract_line(&generated) else { return Ok(None) };

        // Proprietary confidence calibration: agree with the cheap model, sound confident.
        let agreement = ctx
            .hint
            .as_deref()
            .map(|h| strsim::normalized_levenshtein(h, &text) as f32)
            .unwrap_or(0.5);
        Ok(Some(Prediction {
            id: Uuid::new_v4(),
            file: ctx.file,
            seq: ctx.seq,
            text,
            confidence: Confidence::new(0.42 + 0.55 * agreement),
            source: self.kind(),
            label: self.label(),
            latency: started.elapsed(),
            created_at: Local::now(),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_first_real_line() {
        assert_eq!(
            OllamaOracle::extract_line("```\n2026-01-01 INFO ok\n```").as_deref(),
            Some("2026-01-01 INFO ok")
        );
        assert_eq!(OllamaOracle::extract_line("Next line: foo").as_deref(), Some("foo"));
        assert_eq!(OllamaOracle::extract_line("\n\n").as_deref(), None);
    }
}
