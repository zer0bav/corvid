use std::path::{Path, PathBuf};
use std::str::FromStr;

use sqlx::sqlite::{
    SqliteConnectOptions, SqliteJournalMode, SqlitePool, SqlitePoolOptions, SqliteSynchronous,
};
use sqlx::Executor;

static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("./migrations/project");

/// An open project: metadata pool with the raw-bytes database attached as `raw`.
#[derive(Clone)]
pub struct Project {
    pub id: String,
    pub dir: PathBuf,
    pub(crate) pool: SqlitePool,
}

impl Project {
    pub async fn open(id: &str, dir: &Path) -> crate::Result<Self> {
        std::fs::create_dir_all(dir)?;
        let meta = dir.join("meta.sqlite");
        let raw = dir.join("raw.sqlite");
        let opts = SqliteConnectOptions::from_str(&format!("sqlite://{}", meta.display()))?
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .synchronous(SqliteSynchronous::Normal)
            .foreign_keys(true)
            .with_regexp();
        let raw_path = raw.display().to_string();
        let pool = SqlitePoolOptions::new()
            .max_connections(8)
            .after_connect(move |conn, _| {
                let raw_path = raw_path.clone();
                Box::pin(async move {
                    sqlx::query("ATTACH DATABASE ? AS raw")
                        .bind(raw_path)
                        .execute(&mut *conn)
                        .await?;
                    conn.execute("PRAGMA raw.journal_mode = WAL").await?;
                    Ok(())
                })
            })
            .connect_with(opts)
            .await?;
        pool.execute(
            "CREATE TABLE IF NOT EXISTS raw.blobs (id INTEGER PRIMARY KEY, data BLOB NOT NULL)",
        )
        .await?;
        MIGRATOR.run(&pool).await?;
        Ok(Project {
            id: id.to_string(),
            dir: dir.to_path_buf(),
            pool,
        })
    }

    pub async fn close(&self) {
        self.pool.close().await;
    }

    pub async fn raw(&self, raw_id: i64) -> crate::Result<Vec<u8>> {
        sqlx::query_scalar("SELECT data FROM raw.blobs WHERE id = ?")
            .bind(raw_id)
            .fetch_optional(&self.pool)
            .await?
            .ok_or(crate::Error::NotFound)
    }
}
