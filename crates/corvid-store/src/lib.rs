//! Persistent storage: a global config database plus one directory per project.
//!
//! ```text
//! <data>/config.sqlite
//! <data>/projects/<uuid>/meta.sqlite   indexed metadata
//! <data>/projects/<uuid>/raw.sqlite    raw request/response bytes (attached as `raw`)
//! ```

mod ai;
mod bundle;
mod cursor;
mod docs;
mod files;
mod findings;
mod oob;
mod plugins;
mod project;
mod requests;
mod sitemap;
mod stats;
mod tokens;
mod upstream;
mod workspace;
mod ws;

pub use ai::{AiConversationRow, AiMessageRow, AiUsageRow};
pub use cursor::Cursor;
pub use docs::{Doc, Stored};
pub use files::HostedFileRow;
pub use findings::{FindingArgs, FindingOrder, FindingRow, NewFinding};
pub use oob::{NewOobInteraction, OobInteractionRow};
pub use plugins::{NewPlugin, NewPluginPackage, PluginPackageRow, PluginRow};
pub use project::Project;
pub use requests::{Page, PageArgs, RequestRow, ResponseRow};
pub use sitemap::{SitemapHost, SitemapPath};
pub use stats::{RequestStats, SlowRequest, TIMELINE_BUCKETS};
pub use tokens::Token;
pub use upstream::{NewUpstreamProxy, UpstreamProxyRow};
pub use workspace::{ProjectInfo, Workspace};
pub use ws::{NewStream, NewStreamMessage, StreamMessageRow, StreamRow};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("database error: {0}")]
    Db(#[from] sqlx::Error),
    #[error("migration error: {0}")]
    Migrate(#[from] sqlx::migrate::MigrateError),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("invalid HTTPQL query: {0}")]
    Httpql(#[from] corvid_httpql::Error),
    #[error("invalid cursor")]
    Cursor,
    #[error("not found")]
    NotFound,
    #[error("{0}")]
    Conflict(String),
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

pub(crate) fn now() -> String {
    corvid_httpql::sql::format_date(&chrono::Utc::now())
}
