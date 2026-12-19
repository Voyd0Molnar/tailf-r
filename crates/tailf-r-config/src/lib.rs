//! Layered configuration: defaults < config.toml < TAILF_R_* environment < CLI.

#![forbid(unsafe_code)]

use std::path::PathBuf;

use figment::{
    providers::{Env, Format, Toml},
    Figment,
};
use serde::Deserialize;

#[derive(Debug, Default, Clone, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub model: Option<String>,
    pub endpoint: Option<String>,
    pub temperature: Option<f32>,
    pub context: Option<usize>,
    pub metrics_addr: Option<String>,
    pub ledger: Option<bool>,
    pub ledger_path: Option<PathBuf>,
    pub predictive_streaming: Option<f64>,
}

impl Settings {
    pub fn path() -> Option<PathBuf> {
        directories::ProjectDirs::from("", "", "tailf-r").map(|d| d.config_dir().join("config.toml"))
    }

    pub fn load() -> Result<Self, Box<figment::Error>> {
        let mut fig = Figment::new();
        if let Some(p) = Self::path() {
            fig = fig.merge(Toml::file(p));
        }
        fig.merge(Env::prefixed("TAILF_R_").ignore(&["LOG", "BIN", "BACKEND"]))
            .extract()
            .map_err(Box::new)
    }
}
