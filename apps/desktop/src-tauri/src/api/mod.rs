mod capture;
mod cert;
mod debug;
mod plugin;
mod profile;
mod proxy;
mod replay;
mod rules;
mod system;
pub mod types;
mod values;

use crate::state::AppState;
use std::sync::Arc;

#[allow(unused_imports)]
pub use types::{
    CaptureBodyEncoding, CaptureBodyInput, CaptureBodyResult, CaptureBodySide, CaptureBodySource,
    CaptureDiffResult, CaptureSearchInput, CaptureSearchResult, CaptureWaitInput,
    CaptureWaitResult, CertificateDetail, ClearCaptureEvent, HeaderDiffEntry, MatchedRuleExplain,
    NetworkAddress, ProxyStatusView, RuleExplainInput, RuleExplainResult, RuleParseIssue,
    RuleParseResult, RuntimeCapabilitiesView,
};

#[derive(Clone)]
pub struct PostGateApi {
    pub(crate) state: Arc<AppState>,
}

impl PostGateApi {
    pub fn new(state: Arc<AppState>) -> Self {
        Self { state }
    }

    pub fn state(&self) -> Arc<AppState> {
        Arc::clone(&self.state)
    }
}
