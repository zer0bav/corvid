use async_graphql::{Context, Enum, InputObject, Object, Result, SimpleObject, ID};
use corvid_store::ProjectInfo;

use crate::errors::*;
use crate::scalars::DateTime;
use crate::state::{db, state};

#[derive(Enum, Copy, Clone, PartialEq, Eq)]
pub enum ProjectStatus {
    Ready,
    Restoring,
    Error,
}

pub struct Project {
    info: ProjectInfo,
    path: String,
    size: u64,
    version: String,
}

#[Object]
impl Project {
    async fn id(&self) -> ID {
        ID(self.info.id.clone())
    }
    async fn name(&self) -> &str {
        &self.info.name
    }
    async fn version(&self) -> &str {
        &self.version
    }
    async fn temporary(&self) -> bool {
        self.info.temporary
    }
    async fn created_at(&self) -> DateTime {
        DateTime(self.info.created_at.clone())
    }
    async fn updated_at(&self) -> DateTime {
        DateTime(self.info.updated_at.clone())
    }
    async fn path(&self) -> &str {
        &self.path
    }
    async fn status(&self) -> ProjectStatus {
        ProjectStatus::Ready
    }
    /// Size in bytes (saturates at the GraphQL Int maximum).
    async fn size(&self) -> i32 {
        self.size.min(i32::MAX as u64) as i32
    }
    async fn read_only(&self) -> bool {
        false
    }
}

async fn to_gql(ctx: &Context<'_>, info: ProjectInfo) -> Project {
    let st = state(ctx);
    let dir = st.workspace.data_dir.join("projects").join(&info.id);
    let size = match st.workspace.current().await {
        Some(p) if p.id == info.id => p.size(),
        _ => std::fs::read_dir(&dir)
            .map(|d| {
                d.flatten()
                    .filter_map(|e| e.metadata().ok())
                    .map(|m| m.len())
                    .sum()
            })
            .unwrap_or(0),
    };
    Project {
        path: dir.display().to_string(),
        size,
        version: st.version.clone(),
        info,
    }
}

#[derive(SimpleObject)]
pub struct CurrentProject {
    pub project: Project,
    pub read_only: bool,
}

async fn current(ctx: &Context<'_>) -> Result<Option<CurrentProject>> {
    let st = state(ctx);
    let Some(p) = st.workspace.current().await else {
        return Ok(None);
    };
    let info = st.workspace.project_info(&p.id).await.map_err(db)?;
    Ok(Some(CurrentProject {
        project: to_gql(ctx, info).await,
        read_only: false,
    }))
}

#[derive(Default)]
pub struct ProjectsQuery;

#[Object]
impl ProjectsQuery {
    async fn projects(&self, ctx: &Context<'_>) -> Result<Vec<Project>> {
        let mut out = Vec::new();
        for info in state(ctx).workspace.projects().await.map_err(db)? {
            out.push(to_gql(ctx, info).await);
        }
        Ok(out)
    }

    async fn current_project(&self, ctx: &Context<'_>) -> Result<Option<CurrentProject>> {
        current(ctx).await
    }
}

#[derive(InputObject)]
pub struct CreateProjectInput {
    pub name: String,
    pub temporary: bool,
}

#[derive(SimpleObject)]
pub struct CreateProjectPayload {
    pub project: Option<Project>,
    pub error: Option<CreateProjectPayloadError>,
}

#[derive(SimpleObject)]
pub struct SelectProjectPayload {
    pub current_project: Option<CurrentProject>,
    pub error: Option<SelectProjectPayloadError>,
}

#[derive(SimpleObject)]
pub struct RenameProjectPayload {
    pub project: Option<Project>,
    pub error: Option<RenameProjectPayloadError>,
}

#[derive(SimpleObject)]
pub struct DeleteProjectPayload {
    pub deleted_id: Option<ID>,
    pub error: Option<DeleteProjectPayloadError>,
}

#[derive(Default)]
pub struct ProjectsMutation;

#[Object]
impl ProjectsMutation {
    async fn create_project(
        &self,
        ctx: &Context<'_>,
        input: CreateProjectInput,
    ) -> Result<CreateProjectPayload> {
        match state(ctx)
            .workspace
            .create_project(&input.name, input.temporary)
            .await
        {
            Ok(info) => Ok(CreateProjectPayload {
                project: Some(to_gql(ctx, info).await),
                error: None,
            }),
            Err(corvid_store::Error::Conflict(_)) => Ok(CreateProjectPayload {
                project: None,
                error: Some(CreateProjectPayloadError::NameTakenUserError(
                    NameTakenUserError {
                        name: input.name,
                        code: "NAME_TAKEN".into(),
                    },
                )),
            }),
            Err(e) => Err(db(e)),
        }
    }

    async fn select_project(&self, ctx: &Context<'_>, id: ID) -> Result<SelectProjectPayload> {
        match state(ctx).workspace.select_project(&id).await {
            Ok(_) => Ok(SelectProjectPayload {
                current_project: current(ctx).await?,
                error: None,
            }),
            Err(corvid_store::Error::NotFound) => Ok(SelectProjectPayload {
                current_project: None,
                error: Some(SelectProjectPayloadError::UnknownIdUserError(unknown_id(
                    id.0,
                ))),
            }),
            Err(e) => Err(db(e)),
        }
    }

    async fn rename_project(
        &self,
        ctx: &Context<'_>,
        id: ID,
        name: String,
    ) -> Result<RenameProjectPayload> {
        match state(ctx).workspace.rename_project(&id, &name).await {
            Ok(info) => Ok(RenameProjectPayload {
                project: Some(to_gql(ctx, info).await),
                error: None,
            }),
            Err(corvid_store::Error::NotFound) => Ok(RenameProjectPayload {
                project: None,
                error: Some(RenameProjectPayloadError::UnknownIdUserError(unknown_id(
                    id.0,
                ))),
            }),
            Err(corvid_store::Error::Db(sqlx_err)) if sqlx_err.to_string().contains("UNIQUE") => {
                Ok(RenameProjectPayload {
                    project: None,
                    error: Some(RenameProjectPayloadError::NameTakenUserError(
                        NameTakenUserError {
                            name,
                            code: "NAME_TAKEN".into(),
                        },
                    )),
                })
            }
            Err(e) => Err(db(e)),
        }
    }

    async fn delete_project(&self, ctx: &Context<'_>, id: ID) -> Result<DeleteProjectPayload> {
        match state(ctx).workspace.delete_project(&id).await {
            Ok(()) => Ok(DeleteProjectPayload {
                deleted_id: Some(id),
                error: None,
            }),
            Err(corvid_store::Error::NotFound) => Ok(DeleteProjectPayload {
                deleted_id: None,
                error: Some(DeleteProjectPayloadError::UnknownIdUserError(unknown_id(
                    id.0,
                ))),
            }),
            Err(corvid_store::Error::Conflict(_)) => Ok(DeleteProjectPayload {
                deleted_id: None,
                error: Some(DeleteProjectPayloadError::OtherUserError(other(
                    "PROJECT_SELECTED",
                ))),
            }),
            Err(e) => Err(db(e)),
        }
    }
}
