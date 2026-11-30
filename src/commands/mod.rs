pub mod config_cmd;
pub mod index;
pub mod init;
pub mod search;
pub mod stats;
pub mod tags;

use anyhow::{bail, Result};

use crate::config::ResolvedConfig;

pub fn require_db(cfg: &ResolvedConfig) -> Result<()> {
    if !cfg.db.exists() {
        bail!(
            "index not found at {}; run `obsvec index` first",
            cfg.db.display()
        );
    }
    Ok(())
}
