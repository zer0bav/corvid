//! Portable project bundles (`.corvid` files).
//!
//! Layout: the magic `CORVIDBUNDLE1\n`, a little-endian `u32` manifest length, the JSON
//! manifest, then the files named in the manifest, concatenated in order. The files are
//! consistent snapshots of the project's `meta.sqlite` and `raw.sqlite`.

use std::io::{Read, Write};
use std::path::Path;

use corvid_store::Project;
use serde::{Deserialize, Serialize};

use crate::{Error, Result, Service};

const MAGIC: &[u8] = b"CORVIDBUNDLE1\n";
const FILES: [&str; 2] = ["meta.sqlite", "raw.sqlite"];
const MAX_MANIFEST: usize = 1 << 20;

#[derive(Debug, Serialize, Deserialize)]
pub struct Manifest {
    pub format: String,
    pub version: u32,
    pub corvid_version: String,
    pub project_name: String,
    pub created_at: String,
    pub files: Vec<BundleFile>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct BundleFile {
    pub name: String,
    pub size: u64,
}

fn io(e: std::io::Error) -> Error {
    Error::Invalid(format!("bundle I/O error: {e}"))
}

/// Write a bundle for `project` to `out`.
pub async fn write_bundle(project: &Project, name: &str, out: &Path) -> Result<()> {
    let tmp = project
        .dir
        .join(format!(".bundle-{}", uuid::Uuid::new_v4()));
    let result = async {
        project.snapshot_to(&tmp).await?;
        let mut files = Vec::new();
        for f in FILES {
            files.push(BundleFile {
                name: f.into(),
                size: std::fs::metadata(tmp.join(f)).map_err(io)?.len(),
            });
        }
        let manifest = Manifest {
            format: "corvid-project".into(),
            version: 1,
            corvid_version: env!("CARGO_PKG_VERSION").into(),
            project_name: name.into(),
            created_at: chrono::Utc::now().to_rfc3339(),
            files,
        };
        let json = serde_json::to_vec(&manifest).map_err(|e| Error::Invalid(e.to_string()))?;
        let mut w = std::io::BufWriter::new(std::fs::File::create(out).map_err(io)?);
        w.write_all(MAGIC).map_err(io)?;
        w.write_all(&(json.len() as u32).to_le_bytes())
            .map_err(io)?;
        w.write_all(&json).map_err(io)?;
        for f in FILES {
            std::io::copy(&mut std::fs::File::open(tmp.join(f)).map_err(io)?, &mut w)
                .map_err(io)?;
        }
        w.flush().map_err(io)?;
        Ok(())
    }
    .await;
    let _ = std::fs::remove_dir_all(&tmp);
    result
}

/// Read a bundle, writing its database files into `dest` and returning the manifest.
pub fn read_bundle(src: &Path, dest: &Path) -> Result<Manifest> {
    let mut r = std::io::BufReader::new(std::fs::File::open(src).map_err(io)?);
    let mut magic = vec![0u8; MAGIC.len()];
    r.read_exact(&mut magic)
        .map_err(|_| Error::Invalid("not a Corvid bundle".into()))?;
    if magic != MAGIC {
        return Err(Error::Invalid("not a Corvid bundle (bad magic)".into()));
    }
    let mut len = [0u8; 4];
    r.read_exact(&mut len).map_err(io)?;
    let len = u32::from_le_bytes(len) as usize;
    if len > MAX_MANIFEST {
        return Err(Error::Invalid("bundle manifest is too large".into()));
    }
    let mut json = vec![0u8; len];
    r.read_exact(&mut json).map_err(io)?;
    let manifest: Manifest = serde_json::from_slice(&json)
        .map_err(|e| Error::Invalid(format!("bad bundle manifest: {e}")))?;
    if manifest.format != "corvid-project" || manifest.version != 1 {
        return Err(Error::Invalid(format!(
            "unsupported bundle {} v{}",
            manifest.format, manifest.version
        )));
    }
    if !FILES
        .iter()
        .all(|f| manifest.files.iter().any(|b| b.name == *f))
    {
        return Err(Error::Invalid("bundle is missing database files".into()));
    }
    std::fs::create_dir_all(dest).map_err(io)?;
    for f in &manifest.files {
        // Only known names: never a path taken from the file.
        if !FILES.contains(&f.name.as_str()) {
            return Err(Error::Invalid(format!(
                "unexpected file {:?} in bundle",
                f.name
            )));
        }
        let mut out = std::fs::File::create(dest.join(&f.name)).map_err(io)?;
        let copied = std::io::copy(&mut (&mut r).take(f.size), &mut out).map_err(io)?;
        if copied != f.size {
            return Err(Error::Invalid("bundle is truncated".into()));
        }
    }
    Ok(manifest)
}

impl Service {
    /// Export a project (the current one when `project_id` is `None`) to a `.corvid` file.
    pub async fn export_project_bundle(&self, project_id: Option<&str>, out: &Path) -> Result<()> {
        let current = self.project().await.ok();
        let id = match (project_id, &current) {
            (Some(id), _) => id.to_string(),
            (None, Some(p)) => p.id.clone(),
            (None, None) => return Err(Error::NoProject),
        };
        let info = self.workspace.project_info(&id).await?;
        match current.filter(|p| p.id == id) {
            Some(p) => write_bundle(&p, &info.name, out).await,
            None => {
                let p =
                    Project::open(&id, &self.workspace.data_dir.join("projects").join(&id)).await?;
                let res = write_bundle(&p, &info.name, out).await;
                p.close().await;
                res
            }
        }
    }

    /// Import a `.corvid` file as a new project (named after the bundle unless `name` is given).
    /// Returns the new project's id and name.
    pub async fn import_project_bundle(
        &self,
        src: &Path,
        name: Option<&str>,
    ) -> Result<(String, String)> {
        // Peek at the manifest first so the name is known before creating the project.
        let staging = self
            .workspace
            .data_dir
            .join(format!(".import-{}", uuid::Uuid::new_v4()));
        let manifest = match read_bundle(src, &staging) {
            Ok(m) => m,
            Err(e) => {
                let _ = std::fs::remove_dir_all(&staging);
                return Err(e);
            }
        };
        let wanted = name
            .map(str::to_string)
            .unwrap_or_else(|| manifest.project_name.clone());
        let existing: Vec<String> = self
            .workspace
            .projects()
            .await?
            .into_iter()
            .map(|p| p.name)
            .collect();
        let mut final_name = wanted.clone();
        if name.is_none() {
            let mut n = 2;
            while existing.contains(&final_name) {
                final_name = format!(
                    "{wanted} (imported{})",
                    if n > 2 {
                        format!(" {n}")
                    } else {
                        String::new()
                    }
                );
                n += 1;
            }
        }
        let info = match self.workspace.create_project(&final_name, false).await {
            Ok(i) => i,
            Err(e) => {
                let _ = std::fs::remove_dir_all(&staging);
                return Err(e.into());
            }
        };
        let dir = self.workspace.data_dir.join("projects").join(&info.id);
        let moved = FILES
            .iter()
            .try_for_each(|f| std::fs::rename(staging.join(f), dir.join(f)));
        let _ = std::fs::remove_dir_all(&staging);
        if let Err(e) = moved {
            let _ = self.workspace.delete_project(&info.id).await;
            return Err(io(e));
        }
        // Opening applies any newer migrations to an older bundle.
        let p = Project::open(&info.id, &dir).await?;
        p.close().await;
        Ok((info.id, info.name))
    }
}
