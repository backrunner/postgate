use super::{NetworkAddress, PostGateApi, ProxyStatusView};
use crate::error::{PostGateError, Result};
use crate::proxy::{ProxyConfig, ProxyServer, ProxyStatus};
use std::net::{IpAddr, UdpSocket};
use std::sync::Arc;

pub(crate) const PROXY_STATUS_CHANGED_EVENT: &str = "proxy:status_changed";
pub(crate) const PROXY_PERSISTENCE_CHANGED_EVENT: &str = "proxy:persistence_changed";

impl PostGateApi {
    pub async fn proxy_status(&self) -> Result<ProxyStatusView> {
        let proxy_guard = self.state.proxy.read();
        let persistence_enabled = self.state.is_persistence_enabled();

        if let Some(ref proxy) = *proxy_guard {
            Ok(ProxyStatusView {
                status: proxy.status(),
                port: proxy.config().port,
                error: None,
                config: Some(proxy.config().clone()),
                persistence_enabled,
            })
        } else {
            Ok(ProxyStatusView {
                status: ProxyStatus::Stopped,
                port: 0,
                error: None,
                config: None,
                persistence_enabled,
            })
        }
    }

    pub async fn start_proxy(&self, config: ProxyConfig) -> Result<ProxyStatusView> {
        config.validate()?;
        let _lifecycle = self.state.proxy_lifecycle_lock.lock().await;

        if self.state.rule_engine.get_all_groups().is_empty() {
            if let Ok(db) = self.state.get_database().await {
                match db.get_rule_groups().await {
                    Ok(groups) => {
                        for group in &groups {
                            self.state.rule_engine.upsert_group(group.clone());
                        }
                    }
                    Err(e) => {
                        tracing::warn!("Failed to pre-load rules from database: {}", e);
                    }
                }
            }
        }

        // Auto-start debug server whenever active debug:// rules exist so both
        // GUI and Agent/MCP starts behave identically.
        if self.state.rule_engine.has_active_debug_rules() {
            if let Ok(status) = self.state.get_debug_status().await {
                if !status.is_running {
                    if let Err(e) = self.state.start_debug_server(config.debug_port).await {
                        tracing::warn!(
                            "Failed to auto-start debug server on port {}: {}",
                            config.debug_port,
                            e
                        );
                    }
                }
            }
        }

        {
            let proxy_guard = self.state.proxy.read();
            if let Some(ref proxy) = *proxy_guard {
                if proxy.status() == ProxyStatus::Running {
                    if proxy.config().port != config.port {
                        return Err(PostGateError::InvalidState(format!(
                            "The proxy is already running on port {}. Stop it before starting it on port {}.",
                            proxy.config().port,
                            config.port
                        )));
                    }
                    if config.allow_lan && !proxy.config().allow_lan {
                        return Err(PostGateError::InvalidState(
                            "The proxy is already running for this computer only. Stop it before starting it for other devices."
                                .into(),
                        ));
                    }
                    return Ok(ProxyStatusView {
                        status: ProxyStatus::Running,
                        port: proxy.config().port,
                        error: None,
                        config: Some(proxy.config().clone()),
                        persistence_enabled: self.state.is_persistence_enabled(),
                    });
                }
            }
        }

        let ca = self.state.get_or_init_ca()?;
        let mut proxy = ProxyServer::new(
            config.clone(),
            ca,
            self.state.rule_engine.clone(),
            self.state.body_storage.clone(),
            Arc::clone(&self.state),
        );
        proxy.start().await?;
        *self.state.proxy.write() = Some(proxy);

        let view = ProxyStatusView {
            status: ProxyStatus::Running,
            port: config.port,
            error: None,
            config: Some(config),
            persistence_enabled: self.state.is_persistence_enabled(),
        };
        self.state.emit_ui(PROXY_STATUS_CHANGED_EVENT, view.clone());
        Ok(view)
    }

    pub async fn stop_proxy(&self) -> Result<ProxyStatusView> {
        let _lifecycle = self.state.proxy_lifecycle_lock.lock().await;
        let proxy = {
            let mut proxy_guard = self.state.proxy.write();
            proxy_guard.take()
        };

        if let Some(mut proxy) = proxy {
            proxy.stop().await?;
        }

        // Preserve `body_storage` when stopping/pausing the proxy so captured
        // request/response bodies remain inspectable in the UI & HAR export.

        let view = ProxyStatusView {
            status: ProxyStatus::Stopped,
            port: 0,
            error: None,
            config: None,
            persistence_enabled: self.state.is_persistence_enabled(),
        };
        self.state.emit_ui(PROXY_STATUS_CHANGED_EVENT, view.clone());
        Ok(view)
    }

    pub fn clear_dns_cache(&self) -> bool {
        let proxy_guard = self.state.proxy.read();
        if let Some(ref proxy) = *proxy_guard {
            proxy.clear_dns_cache();
            true
        } else {
            false
        }
    }

    pub fn set_persistence_enabled(&self, enabled: bool) {
        self.state.set_persistence_enabled(enabled);
        self.state
            .emit_ui(PROXY_PERSISTENCE_CHANGED_EVENT, enabled);
    }

    pub fn get_persistence_enabled(&self) -> bool {
        self.state.is_persistence_enabled()
    }

    pub fn get_local_ips(&self) -> Vec<NetworkAddress> {
        let mut addresses: Vec<NetworkAddress> = Vec::new();
        addresses.push(NetworkAddress {
            ip: "127.0.0.1".to_string(),
            name: "Localhost".to_string(),
            is_default: false,
        });

        let default_ip = UdpSocket::bind("0.0.0.0:0")
            .and_then(|s| {
                s.connect("8.8.8.8:80")?;
                s.local_addr()
            })
            .ok()
            .map(|a| a.ip());

        if let Ok(ifaces) = if_addrs::get_if_addrs() {
            for iface in ifaces {
                let ip = iface.ip();
                if ip.is_loopback() || matches!(ip, IpAddr::V6(_)) {
                    continue;
                }
                addresses.push(NetworkAddress {
                    ip: ip.to_string(),
                    name: iface.name.clone(),
                    is_default: default_ip.as_ref() == Some(&ip),
                });
            }
        }

        addresses
    }
}
