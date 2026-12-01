use anyhow::Result;

use crate::config::ResolvedConfig;

/// Placeholder printed instead of the real key.
const MASKED_KEY: &str = "***";

pub fn run(cfg: &ResolvedConfig) -> Result<()> {
    println!("vault:  {}", cfg.vault.display());
    println!("index:  {}", cfg.db.display());
    match &cfg.config_path {
        Some(path) => println!("config: {} (loaded)", path.display()),
        None => println!("config: (defaults; no .obsvec.toml found)"),
    }
    println!();
    // The API keys must not end up in logs, terminal history or CI output.
    let mut file = cfg.file.clone();
    if !file.embedding.api_key.is_empty() {
        file.embedding.api_key = MASKED_KEY.to_string();
    }
    if !file.rerank.api_key.is_empty() {
        file.rerank.api_key = MASKED_KEY.to_string();
    }
    print!("{}", toml::to_string_pretty(&file)?);
    Ok(())
}
