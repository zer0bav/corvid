//! Consistent on-disk snapshots of a project, used by project bundles.

use std::path::Path;

use crate::{Project, Result};

impl Project {
    /// Write consistent copies of the metadata and raw databases into `dir`
    /// (as `meta.sqlite` and `raw.sqlite`), safe to call while the project is in use.
    pub async fn snapshot_to(&self, dir: &Path) -> Result<()> {
        std::fs::create_dir_all(dir)?;
        let meta = dir.join("meta.sqlite");
        let raw = dir.join("raw.sqlite");
        for f in [&meta, &raw] {
            if f.exists() {
                std::fs::remove_file(f)?;
            }
        }
        // Checkpoint first so the copies include everything written so far.
        sqlx::query("VACUUM INTO ?")
            .bind(meta.display().to_string())
            .execute(&self.pool)
            .await?;
        sqlx::query("VACUUM raw INTO ?")
            .bind(raw.display().to_string())
            .execute(&self.pool)
            .await?;
        Ok(())
    }
}
