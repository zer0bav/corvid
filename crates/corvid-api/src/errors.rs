//! User-facing error types (returned in payload `error` fields, not GraphQL errors).
//! Union member names must match the upstream schema, hence the shared `UserError` suffix.
#![allow(clippy::enum_variant_names)]

use async_graphql::{Enum, SimpleObject, Union, ID};

#[derive(SimpleObject)]
pub struct OtherUserError {
    pub code: String,
}

#[derive(SimpleObject)]
pub struct NameTakenUserError {
    pub name: String,
    pub code: String,
}

#[derive(SimpleObject)]
pub struct UnknownIdUserError {
    pub id: ID,
    pub code: String,
}

#[derive(Enum, Copy, Clone, PartialEq, Eq)]
pub enum ProjectErrorReason {
    Exporting,
    Deleting,
    NotReady,
    TooRecent,
    InvalidVersion,
}

#[derive(SimpleObject)]
pub struct ProjectUserError {
    pub reason: ProjectErrorReason,
    pub code: String,
}

#[derive(Enum, Copy, Clone, PartialEq, Eq)]
pub enum AuthenticationErrorReason {
    InvalidUser,
    UnknownRequest,
    InvalidRefreshToken,
}

#[derive(SimpleObject)]
pub struct AuthenticationUserError {
    pub reason: AuthenticationErrorReason,
    pub code: String,
}

pub fn other(code: &str) -> OtherUserError {
    OtherUserError {
        code: code.to_string(),
    }
}

pub fn unknown_id(id: impl Into<String>) -> UnknownIdUserError {
    UnknownIdUserError {
        id: ID(id.into()),
        code: "UNKNOWN_ID".into(),
    }
}

#[derive(Union)]
pub enum CreateProjectPayloadError {
    NameTakenUserError(NameTakenUserError),
    OtherUserError(OtherUserError),
}

#[derive(Union)]
pub enum SelectProjectPayloadError {
    UnknownIdUserError(UnknownIdUserError),
    ProjectUserError(ProjectUserError),
    OtherUserError(OtherUserError),
}

#[derive(Union)]
pub enum RenameProjectPayloadError {
    NameTakenUserError(NameTakenUserError),
    UnknownIdUserError(UnknownIdUserError),
    OtherUserError(OtherUserError),
}

#[derive(Union)]
pub enum DeleteProjectPayloadError {
    ProjectUserError(ProjectUserError),
    UnknownIdUserError(UnknownIdUserError),
    OtherUserError(OtherUserError),
}

#[derive(Union)]
pub enum GuestAuthenticationError {
    OtherUserError(OtherUserError),
}

#[derive(Union)]
pub enum RefreshAuthenticationTokenError {
    AuthenticationUserError(AuthenticationUserError),
    OtherUserError(OtherUserError),
}

#[derive(Union)]
pub enum StartAuthenticationFlowError {
    AuthenticationUserError(AuthenticationUserError),
    OtherUserError(OtherUserError),
}
