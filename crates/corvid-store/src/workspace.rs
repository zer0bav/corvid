use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::Arc;

use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePool, SqlitePoolOptions};
use sqlx::Row;
use tokio::sync::RwLock;

use crate::{now, Error, Project, Result};

static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("./migrations/global");

#[derive(Debug, Clone)]
pub struct ProjectInfo {
    pub id: String,
    pub name: String,
    pub created_at: String,
    pub updated_at: String,
    pub temporary: bool,
}

/// The data directory: global config plus the currently selected project.
pub struct Workspace {
    pub data_dir: PathBuf,
    pub(crate) pool: SqlitePool,
    current: RwLock<Option<Arc<Project>>>,
}

impl Workspace {
    pub async fn open(data_dir: &Path) -> Result<Self> {
        std::fs::create_dir_all(data_dir.join("projects"))?;
        // Captured traffic, tokens and credentials live here: owner-only access.
        restrict_dir(data_dir)?;
        restrict_dir(&data_dir.join("projects"))?;
        let opts = SqliteConnectOptions::from_str(&format!(
            "sqlite://{}",
            data_dir.join("config.sqlite").display()
        ))?
        .create_if_missing(true)
        .journal_mode(SqliteJournalMode::Wal);
        let pool = SqlitePoolOptions::new()
            .max_connections(4)
            .connect_with(opts)
            .await?;
        MIGRATOR.run(&pool).await?;
        restrict_sqlite_files(data_dir);
        let ws = Workspace {
            data_dir: data_dir.to_path_buf(),
            pool,
            current: RwLock::new(None),
        };
        if let Err(e) = ws.purge_tokens(Self::MAX_STORED_TOKENS).await {
            tracing::warn!(error = %e, "failed to purge old auth tokens");
        }
        Ok(ws)
    }

    fn project_dir(&self, id: &str) -> PathBuf {
        self.data_dir.join("projects").join(id)
    }

    /// Read a global (app-wide) setting.
    pub async fn kv_get(&self, key: &str) -> Result<Option<String>> {
        Ok(
            sqlx::query_scalar("SELECT value FROM settings WHERE key = ?")
                .bind(key)
                .fetch_optional(&self.pool)
                .await?,
        )
    }

    /// Write (or, with `None`, clear) a global setting.
    pub async fn kv_set(&self, key: &str, value: Option<&str>) -> Result<()> {
        match value {
            Some(v) => {
                sqlx::query("INSERT INTO settings (key, value) VALUES (?, ?) ON CONFLICT(key) DO UPDATE SET value = excluded.value")
                    .bind(key)
                    .bind(v)
                    .execute(&self.pool)
                    .await?;
            }
            None => {
                sqlx::query("DELETE FROM settings WHERE key = ?")
                    .bind(key)
                    .execute(&self.pool)
                    .await?;
            }
        }
        Ok(())
    }

    /// Read a global setting as JSON; `None` if unset or unparsable.
    pub async fn kv_json<T: serde::de::DeserializeOwned>(&self, key: &str) -> Result<Option<T>> {
        Ok(self
            .kv_get(key)
            .await?
            .and_then(|s| serde_json::from_str(&s).ok()))
    }

    /// Write a global setting as JSON.
    pub async fn kv_set_json<T: serde::Serialize>(&self, key: &str, value: &T) -> Result<()> {
        self.kv_set(
            key,
            Some(&serde_json::to_string(value).expect("serializes")),
        )
        .await
    }

    pub async fn projects(&self) -> Result<Vec<ProjectInfo>> {
        let rows = sqlx::query(
            "SELECT id, name, created_at, updated_at, temporary FROM projects ORDER BY created_at",
        )
        .fetch_all(&self.pool)
        .await?;
        rows.iter()
            .map(|r| {
                Ok(ProjectInfo {
                    id: r.try_get("id")?,
                    name: r.try_get("name")?,
                    created_at: r.try_get("created_at")?,
                    updated_at: r.try_get("updated_at")?,
                    temporary: r.try_get("temporary")?,
                })
            })
            .collect()
    }

    pub async fn project_info(&self, id: &str) -> Result<ProjectInfo> {
        self.projects()
            .await?
            .into_iter()
            .find(|p| p.id == id)
            .ok_or(Error::NotFound)
    }

    pub async fn create_project(&self, name: &str, temporary: bool) -> Result<ProjectInfo> {
        let id = uuid::Uuid::new_v4().to_string();
        let ts = now();
        sqlx::query("INSERT INTO projects (id, name, created_at, updated_at, temporary) VALUES (?, ?, ?, ?, ?)")
            .bind(&id)
            .bind(name)
            .bind(&ts)
            .bind(&ts)
            .bind(temporary)
            .execute(&self.pool)
            .await
            .map_err(|e| match e {
                sqlx::Error::Database(d) if d.is_unique_violation() => Error::Conflict(format!("project {name:?} already exists")),
                e => Error::Db(e),
            })?;
        std::fs::create_dir_all(self.project_dir(&id))?;
        restrict_dir(&self.project_dir(&id))?;
        self.project_info(&id).await
    }

    pub async fn rename_project(&self, id: &str, name: &str) -> Result<ProjectInfo> {
        let n = sqlx::query("UPDATE projects SET name = ?, updated_at = ? WHERE id = ?")
            .bind(name)
            .bind(now())
            .bind(id)
            .execute(&self.pool)
            .await?
            .rows_affected();
        if n == 0 {
            return Err(Error::NotFound);
        }
        self.project_info(id).await
    }

    pub async fn delete_project(&self, id: &str) -> Result<()> {
        if self.current().await.is_some_and(|p| p.id == id) {
            return Err(Error::Conflict("cannot delete the selected project".into()));
        }
        let n = sqlx::query("DELETE FROM projects WHERE id = ?")
            .bind(id)
            .execute(&self.pool)
            .await?
            .rows_affected();
        if n == 0 {
            return Err(Error::NotFound);
        }
        let dir = self.project_dir(id);
        if dir.exists() {
            std::fs::remove_dir_all(dir)?;
        }
        Ok(())
    }

    pub async fn select_project(&self, id: &str) -> Result<Arc<Project>> {
        self.project_info(id).await?;
        let dir = self.project_dir(id);
        let project = Arc::new(Project::open(id, &dir).await?);
        restrict_sqlite_files(&dir);
        // The previous project is not closed explicitly: in-flight work (proxy hooks,
        // scanner, automate) may still hold it, and its pool closes when the last
        // `Arc` drops.
        let _old = self.current.write().await.replace(project.clone());
        sqlx::query("INSERT INTO settings (key, value) VALUES ('selected_project', ?) ON CONFLICT(key) DO UPDATE SET value = excluded.value")
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(project)
    }

    /// Most auth tokens kept; older ones are dropped by [`Workspace::purge_tokens`].
    pub const MAX_STORED_TOKENS: usize = 1000;

    /// Drop tokens whose access token expired over a month ago (past any sensible
    /// refresh), then the oldest ones beyond `max`.
    pub async fn purge_tokens(&self, max: usize) -> Result<u64> {
        let cutoff =
            corvid_httpql::sql::format_date(&(chrono::Utc::now() - chrono::Duration::days(30)));
        let mut n = sqlx::query("DELETE FROM auth_tokens WHERE expires_at < ?")
            .bind(cutoff)
            .execute(&self.pool)
            .await?
            .rows_affected();
        n += sqlx::query(
            "DELETE FROM auth_tokens WHERE access_token NOT IN (SELECT access_token FROM auth_tokens ORDER BY created_at DESC, rowid DESC LIMIT ?)",
        )
        .bind(i64::try_from(max).unwrap_or(i64::MAX))
        .execute(&self.pool)
        .await?
        .rows_affected();
        Ok(n)
    }

    pub async fn current(&self) -> Option<Arc<Project>> {
        self.current.read().await.clone()
    }

    /// Re-open the last selected project, or create and select a default one.
    pub async fn restore_or_default(&self) -> Result<Arc<Project>> {
        let last: Option<String> =
            sqlx::query_scalar("SELECT value FROM settings WHERE key = 'selected_project'")
                .fetch_optional(&self.pool)
                .await?;
        if let Some(id) = last {
            if self.project_info(&id).await.is_ok() {
                return self.select_project(&id).await;
            }
        }
        let info = match self.projects().await?.into_iter().next() {
            Some(p) => p,
            None => self.create_project("Default", false).await?,
        };
        self.select_project(&info.id).await
    }
}

/// Make a directory accessible to its owner only (unix; no-op elsewhere).
fn restrict_dir(dir: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    #[cfg(not(unix))]
    let _ = dir;
    Ok(())
}

/// Make the SQLite database files in `dir` (and their WAL/SHM side files) owner-only.
fn restrict_sqlite_files(dir: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for e in entries.flatten() {
            let name = e.file_name();
            if name.to_string_lossy().contains(".sqlite")
                && e.file_type().is_ok_and(|t| t.is_file())
            {
                if let Err(err) =
                    std::fs::set_permissions(e.path(), std::fs::Permissions::from_mode(0o600))
                {
                    tracing::warn!(path = %e.path().display(), error = %err, "could not restrict database file permissions");
                }
            }
        }
    }
    #[cfg(not(unix))]
    let _ = dir;
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    #[tokio::test]
    async fn data_dir_and_databases_are_private() {
        let dir = std::env::temp_dir().join(format!("corvid-perm-{}", uuid::Uuid::new_v4()));
        let ws = super::Workspace::open(&dir).await.unwrap();
        let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&dir), 0o700);
        assert_eq!(mode(&dir.join("config.sqlite")), 0o600);
        let p = ws.restore_or_default().await.unwrap();
        let pdir = dir.join("projects").join(&p.id);
        assert_eq!(mode(&pdir), 0o700);
        drop((p, ws));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn tokens_are_capped_and_revocable() {
        let dir = std::env::temp_dir().join(format!("corvid-tok-{}", uuid::Uuid::new_v4()));
        let ws = super::Workspace::open(&dir).await.unwrap();
        let mut last = None;
        for _ in 0..5 {
            last = Some(ws.issue_token("guest").await.unwrap());
        }
        ws.purge_tokens(2).await.unwrap();
        let n: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM auth_tokens")
            .fetch_one(&ws.pool)
            .await
            .unwrap();
        assert_eq!(n, 2);
        let last = last.unwrap();
        assert!(ws.token_valid(&last.access_token).await.unwrap());
        ws.revoke_token(&last.access_token).await.unwrap();
        assert!(!ws.token_valid(&last.access_token).await.unwrap());
        drop(ws);
        std::fs::remove_dir_all(&dir).ok();
    }
}
