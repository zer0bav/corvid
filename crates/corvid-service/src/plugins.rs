//! Plugin packages: install, enable/disable, and uninstall.
//!
//! Corvid is a pure-Rust, clean-room project, so it does not embed a JavaScript
//! engine to execute third-party backend code. Instead it manages plugin *packages*:
//! it parses a package manifest (our own format, see [`PluginManifest`]), records the
//! package and its declared plugins, and tracks their enabled/running lifecycle. This
//! gives the desktop app and the GraphQL API a real, inspectable plugin surface
//! (compatible in shape with the upstream `pluginPackages` query) without running
//! untrusted code.

use corvid_store::{NewPlugin, NewPluginPackage, PluginPackageRow, PluginRow};
use serde::{Deserialize, Serialize};

use crate::{Error, Result, Service, ServiceEvent};

/// One plugin declared inside a package manifest.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ManifestPlugin {
    /// Manifest-local id, unique within the package.
    pub id: String,
    #[serde(default)]
    pub name: Option<String>,
    /// `"backend"` or `"frontend"`.
    pub kind: String,
    /// Backend runtime; defaults to `JAVASCRIPT` for backend plugins.
    #[serde(default)]
    pub runtime: Option<String>,
    /// Frontend entry script.
    #[serde(default)]
    pub entrypoint: Option<String>,
    /// Frontend stylesheet.
    #[serde(default)]
    pub style: Option<String>,
    /// Frontend assets directory.
    #[serde(default)]
    pub assets: Option<String>,
    /// For a frontend plugin, the manifest id of the backend it talks to.
    #[serde(default)]
    pub backend: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ManifestAuthor {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub email: Option<String>,
    #[serde(default)]
    pub url: Option<String>,
}

/// A package manifest. This is Corvid's own format; it mirrors the information the
/// upstream `PluginPackage`/`Plugin` GraphQL types expose.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PluginManifest {
    /// Globally unique package id (reverse-DNS by convention).
    pub id: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    pub version: String,
    #[serde(default)]
    pub author: Option<ManifestAuthor>,
    #[serde(default)]
    pub sponsor: Option<String>,
    #[serde(default)]
    pub plugins: Vec<ManifestPlugin>,
}

impl PluginManifest {
    /// Parse a manifest from JSON and validate it enough to install.
    pub fn parse(json: &str) -> Result<Self> {
        let m: PluginManifest = serde_json::from_str(json)
            .map_err(|e| Error::Invalid(format!("invalid manifest: {e}")))?;
        m.validate()?;
        Ok(m)
    }

    fn validate(&self) -> Result<()> {
        if self.id.trim().is_empty() {
            return Err(Error::Invalid("manifest id is required".into()));
        }
        if self.version.trim().is_empty() {
            return Err(Error::Invalid("manifest version is required".into()));
        }
        let mut seen = std::collections::HashSet::new();
        for p in &self.plugins {
            if p.id.trim().is_empty() {
                return Err(Error::Invalid("every plugin needs an id".into()));
            }
            if !seen.insert(&p.id) {
                return Err(Error::Invalid(format!("duplicate plugin id {:?}", p.id)));
            }
            let kind = p.kind.to_ascii_lowercase();
            if kind != "backend" && kind != "frontend" {
                return Err(Error::Invalid(format!(
                    "plugin {:?} has unknown kind {:?}",
                    p.id, p.kind
                )));
            }
        }
        Ok(())
    }

    fn into_new_package(self, origin: &str) -> NewPluginPackage {
        let (author_name, author_email, author_url) = match self.author {
            Some(a) => (a.name, a.email, a.url),
            None => (None, None, None),
        };
        let plugins = self
            .plugins
            .into_iter()
            .map(|p| {
                let kind = p.kind.to_ascii_lowercase();
                let runtime = if kind == "backend" {
                    Some(p.runtime.unwrap_or_else(|| "JAVASCRIPT".into()))
                } else {
                    None
                };
                NewPlugin {
                    manifest_id: p.id,
                    name: p.name,
                    kind,
                    runtime,
                    entrypoint: p.entrypoint,
                    style: p.style,
                    assets: p.assets,
                    backend_ref: p.backend,
                }
            })
            .collect();
        NewPluginPackage {
            manifest_id: self.id,
            name: self.name,
            description: self.description,
            version: self.version,
            author_name,
            author_email,
            author_url,
            sponsor_url: self.sponsor,
            origin: origin.to_string(),
            plugins,
        }
    }
}

impl Service {
    pub async fn plugin_packages(&self) -> Result<Vec<PluginPackageRow>> {
        Ok(self.workspace.plugin_packages().await?)
    }

    pub async fn package_plugins(&self, package_id: i64) -> Result<Vec<PluginRow>> {
        Ok(self.workspace.package_plugins(package_id).await?)
    }

    pub async fn plugin_package(&self, id: i64) -> Result<Option<PluginPackageRow>> {
        Ok(self.workspace.plugin_package(id).await?)
    }

    /// Install a package from a manifest JSON string. `origin` is `STORE`, `URL` or `FILE`.
    pub async fn install_plugin_package(
        &self,
        manifest_json: &str,
        origin: &str,
    ) -> Result<PluginPackageRow> {
        let manifest = PluginManifest::parse(manifest_json)?;
        let pkg = manifest.into_new_package(origin);
        let row = self.workspace.install_plugin_package(&pkg).await?;
        self.emit(ServiceEvent::PluginsChanged);
        Ok(row)
    }

    pub async fn set_plugin_enabled(&self, id: i64, enabled: bool) -> Result<Option<PluginRow>> {
        let row = self.workspace.set_plugin_enabled(id, enabled).await?;
        if row.is_some() {
            self.emit(ServiceEvent::PluginsChanged);
        }
        Ok(row)
    }

    pub async fn delete_plugin_package(&self, id: i64) -> Result<bool> {
        let removed = self.workspace.delete_plugin_package(id).await?;
        if removed {
            self.emit(ServiceEvent::PluginsChanged);
        }
        Ok(removed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_valid_manifest() {
        let json = r#"{
            "id": "com.example.demo",
            "name": "Demo",
            "version": "1.0.0",
            "author": { "name": "Jane", "email": "jane@example.com" },
            "plugins": [
                { "id": "be", "kind": "backend" },
                { "id": "fe", "kind": "frontend", "entrypoint": "index.js", "backend": "be" }
            ]
        }"#;
        let m = PluginManifest::parse(json).unwrap();
        assert_eq!(m.id, "com.example.demo");
        assert_eq!(m.plugins.len(), 2);
        let pkg = m.into_new_package("FILE");
        assert_eq!(pkg.origin, "FILE");
        let be = pkg.plugins.iter().find(|p| p.manifest_id == "be").unwrap();
        assert_eq!(be.runtime.as_deref(), Some("JAVASCRIPT")); // defaulted
        let fe = pkg.plugins.iter().find(|p| p.manifest_id == "fe").unwrap();
        assert!(fe.runtime.is_none());
        assert_eq!(fe.backend_ref.as_deref(), Some("be"));
    }

    #[test]
    fn rejects_bad_manifests() {
        assert!(PluginManifest::parse("{not json").is_err());
        assert!(PluginManifest::parse(r#"{"id":"","version":"1"}"#).is_err());
        assert!(PluginManifest::parse(r#"{"id":"x","version":""}"#).is_err());
        assert!(PluginManifest::parse(
            r#"{"id":"x","version":"1","plugins":[{"id":"a","kind":"weird"}]}"#
        )
        .is_err());
        assert!(PluginManifest::parse(r#"{"id":"x","version":"1","plugins":[{"id":"a","kind":"backend"},{"id":"a","kind":"frontend"}]}"#).is_err());
    }
}
