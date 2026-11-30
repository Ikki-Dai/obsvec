use anyhow::{anyhow, bail, Result};
use reqwest::blocking::Client;
use serde_json::{json, Value};

use super::{http_client, post_json, RerankHit, Reranker};
use crate::config::RerankConfig;

pub struct SiliconFlowReranker {
    client: Client,
    url: String,
    model: String,
    key: String,
}

impl SiliconFlowReranker {
    pub fn new(cfg: &RerankConfig, key: String) -> Result<Self> {
        let client = http_client()?;
        Ok(Self {
            client,
            url: format!("{}/rerank", cfg.base_url.trim_end_matches('/')),
            model: cfg.model.clone(),
            key,
        })
    }
}

impl Reranker for SiliconFlowReranker {
    fn rerank(&self, query: &str, docs: &[String], top_n: usize) -> Result<Vec<RerankHit>> {
        if docs.is_empty() {
            return Ok(Vec::new());
        }
        let top_n = top_n.clamp(1, docs.len());
        let body = json!({
            "model": self.model,
            "query": query,
            "documents": docs,
            "top_n": top_n,
            "return_documents": false,
        });
        let response = post_json(&self.client, &self.url, &self.key, &body)?;
        let results = response
            .get("results")
            .and_then(Value::as_array)
            .ok_or_else(|| anyhow!("rerank response has no `results` array: {response}"))?;

        let mut hits: Vec<RerankHit> = Vec::new();
        let mut malformed = 0usize;
        for item in results {
            let index = item.get("index").and_then(Value::as_u64);
            let score = item.get("relevance_score").and_then(Value::as_f64);
            match (index, score) {
                (Some(index), Some(score)) => {
                    hits.push(RerankHit {
                        index: index as usize,
                        score: score as f32,
                    });
                }
                _ => malformed += 1,
            }
        }
        // An empty or unusable answer means the provider did not rerank
        // anything; reporting it as a success would silently downgrade the
        // result to the unreranked order.
        if hits.is_empty() {
            bail!(
                "rerank response contained no usable results ({malformed} malformed entries, \
                 {} returned)",
                results.len()
            );
        }

        hits.sort_by(|a, b| {
            b.score
                .partial_cmp(&a.score)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        hits.truncate(top_n);
        Ok(hits)
    }
}
