use crate::api::PostGateApi;
use crate::error::Result;
use crate::state::AppState;
use crate::values::ValueEntry;
use std::sync::Arc;
use tauri::State;

/// List all stored values (sorted by name).
#[tauri::command]
pub async fn list_values(state: State<'_, Arc<AppState>>) -> Result<Vec<ValueEntry>> {
    PostGateApi::new(Arc::clone(&state)).list_values().await
}

/// Insert or update a value. The in-memory store is updated in lock-step.
#[tauri::command]
pub async fn save_value(
    name: String,
    content: String,
    state: State<'_, Arc<AppState>>,
) -> Result<ValueEntry> {
    PostGateApi::new(Arc::clone(&state))
        .save_value(&name, &content)
        .await
}

/// Delete a value; returns whether a row existed.
#[tauri::command]
pub async fn delete_value(name: String, state: State<'_, Arc<AppState>>) -> Result<bool> {
    PostGateApi::new(Arc::clone(&state))
        .delete_value(&name)
        .await
}

/// Rename a value (useful when the user edits the name in the UI).
#[tauri::command]
pub async fn rename_value(
    old_name: String,
    new_name: String,
    state: State<'_, Arc<AppState>>,
) -> Result<ValueEntry> {
    PostGateApi::new(Arc::clone(&state))
        .rename_value(&old_name, &new_name)
        .await
}
