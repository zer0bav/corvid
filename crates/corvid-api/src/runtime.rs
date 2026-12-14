use async_graphql::{Context, Object, SimpleObject};

use crate::scalars::Uri;
use crate::state::state;

#[derive(SimpleObject)]
pub struct Certificate {
    /// PEM-encoded CA certificate.
    pub pem: String,
}

#[derive(SimpleObject)]
pub struct Runtime {
    pub version: String,
    pub platform: String,
    pub logs: Uri,
    pub certificate: Certificate,
}

#[derive(Default)]
pub struct RuntimeQuery;

#[Object]
impl RuntimeQuery {
    async fn runtime(&self, ctx: &Context<'_>) -> Runtime {
        let st = state(ctx);
        let platform = match std::env::consts::OS {
            "macos" => "macos",
            "windows" => "windows",
            _ => "linux",
        };
        Runtime {
            version: st.version.clone(),
            platform: platform.into(),
            logs: Uri("/api/logs".into()),
            certificate: Certificate {
                pem: st.proxy.ca.cert_pem().to_string(),
            },
        }
    }
}
