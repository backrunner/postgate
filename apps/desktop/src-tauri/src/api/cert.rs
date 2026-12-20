use super::{CertificateDetail, PostGateApi};
use crate::cert::CertStore;
use crate::error::Result;

pub(crate) const CERT_CHANGED_EVENT: &str = "cert:changed";

impl PostGateApi {
    pub fn get_ca_certificate(&self) -> Result<CertificateDetail> {
        let ca = self.state.get_or_init_ca()?;
        let store = CertStore::new(self.state.data_dir.clone());
        let installed = store.is_installed(ca.get_ca_pem()).unwrap_or_else(|e| {
            tracing::warn!("Failed to check CA certificate install status: {}", e);
            false
        });
        let (cache_entries, cache_capacity) = ca.cache_stats();
        Ok(CertificateDetail {
            installed,
            pem: ca.get_ca_pem().to_string(),
            cert_path: self.state.data_dir.join("ca.crt").to_string_lossy().to_string(),
            key_path: self.state.data_dir.join("ca.key").to_string_lossy().to_string(),
            cache_entries,
            cache_capacity,
        })
    }

    pub fn install_ca_certificate(&self) -> Result<bool> {
        let ca = self.state.get_or_init_ca()?;
        let pem = ca.get_ca_pem();
        let store = CertStore::new(self.state.data_dir.clone());
        store.save_ca_cert(pem)?;
        store.install_to_system(pem)?;
        self.state.emit_ui(CERT_CHANGED_EVENT, ());
        Ok(true)
    }

    pub fn export_ca_certificate(&self, path: &str) -> Result<bool> {
        let ca = self.state.get_or_init_ca()?;
        std::fs::write(path, ca.get_ca_pem())?;
        tracing::info!("Exported CA certificate to {}", path);
        Ok(true)
    }

    pub fn clear_cert_cache(&self) -> Result<bool> {
        let ca = self.state.get_or_init_ca()?;
        ca.clear_cache();
        self.state.emit_ui(CERT_CHANGED_EVENT, ());
        Ok(true)
    }
}
