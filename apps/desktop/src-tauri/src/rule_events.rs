use crate::state::AppState;
use std::sync::Arc;

pub(crate) const RULE_GROUPS_CHANGED_EVENT: &str = "rules:groups_changed";

pub(crate) async fn notify_rule_groups_changed(state: &Arc<AppState>) {
    #[cfg(target_os = "macos")]
    {
        if let Some(ref app_handle) = state.app_handle {
            if let Err(error) = crate::app_tray::refresh(app_handle, Arc::clone(state)).await {
                tracing::warn!("Failed to refresh tray rule groups: {}", error);
            }
        }
    }

    state.emit_ui(RULE_GROUPS_CHANGED_EVENT, ());
}
