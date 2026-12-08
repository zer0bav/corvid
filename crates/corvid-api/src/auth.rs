//! Local token authentication.
//!
//! Every root field requires a valid `Authorization: Bearer <token>` except the ones that
//! obtain a token. Tokens come from `loginAsGuest` (local instance only) and are persisted.

use std::sync::Arc;

use async_graphql::extensions::{Extension, ExtensionContext, ExtensionFactory, NextResolve, ResolveInfo};
use async_graphql::{Context, Enum, ErrorExtensions, Object, Result, ServerResult, SimpleObject, Value};

use crate::errors::*;
use crate::scalars::{DateTime, Token, Url};
use crate::state::state;

/// Whether the current request carries a valid token. Inserted per request.
#[derive(Clone, Copy)]
pub struct Authed(pub bool);

const PUBLIC_FIELDS: &[&str] = &["loginAsGuest", "refreshAuthenticationToken", "startAuthenticationFlow", "__schema", "__type", "__typename"];

pub struct AuthGuard;

impl ExtensionFactory for AuthGuard {
    fn create(&self) -> Arc<dyn Extension> {
        Arc::new(AuthGuardExt)
    }
}

struct AuthGuardExt;

#[async_trait::async_trait]
impl Extension for AuthGuardExt {
    async fn resolve(&self, ctx: &ExtensionContext<'_>, info: ResolveInfo<'_>, next: NextResolve<'_>) -> ServerResult<Option<Value>> {
        let is_root = info.path_node.parent.is_none();
        if is_root && !PUBLIC_FIELDS.contains(&info.name) {
            let ok = ctx.data_opt::<Authed>().is_some_and(|a| a.0);
            if !ok {
                let err = async_graphql::Error::new("Operation error").extend_with(|_, e| {
                    e.set("CAIDO", async_graphql::value!({ "reason": "INVALID_TOKEN", "code": "AUTHORIZATION" }))
                });
                return Err(err.into_server_error(info.field.name.pos));
            }
        }
        next.run(ctx, info).await
    }
}


#[derive(Enum, Copy, Clone, PartialEq, Eq)]
pub enum AuthenticationScope {
    Assistant,
    Offline,
    ProfileRead,
}

#[derive(SimpleObject)]
pub struct AuthenticationToken {
    pub access_token: Token,
    pub refresh_token: Option<Token>,
    pub expires_at: DateTime,
    pub scopes: Vec<AuthenticationScope>,
}

impl From<corvid_store::Token> for AuthenticationToken {
    fn from(t: corvid_store::Token) -> Self {
        AuthenticationToken {
            access_token: Token(t.access_token),
            refresh_token: Some(Token(t.refresh_token)),
            expires_at: DateTime(t.expires_at),
            scopes: vec![AuthenticationScope::ProfileRead, AuthenticationScope::Offline],
        }
    }
}

#[derive(SimpleObject)]
pub struct GuestAuthenticationPayload {
    pub token: Option<AuthenticationToken>,
    pub error: Option<GuestAuthenticationError>,
}

#[derive(SimpleObject)]
pub struct RefreshAuthenticationTokenPayload {
    pub token: Option<AuthenticationToken>,
    pub error: Option<RefreshAuthenticationTokenError>,
}

#[derive(SimpleObject)]
pub struct AuthenticationRequest {
    pub id: async_graphql::ID,
    pub expires_at: DateTime,
    pub user_code: String,
    pub verification_url: Url,
}

#[derive(SimpleObject)]
pub struct StartAuthenticationFlowPayload {
    pub request: Option<AuthenticationRequest>,
    pub error: Option<StartAuthenticationFlowError>,
}

#[derive(Default)]
pub struct AuthMutation;

#[Object]
impl AuthMutation {
    async fn login_as_guest(&self, ctx: &Context<'_>) -> Result<GuestAuthenticationPayload> {
        let t = state(ctx).workspace.issue_token("guest").await.map_err(crate::state::db)?;
        Ok(GuestAuthenticationPayload { token: Some(t.into()), error: None })
    }

    async fn refresh_authentication_token(&self, ctx: &Context<'_>, refresh_token: Token) -> Result<RefreshAuthenticationTokenPayload> {
        match state(ctx).workspace.refresh_token(&refresh_token.0).await {
            Ok(t) => Ok(RefreshAuthenticationTokenPayload { token: Some(t.into()), error: None }),
            Err(corvid_store::Error::NotFound) => Ok(RefreshAuthenticationTokenPayload {
                token: None,
                error: Some(RefreshAuthenticationTokenError::AuthenticationUserError(AuthenticationUserError {
                    reason: AuthenticationErrorReason::InvalidRefreshToken,
                    code: "AUTHENTICATION".into(),
                })),
            }),
            Err(e) => Err(crate::state::db(e)),
        }
    }

    /// Cloud accounts do not exist in Corvid; use `loginAsGuest`.
    async fn start_authentication_flow(&self) -> StartAuthenticationFlowPayload {
        StartAuthenticationFlowPayload { request: None, error: Some(StartAuthenticationFlowError::OtherUserError(other("UNSUPPORTED"))) }
    }

    async fn logout(&self) -> bool {
        true
    }
}

/// Payload for the `createdAuthenticationToken` subscription.
#[derive(SimpleObject)]
pub struct CreatedAuthenticationTokenPayload {
    pub token: Option<AuthenticationToken>,
    pub error: Option<GuestAuthenticationError>,
}

/// Authentication-flow subscription. Corvid has no device flow, so this stream
/// stays open and yields nothing (clients use `loginAsGuest`).
#[derive(Default)]
pub struct AuthSubscription;

#[async_graphql::Subscription]
impl AuthSubscription {
    async fn created_authentication_token(
        &self,
        _request_id: async_graphql::ID,
    ) -> impl futures::Stream<Item = CreatedAuthenticationTokenPayload> {
        futures::stream::pending()
    }
}
