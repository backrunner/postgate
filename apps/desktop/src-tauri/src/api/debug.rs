use super::PostGateApi;

pub(crate) const DEBUG_CHANGED_EVENT: &str = "debug:changed";

impl PostGateApi {
    pub async fn start_debug_server(&self, port: Option<u16>) -> std::result::Result<(), String> {
        let port = port.unwrap_or(9229);
        self.state.start_debug_server(port).await
    }

    pub async fn stop_debug_server(&self) {
        self.state.stop_debug_server().await;
    }

    pub async fn debug_status(&self) -> std::result::Result<crate::debug::DebugStatus, String> {
        self.state.get_debug_status().await
    }

    pub fn debug_sessions(&self) -> Vec<crate::debug::DebugSession> {
        self.state.get_debug_sessions()
    }

    pub fn console_logs(
        &self,
        session_id: Option<&str>,
        limit: Option<usize>,
        offset: Option<usize>,
    ) -> Vec<crate::debug::ConsoleLog> {
        self.state.get_console_logs(session_id, limit, offset)
    }

    pub fn clear_console_logs(&self, session_id: Option<&str>) {
        match session_id {
            Some(_) => self.state.clear_console_logs(session_id),
            // Without a session, clear the logs of all sessions but keep the
            // sessions, errors and network data (`clear_all_debug_data` drops those).
            None => {
                for session in self.state.get_debug_sessions() {
                    self.state.clear_console_logs(Some(&session.id));
                }
            }
        }
        self.state.emit_ui(DEBUG_CHANGED_EVENT, ());
    }

    pub fn page_errors(&self, session_id: &str) -> Vec<crate::debug::PageError> {
        self.state.get_page_errors(session_id)
    }

    pub fn network_requests(&self, session_id: &str) -> Vec<crate::debug::PageNetworkRequest> {
        self.state.get_network_requests(session_id)
    }

    pub fn clear_all_debug_data(&self) {
        self.state.clear_all_debug_data();
        self.state.emit_ui(DEBUG_CHANGED_EVENT, ());
    }

    pub fn remove_debug_session(&self, session_id: &str) {
        self.state.remove_debug_session(session_id);
        self.state.emit_ui(DEBUG_CHANGED_EVENT, ());
    }

    /// Execute any Chrome DevTools Protocol (CDP) command against a connected
    /// debug session (e.g. `Runtime.evaluate`, `DOM.getDocument`, `DOM.querySelector`).
    pub async fn debug_cdp_send(
        &self,
        session_id: &str,
        method: &str,
        params: serde_json::Value,
        timeout_ms: Option<u64>,
    ) -> std::result::Result<serde_json::Value, String> {
        self.state
            .send_debug_cdp_command(session_id, method, params, timeout_ms.unwrap_or(10_000))
            .await
    }

    /// Evaluate a JavaScript expression inside a connected browser page via CDP `Runtime.evaluate`.
    pub async fn debug_eval_js(
        &self,
        session_id: &str,
        expression: &str,
        await_promise: bool,
        return_by_value: bool,
        timeout_ms: Option<u64>,
    ) -> std::result::Result<serde_json::Value, String> {
        let params = serde_json::json!({
            "expression": expression,
            "awaitPromise": await_promise,
            "returnByValue": return_by_value,
        });
        self.debug_cdp_send(session_id, "Runtime.evaluate", params, timeout_ms)
            .await
    }
}
