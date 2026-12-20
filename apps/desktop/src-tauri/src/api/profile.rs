use super::PostGateApi;
use crate::commands::profile::{
    AppSettings, ImportResult, ProfileExportInput, ProfileImportInput, ProfileSummary,
    SyncPullResult, SyncSettings, SyncStatus,
};
use crate::error::Result;

pub(crate) const PROFILE_CHANGED_EVENT: &str = "profile:changed";

impl PostGateApi {
    pub async fn export_profile(&self, input: ProfileExportInput) -> Result<ProfileSummary> {
        crate::commands::profile::export_profile_core(&self.state, input).await
    }

    pub async fn inspect_profile(&self, path: &str) -> Result<ProfileSummary> {
        crate::commands::profile::inspect_profile_core(path).await
    }

    pub async fn import_profile(&self, input: ProfileImportInput) -> Result<ImportResult> {
        let result = crate::commands::profile::import_profile_core(&self.state, input).await?;
        self.notify_profile_imported(&result.summary);
        Ok(result)
    }

    pub async fn get_sync_status(&self) -> Result<SyncStatus> {
        crate::commands::profile::get_sync_status_core(&self.state).await
    }

    pub async fn save_sync_settings(&self, settings: SyncSettings) -> Result<SyncStatus> {
        let status = crate::commands::profile::save_sync_settings_core(&self.state, settings).await?;
        self.state.emit_ui(PROFILE_CHANGED_EVENT, ());
        Ok(status)
    }

    pub async fn push_sync_profile(
        &self,
        app_settings: Option<AppSettings>,
    ) -> Result<ProfileSummary> {
        let summary =
            crate::commands::profile::push_sync_profile_core(&self.state, app_settings).await?;
        self.state.emit_ui(PROFILE_CHANGED_EVENT, ());
        Ok(summary)
    }

    pub async fn pull_sync_profile(&self) -> Result<SyncPullResult> {
        let result = crate::commands::profile::pull_sync_profile_core(&self.state).await?;
        self.notify_profile_imported(&result.import_result.summary);
        Ok(result)
    }

    fn notify_profile_imported(&self, summary: &ProfileSummary) {
        self.state.emit_ui(PROFILE_CHANGED_EVENT, ());
        if summary.values > 0 {
            self.state.emit_ui(super::values::VALUES_CHANGED_EVENT, ());
        }
        if summary.collections > 0 || summary.saved_requests > 0 {
            self.state.emit_ui(super::replay::REPLAY_CHANGED_EVENT, ());
        }
        if summary.includes_certificate {
            self.state.emit_ui(super::cert::CERT_CHANGED_EVENT, ());
        }
    }
}
