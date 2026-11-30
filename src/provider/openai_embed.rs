use anyhow::{anyhow, bail, Result};
use reqwest::blocking::Client;
use serde_json::{json, Value};

use super::{http_client, normalize, post_json, Embedder};
use crate::config::EmbeddingConfig;

pub struct OpenAiEmbedder {
    client: Client,
    url: String,
    model: String,
    dim: usize,
    key: String,
}

impl OpenAiEmbedder {
    pub fn new(cfg: &EmbeddingConfig, key: String) -> Result<Self> {
        let client = http_client()?;
        Ok(Self {
            client,
            url: format!("{}/embeddings", cfg.base_url.trim_end_matches('/')),
            model: cfg.model.clone(),
            dim: cfg.dim,
            key,
        })
    }
}

impl Embedder for OpenAiEmbedder {
    fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
        if texts.is_empty() {
            return Ok(Vec::new());
        }
        let body = json!({
            "model": self.model,
            "input": texts,
            "encoding_format": "float",
        });
        let response = post_json(&self.client, &self.url, &self.key, &body)?;
        let data = response
            .get("data")
            .and_then(Value::as_array)
            .ok_or_else(|| anyhow!("embedding response has no `data` array: {response}"))?;

        let mut out: Vec<Option<Vec<f32>>> = vec![None; texts.len()];
        for (position, item) in data.iter().enumerate() {
            let index = item
                .get("index")
                .and_then(Value::as_u64)
                .map(|v| v as usize)
                .unwrap_or(position);
            let embedding = item
                .get("embedding")
                .and_then(Value::as_array)
                .ok_or_else(|| anyhow!("embedding item has no `embedding` array"))?;
            let vector: Vec<f32> = embedding
                .iter()
                .map(|v| v.as_f64().unwrap_or(0.0) as f32)
                .collect();
            if vector.len() != self.dim {
                bail!(
                    "embedding dimension mismatch: got {}, expected {} (model {})",
                    vector.len(),
                    self.dim,
                    self.model
                );
            }
            if index >= out.len() {
                bail!("embedding response index out of range: {index}");
            }
            out[index] = Some(normalize(vector));
        }

        out.into_iter()
            .map(|item| item.ok_or_else(|| anyhow!("embedding response missing an item")))
            .collect()
    }

    fn dim(&self) -> usize {
        self.dim
    }

    fn model_id(&self) -> String {
        format!("openai:{}:{}", self.model, self.dim)
    }
}
