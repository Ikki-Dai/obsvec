use anyhow::Result;
use serde_json::json;

use crate::config::ResolvedConfig;
use crate::db;

pub fn run(cfg: &ResolvedConfig, json_output: bool) -> Result<()> {
    crate::commands::require_db(cfg)?;
    let conn = db::open(&cfg.db)?;
    let stats = db::stats(&conn, &cfg.db)?;
    let model = db::meta_get(&conn, "embedding_model")?.unwrap_or_default();
    let dim = db::meta_get(&conn, "embedding_dim")?.unwrap_or_default();

    if json_output {
        let value = json!({
            "vault": cfg.vault,
            "db": cfg.db,
            "db_bytes": stats.db_bytes,
            "files": stats.files,
            "chunks": stats.chunks,
            "vectors": stats.vectors,
            "tags": stats.tags,
            "links": stats.links,
            "embedding_model": model,
            "embedding_dim": dim,
        });
        println!("{}", serde_json::to_string_pretty(&value)?);
        return Ok(());
    }

    println!("vault:      {}", cfg.vault.display());
    println!(
        "index:      {} ({})",
        cfg.db.display(),
        human_bytes(stats.db_bytes)
    );
    println!("files:      {}", stats.files);
    println!(
        "chunks:     {} ({} with vectors, {} missing)",
        stats.chunks,
        stats.vectors,
        (stats.chunks - stats.vectors).max(0)
    );
    println!("tags:       {}", stats.tags);
    println!("links:      {}", stats.links);
    println!("embedding:  {model} (dim {dim})");
    Ok(())
}

fn human_bytes(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KB", "MB", "GB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    format!("{value:.1} {}", UNITS[unit])
}
