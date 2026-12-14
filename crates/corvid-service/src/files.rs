//! Hosted files: store and manage small blobs the proxy serves at `/files/<name>`.

use chrono::Utc;
use corvid_httpql::sql::format_date;
use corvid_store::HostedFileRow;

use crate::{Result, Service, ServiceEvent};

impl Service {
    pub async fn hosted_files(&self) -> Result<Vec<HostedFileRow>> {
        Ok(self.project().await?.hosted_files().await?)
    }

    pub async fn hosted_file(&self, id: i64) -> Result<Option<HostedFileRow>> {
        Ok(self.project().await?.hosted_file(id).await?)
    }

    /// Create or replace a hosted file by name.
    pub async fn create_hosted_file(&self, name: &str, content: &[u8]) -> Result<HostedFileRow> {
        let now = format_date(&Utc::now());
        let row = self
            .project()
            .await?
            .upsert_hosted_file(name, content, &now)
            .await?;
        self.emit(ServiceEvent::HostedFilesChanged);
        Ok(row)
    }

    pub async fn rename_hosted_file(&self, id: i64, name: &str) -> Result<Option<HostedFileRow>> {
        let now = format_date(&Utc::now());
        let row = self
            .project()
            .await?
            .rename_hosted_file(id, name, &now)
            .await?;
        if row.is_some() {
            self.emit(ServiceEvent::HostedFilesChanged);
        }
        Ok(row)
    }

    pub async fn delete_hosted_file(&self, id: i64) -> Result<bool> {
        let removed = self.project().await?.delete_hosted_file(id).await?;
        if removed {
            self.emit(ServiceEvent::HostedFilesChanged);
        }
        Ok(removed)
    }

    /// The raw bytes a hosted file name serves, for the proxy's `/files/<name>` route.
    pub async fn hosted_file_content(&self, name: &str) -> Result<Option<Vec<u8>>> {
        let project = self.project().await?;
        let Some(row) = project.hosted_file_by_name(name).await? else {
            return Ok(None);
        };
        Ok(Some(project.raw(row.content_id).await?))
    }
}
