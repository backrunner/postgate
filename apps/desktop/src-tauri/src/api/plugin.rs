use super::PostGateApi;
use crate::error::Result;
use crate::plugin::{PluginInfo, PluginPanel};
use std::collections::HashMap;

pub(crate) const PLUGINS_CHANGED_EVENT: &str = "plugins:changed";

impl PostGateApi {
    pub async fn list_plugins(&self) -> Result<Vec<PluginInfo>> {
        let manager = self.state.plugin_manager.read().await;
        Ok(manager.get_plugins())
    }

    pub async fn discover_plugins(&self) -> Result<Vec<PluginInfo>> {
        let plugins = {
            let manager = self.state.plugin_manager.read().await;
            manager.discover_plugins().await?
        };
        self.state.emit_ui(PLUGINS_CHANGED_EVENT, ());
        Ok(plugins)
    }

    pub async fn get_plugin(&self, plugin_id: &str) -> Result<Option<PluginInfo>> {
        let manager = self.state.plugin_manager.read().await;
        Ok(manager.get_plugin(plugin_id))
    }

    pub async fn load_plugin(
        &self,
        plugin_id: &str,
        config: HashMap<String, String>,
    ) -> Result<()> {
        {
            let manager = self.state.plugin_manager.read().await;
            manager.load_plugin(plugin_id, config).await?;
        }
        self.state.emit_ui(PLUGINS_CHANGED_EVENT, ());
        Ok(())
    }

    pub async fn unload_plugin(&self, plugin_id: &str) -> Result<()> {
        {
            let manager = self.state.plugin_manager.read().await;
            manager.unload_plugin(plugin_id).await?;
        }
        self.state.emit_ui(PLUGINS_CHANGED_EVENT, ());
        Ok(())
    }

    pub async fn toggle_plugin(&self, plugin_id: &str, enabled: bool) -> Result<()> {
        {
            let manager = self.state.plugin_manager.read().await;
            manager.set_plugin_enabled(plugin_id, enabled).await?;
        }
        self.state.emit_ui(PLUGINS_CHANGED_EVENT, ());
        Ok(())
    }

    pub async fn reload_plugin(
        &self,
        plugin_id: &str,
        config: Option<HashMap<String, String>>,
    ) -> Result<()> {
        let resolved_config = match config {
            Some(cfg) => cfg,
            None => {
                let manager = self.state.plugin_manager.read().await;
                manager
                    .get_saved_state(plugin_id)
                    .await?
                    .map(|s| s.config)
                    .unwrap_or_default()
            }
        };
        {
            let manager = self.state.plugin_manager.read().await;
            let _ = manager.unload_plugin(plugin_id).await;
            manager.load_plugin(plugin_id, resolved_config).await?;
        }
        self.state.emit_ui(PLUGINS_CHANGED_EVENT, ());
        Ok(())
    }

    pub async fn get_plugin_panels(&self) -> Result<Vec<PluginPanel>> {
        let manager = self.state.plugin_manager.read().await;
        Ok(manager.get_panels())
    }

    pub fn get_plugins_dir(&self) -> String {
        self.state.plugins_dir.to_string_lossy().to_string()
    }

    pub async fn install_plugin_from_npm(&self, package_name: String) -> Result<PluginInfo> {
        let info =
            crate::commands::plugin::install_plugin_from_npm_core(&self.state, package_name)
                .await?;
        self.state.emit_ui(PLUGINS_CHANGED_EVENT, ());
        Ok(info)
    }

    pub async fn install_plugin_from_path(&self, source_path: String) -> Result<PluginInfo> {
        let info =
            crate::commands::plugin::install_plugin_from_path_core(&self.state, source_path)
                .await?;
        self.state.emit_ui(PLUGINS_CHANGED_EVENT, ());
        Ok(info)
    }

    pub async fn uninstall_plugin(&self, plugin_id: String) -> Result<()> {
        crate::commands::plugin::uninstall_plugin_core(&self.state, plugin_id).await?;
        self.state.emit_ui(PLUGINS_CHANGED_EVENT, ());
        Ok(())
    }
}
