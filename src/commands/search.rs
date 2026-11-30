use anyhow::Result;
use serde_json::json;

use crate::config::ResolvedConfig;
use crate::db;
use crate::provider;
use crate::search::{self, RetrievalOptions};

#[derive(Debug, Clone)]
pub struct SearchOptions {
    pub top_k: usize,
    pub tags: Vec<String>,
    pub no_vector: bool,
    pub no_rerank: bool,
    pub json: bool,
}

pub fn run(cfg: &ResolvedConfig, query: &str, opts: &SearchOptions) -> Result<()> {
    crate::commands::require_db(cfg)?;
    let conn = db::open(&cfg.db)?;

    let embedder = if opts.no_vector {
        None
    } else {
        match provider::build_embedder(&cfg.file.embedding) {
            Ok(embedder) => embedder,
            Err(err) => {
                eprintln!("warning: {err:#}");
                None
            }
        }
    };

    let reranker = if opts.no_rerank {
        None
    } else {
        match provider::build_reranker(&cfg.file.rerank) {
            Ok(reranker) => reranker,
            Err(err) => {
                eprintln!("warning: {err:#}");
                None
            }
        }
    };

    let retrieval = RetrievalOptions {
        top_k: opts.top_k,
        tags: opts.tags.clone(),
        no_vector: opts.no_vector,
        no_rerank: opts.no_rerank,
    };

    let outcome = search::search(
        &conn,
        search::SearchParams {
            query,
            query_prefix: &cfg.file.embedding.query_prefix,
            embedder: embedder.as_deref(),
            reranker: reranker.as_deref(),
            config: &cfg.file.search,
            options: &retrieval,
            rerank_top_n: cfg.file.rerank.top_n,
        },
    )?;

    for warning in &outcome.warnings {
        eprintln!("warning: {warning}");
    }

    if opts.json {
        let hits: Vec<serde_json::Value> = outcome
            .hits
            .iter()
            .map(|hit| {
                json!({
                    "path": hit.path,
                    "heading": hit.heading,
                    "start_line": hit.start_line,
                    "end_line": hit.end_line,
                    "score": hit.score,
                    "rerank_score": hit.rerank_score,
                    "tags": hit.tags,
                    "snippet": hit.snippet,
                    "content": hit.content,
                })
            })
            .collect();
        let value = json!({
            "query": query,
            "degraded": outcome.degraded,
            "warnings": outcome.warnings,
            "hits": hits,
        });
        println!("{}", serde_json::to_string_pretty(&value)?);
        return Ok(());
    }

    if outcome.hits.is_empty() {
        println!("no results");
        return Ok(());
    }

    for (index, hit) in outcome.hits.iter().enumerate() {
        let location = if hit.heading.is_empty() {
            hit.path.clone()
        } else {
            format!("{}#{}", hit.path, hit.heading)
        };
        let score = match hit.rerank_score {
            Some(score) => format!("rerank {score:.4} | rrf {:.4}", hit.score),
            None => format!("rrf {:.4}", hit.score),
        };
        println!("{}. [{}] {}", index + 1, score, location);
        if !hit.tags.is_empty() {
            println!(
                "   tags: {}",
                hit.tags
                    .iter()
                    .map(|tag| format!("#{tag}"))
                    .collect::<Vec<_>>()
                    .join(" ")
            );
        }
        println!("   L{}-{}  {}", hit.start_line, hit.end_line, hit.snippet);
    }

    Ok(())
}
