//! Intercepting HTTP(S) proxy.
//!
//! One listener serves both the proxy and the API: `CONNECT` and absolute-form requests are
//! proxied, anything else is handed to the [`ApiHandler`]. HTTP/1.x is parsed by our own
//! byte-exact reader ([`h1`]) so that stored requests are exactly what was sent.

pub mod ca;
pub mod h1;
mod h2x;
mod io;
mod server;
pub mod upstream;
pub mod ws;

pub use ca::CertificateAuthority;
pub use io::{BoxIo, Io, Rewind};
pub use server::{ApiHandler, Event, Hooks, Proxy, ProxyConfig, TransparentConfig, Verdict};
pub use upstream::{set_dns_overrides, DnsRule, ProxyKind, ProxyRoute, Target, Upstream};
pub use ws::{
    Direction, Injection as WsInjection, Interceptor as WsInterceptor, Message as WsMessage,
    Session as WsSession, Sink as WsSink, Verdict as WsVerdict,
};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("tls: {0}")]
    Tls(#[from] rustls::Error),
    #[error("certificate: {0}")]
    Cert(#[from] rcgen::Error),
    #[error("malformed HTTP: {0}")]
    Http(String),
    #[error("message too large")]
    TooLarge,
    #[error("store: {0}")]
    Store(#[from] corvid_store::Error),
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

/// The TLS crypto provider used for both sides of the MITM.
///
/// `ring` avoids the cmake/NASM build dependency of aws-lc-rs. It lacks post-quantum key
/// exchange, which does not matter for an intercepting proxy.
#[allow(deprecated)]
pub fn crypto_provider() -> std::sync::Arc<rustls::crypto::CryptoProvider> {
    std::sync::Arc::new(rustls::crypto::ring::default_provider())
}
