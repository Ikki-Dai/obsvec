use anyhow::Result;

use crate::config::ResolvedConfig;

pub fn run(cfg: &ResolvedConfig) -> Result<()> {
    println!("vault:  {}", cfg.vault.display());
    println!("index:  {}", cfg.db.display());
    match &cfg.config_path {
        Some(path) => println!("config: {} (loaded)", path.display()),
        None => println!("config: (defaults; no .obsvec.toml found)"),
    }
    println!();
    print!("{}", toml::to_string_pretty(&cfg.file)?);
    Ok(())
}
