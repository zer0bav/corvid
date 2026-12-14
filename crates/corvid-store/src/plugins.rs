//! Installed plugin packages, stored app-globally in the workspace config DB.

use sqlx::Row;

use crate::{now, Error, Result, Workspace};

#[derive(Debug, Clone)]
pub struct PluginPackageRow {
    pub id: i64,
    pub manifest_id: String,
    pub name: Option<String>,
    pub description: Option<String>,
    pub version: String,
    pub author_name: Option<String>,
    pub author_email: Option<String>,
    pub author_url: Option<String>,
    pub sponsor_url: Option<String>,
    pub origin: String,
    pub installed_at: String,
}

#[derive(Debug, Clone)]
pub struct PluginRow {
    pub id: i64,
    pub package_id: i64,
    pub manifest_id: String,
    pub name: Option<String>,
    pub kind: String,
    pub runtime: Option<String>,
    pub entrypoint: Option<String>,
    pub style: Option<String>,
    pub assets: Option<String>,
    pub backend_ref: Option<String>,
    pub enabled: bool,
    pub running: bool,
    pub error: Option<String>,
}

/// A package plus a plugin to install under it (one row each in `install_plugin_package`).
#[derive(Debug, Clone)]
pub struct NewPluginPackage {
    pub manifest_id: String,
    pub name: Option<String>,
    pub description: Option<String>,
    pub version: String,
    pub author_name: Option<String>,
    pub author_email: Option<String>,
    pub author_url: Option<String>,
    pub sponsor_url: Option<String>,
    pub origin: String,
    pub plugins: Vec<NewPlugin>,
}

#[derive(Debug, Clone)]
pub struct NewPlugin {
    pub manifest_id: String,
    pub name: Option<String>,
    pub kind: String,
    pub runtime: Option<String>,
    pub entrypoint: Option<String>,
    pub style: Option<String>,
    pub assets: Option<String>,
    pub backend_ref: Option<String>,
}

fn package_from_row(r: &sqlx::sqlite::SqliteRow) -> PluginPackageRow {
    PluginPackageRow {
        id: r.get("id"),
        manifest_id: r.get("manifest_id"),
        name: r.get("name"),
        description: r.get("description"),
        version: r.get("version"),
        author_name: r.get("author_name"),
        author_email: r.get("author_email"),
        author_url: r.get("author_url"),
        sponsor_url: r.get("sponsor_url"),
        origin: r.get("origin"),
        installed_at: r.get("installed_at"),
    }
}

fn plugin_from_row(r: &sqlx::sqlite::SqliteRow) -> PluginRow {
    PluginRow {
        id: r.get("id"),
        package_id: r.get("package_id"),
        manifest_id: r.get("manifest_id"),
        name: r.get("name"),
        kind: r.get("kind"),
        runtime: r.get("runtime"),
        entrypoint: r.get("entrypoint"),
        style: r.get("style"),
        assets: r.get("assets"),
        backend_ref: r.get("backend_ref"),
        enabled: r.get::<i64, _>("enabled") != 0,
        running: r.get::<i64, _>("running") != 0,
        error: r.get("error"),
    }
}

impl Workspace {
    pub async fn plugin_packages(&self) -> Result<Vec<PluginPackageRow>> {
        let rows = sqlx::query("SELECT * FROM plugin_packages ORDER BY installed_at, id")
            .fetch_all(&self.pool)
            .await?;
        Ok(rows.iter().map(package_from_row).collect())
    }

    pub async fn plugin_package(&self, id: i64) -> Result<Option<PluginPackageRow>> {
        let row = sqlx::query("SELECT * FROM plugin_packages WHERE id = ?")
            .bind(id)
            .fetch_optional(&self.pool)
            .await?;
        Ok(row.as_ref().map(package_from_row))
    }

    pub async fn package_plugins(&self, package_id: i64) -> Result<Vec<PluginRow>> {
        let rows = sqlx::query("SELECT * FROM plugins WHERE package_id = ? ORDER BY id")
            .bind(package_id)
            .fetch_all(&self.pool)
            .await?;
        Ok(rows.iter().map(plugin_from_row).collect())
    }

    pub async fn plugin(&self, id: i64) -> Result<Option<PluginRow>> {
        let row = sqlx::query("SELECT * FROM plugins WHERE id = ?")
            .bind(id)
            .fetch_optional(&self.pool)
            .await?;
        Ok(row.as_ref().map(plugin_from_row))
    }

    /// Install a package and its plugins atomically. Fails if the manifest id is already installed.
    pub async fn install_plugin_package(&self, pkg: &NewPluginPackage) -> Result<PluginPackageRow> {
        let mut tx = self.pool.begin().await?;
        let exists: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM plugin_packages WHERE manifest_id = ?")
                .bind(&pkg.manifest_id)
                .fetch_one(&mut *tx)
                .await?;
        if exists > 0 {
            return Err(Error::Conflict("plugin package already installed".into()));
        }
        let ts = now();
        let id: i64 = sqlx::query_scalar(
            "INSERT INTO plugin_packages (manifest_id, name, description, version, author_name, author_email, author_url, sponsor_url, origin, installed_at) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?) RETURNING id",
        )
        .bind(&pkg.manifest_id)
        .bind(&pkg.name)
        .bind(&pkg.description)
        .bind(&pkg.version)
        .bind(&pkg.author_name)
        .bind(&pkg.author_email)
        .bind(&pkg.author_url)
        .bind(&pkg.sponsor_url)
        .bind(&pkg.origin)
        .bind(&ts)
        .fetch_one(&mut *tx)
        .await?;
        for p in &pkg.plugins {
            sqlx::query(
                "INSERT INTO plugins (package_id, manifest_id, name, kind, runtime, entrypoint, style, assets, backend_ref, enabled, running) \
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, 1, 0)",
            )
            .bind(id)
            .bind(&p.manifest_id)
            .bind(&p.name)
            .bind(&p.kind)
            .bind(&p.runtime)
            .bind(&p.entrypoint)
            .bind(&p.style)
            .bind(&p.assets)
            .bind(&p.backend_ref)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        self.plugin_package(id).await?.ok_or(Error::NotFound)
    }

    /// Toggle one plugin on/off; backend plugins also start/stop (`running` tracks state).
    pub async fn set_plugin_enabled(&self, id: i64, enabled: bool) -> Result<Option<PluginRow>> {
        let running = if enabled { 1 } else { 0 };
        let n = sqlx::query("UPDATE plugins SET enabled = ?, running = (CASE WHEN kind = 'backend' THEN ? ELSE running END) WHERE id = ?")
            .bind(if enabled { 1 } else { 0 })
            .bind(running)
            .bind(id)
            .execute(&self.pool)
            .await?
            .rows_affected();
        if n == 0 {
            return Ok(None);
        }
        self.plugin(id).await
    }

    /// Uninstall a package (and its plugins, via ON DELETE CASCADE). Returns true if it existed.
    pub async fn delete_plugin_package(&self, id: i64) -> Result<bool> {
        let n = sqlx::query("DELETE FROM plugin_packages WHERE id = ?")
            .bind(id)
            .execute(&self.pool)
            .await?
            .rows_affected();
        Ok(n > 0)
    }
}
