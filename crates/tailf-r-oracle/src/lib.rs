//! Predictor abstraction layer, factory and registry.

#![forbid(unsafe_code)]

// Facade re-exports so submodules can keep their `crate::` paths.
pub use tailf_r_domain as domain;
pub use tailf_r_error as error;
pub mod cli {
    pub use tailf_r_domain::Backend;
}

pub mod ollama;
pub mod template;

use std::sync::Arc;

use async_trait::async_trait;
use parking_lot::RwLock;
use tokio::sync::mpsc;
use tracing::debug;

use crate::{
    cli::Backend,
    domain::{FileId, Prediction, PredictorKind},
    error::Result,
};

pub use template::TemplateModel;

/// Everything a predictor may look at.
#[derive(Clone)]
pub struct PredictionContext {
    pub file: FileId,
    pub seq: u64,
    pub model: Arc<RwLock<TemplateModel>>,
    pub recent: Arc<[String]>,
    pub temperature: f32,
    /// The on-device guess, used for calibration by heavier predictors.
    pub hint: Option<String>,
    /// Streaming predictors push partial guesses here while they generate.
    pub progress: Option<mpsc::UnboundedSender<Prediction>>,
}

#[async_trait]
pub trait NextLinePredictor: Send + Sync {
    fn kind(&self) -> PredictorKind;
    fn label(&self) -> Arc<str>;
    async fn predict(&self, ctx: &PredictionContext) -> Result<Option<Prediction>>;
}

pub struct PredictorRegistry {
    pub fast: Option<Box<dyn NextLinePredictor>>,
    pub oracle: Option<Arc<dyn NextLinePredictor>>,
}

impl PredictorRegistry {
    pub fn empty() -> Self {
        Self { fast: None, oracle: None }
    }

    pub fn is_empty(&self) -> bool {
        self.fast.is_none() && self.oracle.is_none()
    }
}

pub struct PredictorRegistryFactory;

impl PredictorRegistryFactory {
    pub async fn build(backend: Backend, endpoint: &str, model: Option<String>) -> Result<PredictorRegistry> {
        let fast: Option<Box<dyn NextLinePredictor>> = match backend {
            Backend::None => None,
            _ => Some(Box::new(template::TemplatePredictor::new())),
        };
        let oracle: Option<Arc<dyn NextLinePredictor>> = match backend {
            Backend::Ollama => Some(Arc::new(ollama::OllamaOracle::connect(endpoint, model).await?)),
            Backend::Auto => match ollama::OllamaOracle::connect(endpoint, model).await {
                Ok(o) => Some(Arc::new(o)),
                Err(e) => {
                    debug!(error = %e, "no oracle, on-device model only");
                    None
                }
            },
            Backend::Markov | Backend::None => None,
        };
        Ok(PredictorRegistry { fast, oracle })
    }
}
