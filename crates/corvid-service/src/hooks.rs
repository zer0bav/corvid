//! Proxy hooks: match & replace, then intercept.

use std::sync::Weak;

use chrono::Utc;
use corvid_core::{Alteration, Source};
use corvid_httpql::{MessageView, ResponseView};
use corvid_proxy::{Hooks, Target, Verdict};
use futures::future::BoxFuture;

use crate::intercept::{Decision, Kind, Pending};
use crate::{scope, tamper, Service, ServiceEvent, Snapshot};

pub struct ServiceHooks(pub Weak<Service>);

impl Hooks for ServiceHooks {
    fn request<'a>(&'a self, target: &'a Target, raw: Vec<u8>) -> BoxFuture<'a, Verdict> {
        Box::pin(async move {
            match self.0.upgrade() {
                Some(svc) => svc.on_request(target, raw).await,
                None => Verdict::Forward(raw, Alteration::None),
            }
        })
    }

    fn response<'a>(
        &'a self,
        target: &'a Target,
        request_id: Option<i64>,
        request: &'a [u8],
        raw: Vec<u8>,
    ) -> BoxFuture<'a, Verdict> {
        Box::pin(async move {
            match self.0.upgrade() {
                Some(svc) => svc.on_response(target, request_id, request, raw).await,
                None => Verdict::Forward(raw, Alteration::None),
            }
        })
    }

    fn websocket_open<'a>(
        &'a self,
        target: &'a Target,
        request_id: Option<i64>,
        request: &'a [u8],
    ) -> BoxFuture<'a, Option<corvid_proxy::ws::Session>> {
        Box::pin(async move {
            match self.0.upgrade() {
                Some(svc) => svc.open_ws_stream(target, request_id, request).await,
                None => None,
            }
        })
    }
}

/// Owned parts of a request needed to build a [`MessageView`].
pub struct Parts {
    pub method: String,
    pub path: String,
    pub query: String,
    pub ext: String,
}

impl Parts {
    pub fn of(raw: &[u8]) -> Parts {
        let head = corvid_core::http::parse_head(raw);
        let method = head
            .as_ref()
            .map(|h| h.method().to_string())
            .unwrap_or_default();
        let target = head
            .as_ref()
            .map(|h| h.target().to_string())
            .unwrap_or_default();
        let target = match target.find("://") {
            Some(i) => target[i + 3..]
                .find('/')
                .map(|j| target[i + 3 + j..].to_string())
                .unwrap_or_else(|| "/".into()),
            None => target,
        };
        let (path, query) = corvid_core::split_target(&target);
        let ext = corvid_core::file_extension(&path);
        Parts {
            method,
            path,
            query,
            ext,
        }
    }

    pub fn view<'a>(
        &'a self,
        target: &'a Target,
        raw: &'a [u8],
        response: Option<ResponseView<'a>>,
    ) -> MessageView<'a> {
        MessageView {
            id: 0,
            method: &self.method,
            host: &target.host,
            port: target.port as i64,
            path: &self.path,
            query: &self.query,
            ext: &self.ext,
            raw,
            tls: target.tls,
            created_at: corvid_httpql::sql::format_date(&Utc::now()),
            response,
        }
    }
}

impl Service {
    /// Apply enabled tamper rules for one direction. Returns the new bytes when anything changed.
    pub fn apply_tamper(
        snap: &Snapshot,
        source: Source,
        target: &Target,
        request: &[u8],
        response: Option<&[u8]>,
    ) -> Option<Vec<u8>> {
        let mut cur: Vec<u8> = response.unwrap_or(request).to_vec();
        let mut changed = false;
        let parts = Parts::of(request);
        for rule in &snap.tamper {
            let applies_dir = if response.is_some() {
                rule.section.is_response()
            } else {
                rule.section.is_request()
            };
            if !applies_dir
                || !(rule.sources.is_empty() || rule.sources.iter().any(|s| s == source.as_str()))
            {
                continue;
            }
            if let Some(cond) = rule.condition.as_deref().filter(|c| !c.trim().is_empty()) {
                let resp_view = response.map(|_| ResponseView {
                    code: corvid_core::http::parse_head(&cur)
                        .map(|h| h.status() as i64)
                        .unwrap_or(0),
                    raw: &cur,
                    roundtrip: 0,
                });
                let req_bytes: &[u8] = if response.is_some() { request } else { &cur };
                let view = parts.view(target, req_bytes, resp_view);
                if !corvid_httpql::eval::matches(cond, &view, &|a| snap.preset(a)).unwrap_or(false)
                {
                    continue;
                }
            }
            match tamper::apply(&cur, rule.section, &rule.operation) {
                Ok(Some(next)) => {
                    cur = next;
                    changed = true;
                }
                Ok(None) => {}
                Err(e) => tracing::debug!(rule = rule.id, error = %e, "tamper rule failed"),
            }
        }
        changed.then_some(cur)
    }

    fn should_hold(
        snap: &Snapshot,
        kind: Kind,
        target: &Target,
        request: &[u8],
        response: Option<&[u8]>,
    ) -> bool {
        if !snap.intercept_running {
            return false;
        }
        let o = &snap.intercept;
        let (enabled, filter) = match kind {
            Kind::Request => (o.request_enabled, &o.request_filter),
            Kind::Response => (o.response_enabled, &o.response_filter),
            Kind::StreamWs => return false,
        };
        if !enabled {
            return false;
        }
        let parts = Parts::of(request);
        if let Some(sc) = o.scope_id.and_then(|id| snap.scopes.get(&id)) {
            if !scope::matches(sc, &target.host, &parts.path) {
                return false;
            }
        }
        match filter.as_deref().filter(|f| !f.trim().is_empty()) {
            Some(f) => {
                let resp_view = response.map(|r| ResponseView {
                    code: corvid_core::http::parse_head(r)
                        .map(|h| h.status() as i64)
                        .unwrap_or(0),
                    raw: r,
                    roundtrip: 0,
                });
                corvid_httpql::eval::matches(f, &parts.view(target, request, resp_view), &|a| {
                    snap.preset(a)
                })
                .unwrap_or(true)
            }
            None => true,
        }
    }

    pub(crate) async fn hold(&self, p: Pending) -> Decision {
        let (id, rx) = self.intercept.push(p);
        self.emit(ServiceEvent::InterceptQueueChanged);
        // Intercept may have been paused between our check and the push, after its
        // `forward_all`: re-check so the message is not held forever.
        if !self.snapshot().await.is_ok_and(|s| s.intercept_running) {
            self.intercept.resolve(id, Decision::Forward(None));
            self.emit(ServiceEvent::InterceptQueueChanged);
        }
        let d = rx.await.unwrap_or(Decision::Forward(None));
        self.intercept.prune();
        d
    }

    pub async fn on_request(&self, target: &Target, raw: Vec<u8>) -> Verdict {
        let Ok(snap) = self.snapshot().await else {
            return Verdict::Forward(raw, Alteration::None);
        };
        let (mut raw, mut alt) =
            match Self::apply_tamper(&snap, Source::Intercept, target, &raw, None) {
                Some(r) => (r, Alteration::Tamper),
                None => (raw, Alteration::None),
            };
        if Self::should_hold(&snap, Kind::Request, target, &raw, None) {
            let p = Pending {
                id: 0,
                kind: Kind::Request,
                target: target.clone(),
                raw: raw.clone(),
                request_raw: None,
                request_id: None,
                ws: None,
                created_at: Utc::now(),
            };
            match self.hold(p).await {
                Decision::Drop => return Verdict::Drop,
                Decision::Forward(Some(edited)) if edited != raw => {
                    raw = edited;
                    alt = Alteration::Manual;
                }
                Decision::Forward(_) => {}
            }
        }
        Verdict::Forward(raw, alt)
    }

    pub async fn on_response(
        &self,
        target: &Target,
        request_id: Option<i64>,
        request: &[u8],
        raw: Vec<u8>,
    ) -> Verdict {
        let Ok(snap) = self.snapshot().await else {
            return Verdict::Forward(raw, Alteration::None);
        };
        let (mut raw, mut alt) =
            match Self::apply_tamper(&snap, Source::Intercept, target, request, Some(&raw)) {
                Some(r) => (r, Alteration::Tamper),
                None => (raw, Alteration::None),
            };
        if Self::should_hold(&snap, Kind::Response, target, request, Some(&raw)) {
            let p = Pending {
                id: 0,
                kind: Kind::Response,
                target: target.clone(),
                raw: raw.clone(),
                request_raw: Some(request.to_vec()),
                request_id,
                ws: None,
                created_at: Utc::now(),
            };
            match self.hold(p).await {
                Decision::Drop => return Verdict::Drop,
                Decision::Forward(Some(edited)) if edited != raw => {
                    raw = edited;
                    alt = Alteration::Manual;
                }
                Decision::Forward(_) => {}
            }
        }
        Verdict::Forward(raw, alt)
    }
}
