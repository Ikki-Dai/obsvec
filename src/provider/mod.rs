pub mod openai_embed;
pub mod siliconflow_rerank;

use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use reqwest::blocking::Client;

use crate::config::{EmbeddingConfig, RerankConfig};

pub trait Embedder: Send + Sync {
    fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>>;
    fn dim(&self) -> usize;
    fn model_id(&self) -> String;
}

#[derive(Debug, Clone)]
pub struct RerankHit {
    pub index: usize,
    pub score: f32,
}

pub trait Reranker: Send + Sync {
    fn rerank(&self, query: &str, docs: &[String], top_n: usize) -> Result<Vec<RerankHit>>;
}

pub fn build_embedder(cfg: &EmbeddingConfig) -> Result<Option<Box<dyn Embedder>>> {
    match cfg.kind.as_str() {
        "none" => Ok(None),
        "openai" => {
            let key = api_key(&cfg.api_key)?;
            Ok(Some(Box::new(openai_embed::OpenAiEmbedder::new(cfg, key)?)))
        }
        other => {
            bail!("unknown embedding provider kind: {other} (expected \"openai\" or \"none\")")
        }
    }
}

pub fn build_reranker(cfg: &RerankConfig) -> Result<Option<Box<dyn Reranker>>> {
    match cfg.kind.as_str() {
        "none" => Ok(None),
        "siliconflow" => {
            let key = api_key(&cfg.api_key)?;
            Ok(Some(Box::new(
                siliconflow_rerank::SiliconFlowReranker::new(cfg, key)?,
            )))
        }
        other => {
            bail!("unknown rerank provider kind: {other} (expected \"siliconflow\" or \"none\")")
        }
    }
}

/// The API key comes from the configuration file; an empty value counts as
/// "not configured".
pub fn api_key(configured: &str) -> Result<String> {
    let key = configured.trim();
    if key.is_empty() {
        return Err(anyhow!(
            "missing API key: set `api_key` in the obsvec configuration file"
        ));
    }
    Ok(key.to_string())
}

pub fn normalize(mut vector: Vec<f32>) -> Vec<f32> {
    let norm = vector.iter().map(|x| x * x).sum::<f32>().sqrt();
    if norm > 0.0 {
        for value in &mut vector {
            *value /= norm;
        }
    }
    vector
}

pub fn http_client() -> Result<Client> {
    Client::builder()
        .timeout(Duration::from_secs(90))
        .build()
        .context("build HTTP client")
}

pub(crate) fn post_json(
    client: &Client,
    url: &str,
    key: &str,
    body: &serde_json::Value,
) -> Result<serde_json::Value> {
    let mut last_err = None;
    for attempt in 0..3u32 {
        match client.post(url).bearer_auth(key).json(body).send() {
            Ok(response) => {
                let status = response.status();
                let text = response.text().unwrap_or_default();
                if status.is_success() {
                    return serde_json::from_str(&text)
                        .with_context(|| format!("parse JSON response from {url}: {text}"));
                }
                let retryable = status.as_u16() == 429 || status.is_server_error();
                last_err = Some(anyhow!("HTTP {status} from {url}: {text}"));
                if retryable && attempt < 2 {
                    std::thread::sleep(Duration::from_millis(500 * (1 << attempt)));
                    continue;
                }
                break;
            }
            Err(err) => {
                last_err =
                    Some(anyhow::Error::new(err).context(format!("request to {url} failed")));
                if attempt < 2 {
                    std::thread::sleep(Duration::from_millis(500 * (1 << attempt)));
                    continue;
                }
                break;
            }
        }
    }
    Err(last_err.unwrap_or_else(|| anyhow!("request to {url} failed")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_to_unit_length() {
        let v = normalize(vec![3.0, 4.0]);
        assert!((v[0] - 0.6).abs() < 1e-6);
        assert!((v[1] - 0.8).abs() < 1e-6);
    }
}
