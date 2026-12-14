use std::sync::Arc;

use async_graphql::{Context, ErrorExtensions, Result};
use corvid_proxy::Proxy;
use corvid_service::Service;
use corvid_store::{Project, Workspace};

pub struct ApiState {
    pub workspace: Arc<Workspace>,
    pub proxy: Arc<Proxy>,
    pub service: Arc<Service>,
    pub version: String,
}

pub fn service<'a>(ctx: &Context<'a>) -> &'a Arc<Service> {
    &state(ctx).service
}

/// Map a service error to a GraphQL error (used where there is no typed payload).
pub fn svc(e: corvid_service::Error) -> async_graphql::Error {
    use corvid_service::Error as E;
    match e {
        E::Httpql(_) => async_graphql::Error::new("Invalid HTTPQL query"),
        E::NoProject => async_graphql::Error::new("No project selected").extend_with(|_, ex| {
            ex.set(
                "CAIDO",
                async_graphql::value!({ "code": "PROJECT", "reason": "NOT_SELECTED" }),
            )
        }),
        E::UnknownId(id) => async_graphql::Error::new(format!("Unknown id {id}")),
        E::Store(e) => db(e),
        e => async_graphql::Error::new(e.to_string()),
    }
}

pub fn state<'a>(ctx: &Context<'a>) -> &'a ApiState {
    ctx.data_unchecked::<Arc<ApiState>>()
}

pub async fn project(ctx: &Context<'_>) -> Result<Arc<Project>> {
    state(ctx).workspace.current().await.ok_or_else(|| {
        async_graphql::Error::new("No project selected").extend_with(|_, e| {
            e.set(
                "CAIDO",
                async_graphql::value!({ "code": "PROJECT", "reason": "NOT_SELECTED" }),
            )
        })
    })
}

/// Map store errors to GraphQL errors.
pub fn db(e: corvid_store::Error) -> async_graphql::Error {
    match e {
        corvid_store::Error::Httpql(_) => async_graphql::Error::new("Invalid HTTPQL query"),
        corvid_store::Error::Cursor => async_graphql::Error::new("Invalid cursor"),
        e => {
            tracing::warn!(error = %e, "store error");
            async_graphql::Error::new("Internal error")
        }
    }
}

/// HTTPQL preset resolver. Presets are not persisted yet (M3), so none resolve.
pub fn presets(_name: &str) -> Option<String> {
    None
}
