//! Sitemap: a host → directory → request tree computed from history.

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use serde::{Deserialize, Serialize};

use crate::{scope, Error, Result, Service};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryKind {
    Domain,
    Directory,
    Request,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct Key {
    h: String,
    p: i64,
    t: bool,
    /// "" for the domain, else "/a/b".
    #[serde(default)]
    path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    m: Option<String>,
}

impl Key {
    fn encode(&self) -> String {
        URL_SAFE_NO_PAD.encode(serde_json::to_vec(self).expect("key serializes"))
    }
    fn decode(s: &str) -> Option<Key> {
        serde_json::from_slice(&URL_SAFE_NO_PAD.decode(s).ok()?).ok()
    }
}

#[derive(Debug, Clone)]
pub struct Entry {
    pub id: String,
    pub parent_id: Option<String>,
    pub label: String,
    pub kind: EntryKind,
    pub has_descendants: bool,
    pub host: String,
    pub port: i64,
    pub is_tls: bool,
    pub path: String,
    /// Latest request at this exact path (request entries).
    pub request_id: Option<i64>,
    pub method: Option<String>,
    pub status: Option<i64>,
    pub count: i64,
}

fn domain_label(host: &str, port: i64, tls: bool) -> String {
    let default = if tls { 443 } else { 80 };
    if port == default {
        host.to_string()
    } else {
        format!("{host}:{port}")
    }
}

impl Service {
    pub async fn sitemap_roots(&self, scope_id: Option<i64>) -> Result<Vec<Entry>> {
        let p = self.project().await?;
        let scope = match scope_id {
            Some(id) => Some(
                p.doc::<crate::Scope>(id)
                    .await?
                    .ok_or_else(|| Error::UnknownId(id.to_string()))?
                    .data,
            ),
            None => None,
        };
        Ok(p.sitemap_hosts()
            .await?
            .into_iter()
            .filter(|h| {
                scope
                    .as_ref()
                    .is_none_or(|s| scope::matches(s, &h.host, "/"))
            })
            .map(|h| {
                let key = Key {
                    h: h.host.clone(),
                    p: h.port,
                    t: h.is_tls,
                    path: String::new(),
                    m: None,
                };
                Entry {
                    id: key.encode(),
                    parent_id: None,
                    label: domain_label(&h.host, h.port, h.is_tls),
                    kind: EntryKind::Domain,
                    has_descendants: h.count > 0,
                    host: h.host,
                    port: h.port,
                    is_tls: h.is_tls,
                    path: String::new(),
                    request_id: None,
                    method: None,
                    status: None,
                    count: h.count,
                }
            })
            .collect())
    }

    pub async fn sitemap_entry(&self, id: &str) -> Result<Option<Entry>> {
        let Some(key) = Key::decode(id) else {
            return Ok(None);
        };
        if key.path.is_empty() {
            return Ok(self
                .sitemap_roots(None)
                .await?
                .into_iter()
                .find(|e| e.id == id));
        }
        let parent = parent_key(&key);
        Ok(self
            .sitemap_children(&parent.encode(), false)
            .await?
            .into_iter()
            .find(|e| e.id == id))
    }

    /// Children of an entry; with `all`, every descendant.
    pub async fn sitemap_children(&self, parent_id: &str, all: bool) -> Result<Vec<Entry>> {
        let key = Key::decode(parent_id).ok_or_else(|| Error::UnknownId(parent_id.into()))?;
        if key.m.is_some() {
            return Ok(Vec::new());
        }
        let p = self.project().await?;
        let paths = p.sitemap_paths(&key.h, key.p, key.t).await?;
        let mut out = Vec::new();
        collect(&key, &paths, all, &mut out);
        Ok(out)
    }
}

fn parent_key(k: &Key) -> Key {
    let path = if k.m.is_some() {
        k.path
            .rsplit_once('/')
            .map(|(a, _)| a.to_string())
            .unwrap_or_default()
    } else {
        k.path
            .rsplit_once('/')
            .map(|(a, _)| a.to_string())
            .unwrap_or_default()
    };
    Key {
        h: k.h.clone(),
        p: k.p,
        t: k.t,
        path,
        m: None,
    }
}

fn collect(parent: &Key, paths: &[corvid_store::SitemapPath], all: bool, out: &mut Vec<Entry>) {
    let prefix = format!("{}/", parent.path);
    let mut dirs: Vec<String> = Vec::new();
    for sp in paths {
        let Some(rest) = sp.path.strip_prefix(&prefix) else {
            continue;
        };
        let (seg, deeper) = match rest.split_once('/') {
            Some((s, _)) => (s, true),
            None => (rest, false),
        };
        let child_path = format!("{}/{}", parent.path, seg);
        if deeper {
            if !dirs.contains(&child_path) {
                dirs.push(child_path);
            }
        } else {
            let key = Key {
                h: parent.h.clone(),
                p: parent.p,
                t: parent.t,
                path: child_path.clone(),
                m: Some(sp.method.clone()),
            };
            out.push(Entry {
                id: key.encode(),
                parent_id: Some(parent.encode()),
                label: if seg.is_empty() {
                    "/".into()
                } else {
                    seg.to_string()
                },
                kind: EntryKind::Request,
                has_descendants: false,
                host: parent.h.clone(),
                port: parent.p,
                is_tls: parent.t,
                path: sp.path.clone(),
                request_id: Some(sp.latest_id),
                method: Some(sp.method.clone()),
                status: sp.status,
                count: sp.count,
            });
        }
    }
    for d in dirs {
        let key = Key {
            h: parent.h.clone(),
            p: parent.p,
            t: parent.t,
            path: d.clone(),
            m: None,
        };
        let count = paths
            .iter()
            .filter(|sp| sp.path.starts_with(&format!("{d}/")))
            .map(|sp| sp.count)
            .sum();
        out.push(Entry {
            id: key.encode(),
            parent_id: Some(parent.encode()),
            label: d.rsplit('/').next().unwrap_or("").to_string(),
            kind: EntryKind::Directory,
            has_descendants: true,
            host: parent.h.clone(),
            port: parent.p,
            is_tls: parent.t,
            path: d.clone(),
            request_id: None,
            method: None,
            status: None,
            count,
        });
        if all {
            collect(&key, paths, true, out);
        }
    }
    out.sort_by(|a, b| {
        (a.kind != EntryKind::Directory, &a.label)
            .cmp(&(b.kind != EntryKind::Directory, &b.label))
            .then(a.path.cmp(&b.path))
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sp(path: &str, id: i64) -> corvid_store::SitemapPath {
        corvid_store::SitemapPath {
            path: path.into(),
            method: "GET".into(),
            latest_id: id,
            count: 1,
            status: Some(200),
        }
    }

    #[test]
    fn tree() {
        let paths = vec![sp("/", 1), sp("/a/b/c.js", 2), sp("/a/x", 3), sp("/z", 4)];
        let root = Key {
            h: "h".into(),
            p: 443,
            t: true,
            path: String::new(),
            m: None,
        };
        let mut out = Vec::new();
        collect(&root, &paths, false, &mut out);
        let labels: Vec<_> = out.iter().map(|e| (e.label.as_str(), e.kind)).collect();
        assert_eq!(
            labels,
            vec![
                ("a", EntryKind::Directory),
                ("/", EntryKind::Request),
                ("z", EntryKind::Request)
            ]
        );
        let a = out.iter().find(|e| e.label == "a").unwrap();
        let mut kids = Vec::new();
        collect(&Key::decode(&a.id).unwrap(), &paths, true, &mut kids);
        assert_eq!(kids.len(), 3); // b (dir), x, c.js
        assert_eq!(
            parent_key(&Key::decode(&kids.iter().find(|k| k.label == "c.js").unwrap().id).unwrap())
                .path,
            "/a/b"
        );
    }
}
