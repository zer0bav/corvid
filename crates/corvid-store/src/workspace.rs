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
        let opts = SqliteConnectOptions::from_str(&format!("sqlite://{}", data_dir.join("config.sqlite").display()))?
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal);
        let pool = SqlitePoolOptions::new().max_connections(4).connect_with(opts).await?;
        MIGRATOR.run(&pool).await?;
        Ok(Workspace { data_dir: data_dir.to_path_buf(), pool, current: RwLock::new(None) })
    }

    fn project_dir(&self, id: &str) -> PathBuf {
        self.data_dir.join("projects").join(id)
    }

    /// Read a global (app-wide) setting.
    pub async fn kv_get(&self, key: &str) -> Result<Option<String>> {
        Ok(sqlx::query_scalar("SELECT value FROM settings WHERE key = ?").bind(key).fetch_optional(&self.pool).await?)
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
                sqlx::query("DELETE FROM settings WHERE key = ?").bind(key).execute(&self.pool).await?;
            }
        }
        Ok(())
    }

    /// Read a global setting as JSON; `None` if unset or unparsable.
    pub async fn kv_json<T: serde::de::DeserializeOwned>(&self, key: &str) -> Result<Option<T>> {
        Ok(self.kv_get(key).await?.and_then(|s| serde_json::from_str(&s).ok()))
    }

    /// Write a global setting as JSON.
    pub async fn kv_set_json<T: serde::Serialize>(&self, key: &str, value: &T) -> Result<()> {
        self.kv_set(key, Some(&serde_json::to_string(value).expect("serializes"))).await
    }

    pub async fn projects(&self) -> Result<Vec<ProjectInfo>> {
        let rows = sqlx::query("SELECT id, name, created_at, updated_at, temporary FROM projects ORDER BY created_at")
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
        self.projects().await?.into_iter().find(|p| p.id == id).ok_or(Error::NotFound)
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
        let n = sqlx::query("DELETE FROM projects WHERE id = ?").bind(id).execute(&self.pool).await?.rows_affected();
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
        let project = Arc::new(Project::open(id, &self.project_dir(id)).await?);
        let old = self.current.write().await.replace(project.clone());
        if let Some(old) = old {
            if old.id != id {
                old.close().await;
            }
        }
        sqlx::query("INSERT INTO settings (key, value) VALUES ('selected_project', ?) ON CONFLICT(key) DO UPDATE SET value = excluded.value")
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(project)
    }

    pub async fn current(&self) -> Option<Arc<Project>> {
        self.current.read().await.clone()
    }

    /// Re-open the last selected project, or create and select a default one.
    pub async fn restore_or_default(&self) -> Result<Arc<Project>> {
        let last: Option<String> = sqlx::query_scalar("SELECT value FROM settings WHERE key = 'selected_project'")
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
