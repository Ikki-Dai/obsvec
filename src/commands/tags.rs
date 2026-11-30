use anyhow::Result;
use serde_json::json;

use crate::config::ResolvedConfig;
use crate::db;

pub fn run(cfg: &ResolvedConfig, limit: usize, json_output: bool) -> Result<()> {
    crate::commands::require_db(cfg)?;
    let conn = db::open(&cfg.db)?;
    let tags = db::tag_counts(&conn, limit)?;

    if json_output {
        let values: Vec<serde_json::Value> = tags
            .iter()
            .map(|(tag, count)| json!({ "tag": tag, "count": count }))
            .collect();
        println!("{}", serde_json::to_string_pretty(&values)?);
        return Ok(());
    }

    if tags.is_empty() {
        println!("no tags indexed");
        return Ok(());
    }
    for (tag, count) in tags {
        println!("{count:>5}  #{tag}");
    }
    Ok(())
}
