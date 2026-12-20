//! JavaScript runtime for executing plugins using Deno Core
//!
//! This module provides an embedded JavaScript runtime for executing plugins
//! using deno_core (V8). This eliminates the need for external Node.js installation.

use crate::error::{PostGateError, Result};
use crate::plugin::ops::{self, PluginOpState};
use crate::plugin::storage::PluginStorage;
use crate::plugin::types::*;
use dashmap::DashMap;
use deno_core::{JsRuntime, PollEventLoopOptions, RuntimeOptions};
use sqlx::sqlite::SqlitePool;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};

const PLUGIN_INIT_TIMEOUT: Duration = Duration::from_secs(10);
#[cfg(not(test))]
const PLUGIN_CALL_TIMEOUT: Duration = Duration::from_secs(5);
#[cfg(test)]
const PLUGIN_CALL_TIMEOUT: Duration = Duration::from_millis(500);
#[cfg(not(test))]
const PLUGIN_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(2);
#[cfg(test)]
const PLUGIN_SHUTDOWN_TIMEOUT: Duration = Duration::from_millis(500);

/// Message sent to the plugin thread to execute JS calls
#[derive(Debug)]
enum JsCall {
    HandleRequest {
        request: PluginRequest,
        context: PluginRequestContext,
        respond_to: oneshot::Sender<Result<Option<PluginResponse>>>,
    },
    HandleResponse {
        request: PluginRequest,
        response: PluginResponse,
        context: PluginRequestContext,
        respond_to: oneshot::Sender<Result<PluginResponse>>,
    },
    Shutdown {
        respond_to: oneshot::Sender<Result<()>>,
    },
}

/// Cloneable, lock-free handle to invoke a loaded plugin without holding
/// `PluginManager` or `runtimes` `RwLock` guards across `.await` points.
#[derive(Clone)]
pub struct PluginCallHandle {
    call_tx: mpsc::UnboundedSender<JsCall>,
    isolate_slot: Arc<parking_lot::Mutex<Option<deno_core::v8::IsolateHandle>>>,
}

fn terminate_isolate(slot: &parking_lot::Mutex<Option<deno_core::v8::IsolateHandle>>) {
    if let Some(ref handle) = *slot.lock() {
        handle.terminate_execution();
    }
}

impl PluginCallHandle {
    pub async fn handle_request(
        &self,
        request: PluginRequest,
        context: PluginRequestContext,
    ) -> Result<Option<PluginResponse>> {
        let (respond_to, respond_rx) = oneshot::channel();
        self.call_tx
            .send(JsCall::HandleRequest {
                request,
                context,
                respond_to,
            })
            .map_err(|e| PostGateError::Plugin(format!("Send failed: {}", e)))?;

        match tokio::time::timeout(PLUGIN_CALL_TIMEOUT, respond_rx).await {
            Ok(res) => {
                res.map_err(|e| PostGateError::Plugin(format!("Receive failed: {}", e)))?
            }
            Err(_) => {
                terminate_isolate(&self.isolate_slot);
                Err(PostGateError::Plugin(format!(
                    "Plugin handleRequest timed out after {} ms",
                    PLUGIN_CALL_TIMEOUT.as_millis()
                )))
            }
        }
    }

    pub async fn handle_response(
        &self,
        request: PluginRequest,
        response: PluginResponse,
        context: PluginRequestContext,
    ) -> Result<PluginResponse> {
        let (respond_to, respond_rx) = oneshot::channel();
        self.call_tx
            .send(JsCall::HandleResponse {
                request,
                response,
                context,
                respond_to,
            })
            .map_err(|e| PostGateError::Plugin(format!("Send failed: {}", e)))?;

        match tokio::time::timeout(PLUGIN_CALL_TIMEOUT, respond_rx).await {
            Ok(res) => {
                res.map_err(|e| PostGateError::Plugin(format!("Receive failed: {}", e)))?
            }
            Err(_) => {
                terminate_isolate(&self.isolate_slot);
                Err(PostGateError::Plugin(format!(
                    "Plugin handleResponse timed out after {} ms",
                    PLUGIN_CALL_TIMEOUT.as_millis()
                )))
            }
        }
    }
}

/// JavaScript plugin runtime using embedded Deno Core (V8)
pub struct PluginRuntime {
    plugin_id: String,
    plugin_path: PathBuf,
    loaded: bool,
    panels: Arc<DashMap<String, PluginPanel>>,
    call_tx: Option<mpsc::UnboundedSender<JsCall>>,
    isolate_slot: Arc<parking_lot::Mutex<Option<deno_core::v8::IsolateHandle>>>,
}

impl PluginRuntime {
    /// Create a new plugin runtime
    pub fn new(
        plugin_id: String,
        plugin_path: PathBuf,
        panels: Arc<DashMap<String, PluginPanel>>,
    ) -> Self {
        Self {
            plugin_id,
            plugin_path,
            loaded: false,
            panels,
            call_tx: None,
            isolate_slot: Arc::new(parking_lot::Mutex::new(None)),
        }
    }

    /// Start the plugin runtime
    pub async fn start(
        &mut self,
        config: HashMap<String, String>,
        db_pool: SqlitePool,
        app_handle: Option<tauri::AppHandle>,
    ) -> Result<()> {
        // Initialize storage for this plugin
        let storage = PluginStorage::new(db_pool.clone(), self.plugin_id.clone());

        // Create op state
        let op_state = PluginOpState {
            plugin_id: self.plugin_id.clone(),
            storage,
            panels: self.panels.clone(),
            app_handle,
        };

        // Read plugin source
        let plugin_source = tokio::fs::read_to_string(&self.plugin_path)
            .await
            .map_err(|e| PostGateError::Plugin(format!("Failed to read plugin: {}", e)))?;

        let plugin_id = self.plugin_id.clone();
        let config_json = serde_json::to_string(&config).unwrap_or_default();

        // Channels to communicate with the dedicated plugin thread
        let (init_tx, init_rx) = oneshot::channel();
        let (call_tx, call_rx) = mpsc::unbounded_channel();
        let isolate_slot = Arc::new(parking_lot::Mutex::new(None));
        let thread_isolate_slot = Arc::clone(&isolate_slot);

        // Spawn a dedicated OS thread to hold the JsRuntime (V8 isolate is !Send)
        std::thread::spawn(move || {
            Self::run_plugin_thread(
                op_state,
                plugin_source,
                plugin_id,
                config_json,
                call_rx,
                init_tx,
                thread_isolate_slot,
            );
        });

        // Wait for the thread to finish initialization (terminating V8 if hung!)
        match tokio::time::timeout(PLUGIN_INIT_TIMEOUT, init_rx).await {
            Ok(res) => {
                res.map_err(|e| PostGateError::Plugin(format!("Plugin init channel closed: {}", e)))??;
            }
            Err(_) => {
                terminate_isolate(&isolate_slot);
                return Err(PostGateError::Plugin(format!(
                    "Plugin initialization timed out after {} seconds",
                    PLUGIN_INIT_TIMEOUT.as_secs()
                )));
            }
        }

        self.isolate_slot = isolate_slot;
        self.call_tx = Some(call_tx);
        self.loaded = true;

        Ok(())
    }

    /// Main loop running inside the dedicated plugin thread.
    /// Keeps the JsRuntime alive for the lifetime of the thread so that
    /// `globalThis.__plugin` persists across handleRequest / handleResponse calls.
    fn run_plugin_thread(
        op_state: PluginOpState,
        plugin_source: String,
        plugin_id: String,
        config_json: String,
        mut call_rx: mpsc::UnboundedReceiver<JsCall>,
        init_tx: oneshot::Sender<Result<()>>,
        isolate_slot: Arc<parking_lot::Mutex<Option<deno_core::v8::IsolateHandle>>>,
    ) {
        let rt = match tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        {
            Ok(runtime) => runtime,
            Err(error) => {
                let _ = init_tx.send(Err(PostGateError::Plugin(format!(
                    "Failed to create plugin runtime: {error}"
                ))));
                return;
            }
        };
        let mut init_tx = Some(init_tx);

        let result = rt.block_on(async {
            let mut runtime = JsRuntime::new(RuntimeOptions {
                extensions: vec![ops::postgate_plugin::init()],
                ..Default::default()
            });
            *isolate_slot.lock() = Some(runtime.v8_isolate().thread_safe_handle());

            // Put op state into the runtime
            runtime.op_state().borrow_mut().put(op_state);

            // Execute runtime initialization code
            if let Err(e) = runtime.execute_script("<runtime>", ops::RUNTIME_JS) {
                return Err(PostGateError::Plugin(format!("Failed to init runtime: {}", e)));
            }

            // Set up plugin context
            let setup_script = format!(
                r#"globalThis.__pluginConfig = {}; globalThis.__pluginContext = PostGate.createContext(globalThis.__pluginConfig);"#,
                config_json
            );
            if let Err(e) = runtime.execute_script("<setup>", setup_script) {
                return Err(PostGateError::Plugin(format!("Failed to setup plugin context: {}", e)));
            }

            // Execute plugin code
            let processed_source = preprocess_esm(&plugin_source);
            let wrapped_plugin = format!(
                r#"
                (async function() {{
                    try {{
                        const __exports = {{}};
                        const __module = {{ exports: __exports }};
                        const __esm_default = {{ value: null }};
                        (function(exports, module) {{
                            {}
                        }})(__exports, __module);
                        const pluginModule = __esm_default.value || __module.exports.default || __module.exports;
                        globalThis.__plugin = pluginModule;
                        if (pluginModule && typeof pluginModule.onLoad === 'function') {{
                            await pluginModule.onLoad(globalThis.__pluginContext);
                        }}
                        PostGate._internal.pluginLoaded();
                    }} catch (e) {{
                        PostGate._internal.pluginError(e.message || String(e));
                        throw e;
                    }}
                }})();
                "#,
                processed_source
            );

            let result = match runtime.execute_script(format!("<plugin:{}>", plugin_id), wrapped_plugin) {
                Ok(r) => r,
                Err(e) => return Err(PostGateError::Plugin(format!("Failed to execute plugin: {}", e))),
            };

            // Wait for the async onLoad (if any) to complete
            if let Err(e) = resolve_with_event_loop(&mut runtime, result).await {
                return Err(PostGateError::Plugin(format!("Plugin onLoad failed: {}", e)));
            }

            // -----------------------------------------------------------------
            // Plugin initialised successfully — enter the request/response loop.
            // The runtime stays alive inside this async block.
            // -----------------------------------------------------------------
            if init_tx.take().is_some_and(|tx| tx.send(Ok(())).is_err()) {
                return Ok(()); // caller dropped the receiver
            }

            while let Some(call) = call_rx.recv().await {
                match call {
                    JsCall::HandleRequest { request, context, respond_to } => {
                        let result = execute_handle_request(&mut runtime, request, context).await;
                        if result.is_err() {
                            runtime.v8_isolate().cancel_terminate_execution();
                        }
                        let _ = respond_to.send(result);
                    }
                    JsCall::HandleResponse { request, response, context, respond_to } => {
                        let result = execute_handle_response(&mut runtime, request, response, context).await;
                        if result.is_err() {
                            runtime.v8_isolate().cancel_terminate_execution();
                        }
                        let _ = respond_to.send(result);
                    }
                    JsCall::Shutdown { respond_to } => {
                        let result = execute_on_unload(&mut runtime).await;
                        if result.is_err() {
                            runtime.v8_isolate().cancel_terminate_execution();
                        }
                        let _ = respond_to.send(result);
                        break;
                    }
                }
            }

            *isolate_slot.lock() = None;
            Ok::<(), PostGateError>(())
        });

        if let Err(error) = result {
            if let Some(init_tx) = init_tx.take() {
                let _ = init_tx.send(Err(error));
            } else {
                tracing::error!("Plugin runtime {plugin_id} stopped unexpectedly: {error}");
            }
        }
    }

    /// Stop the plugin runtime
    pub async fn stop(&mut self) -> Result<()> {
        let mut stop_err = None;
        if let Some(tx) = self.call_tx.take() {
            let (respond_to, respond_rx) = oneshot::channel();
            if let Err(e) = tx.send(JsCall::Shutdown { respond_to }) {
                stop_err = Some(PostGateError::Plugin(format!("Shutdown send failed: {}", e)));
            } else {
                drop(tx);
                match tokio::time::timeout(PLUGIN_SHUTDOWN_TIMEOUT, respond_rx).await {
                    Ok(Ok(Ok(()))) => {}
                    Ok(Ok(Err(e))) => stop_err = Some(e),
                    Ok(Err(e)) => {
                        stop_err = Some(PostGateError::Plugin(format!(
                            "Plugin shutdown channel closed: {}",
                            e
                        )));
                    }
                    Err(_) => {
                        terminate_isolate(&self.isolate_slot);
                        stop_err = Some(PostGateError::Plugin(format!(
                            "Plugin shutdown timed out after {} ms",
                            PLUGIN_SHUTDOWN_TIMEOUT.as_millis()
                        )));
                    }
                }
            }
        }
        self.loaded = false;
        if let Some(err) = stop_err {
            return Err(err);
        }
        Ok(())
    }

    /// Check if runtime is loaded
    pub fn is_loaded(&self) -> bool {
        self.loaded
    }

    /// Return a cloneable call handle so callers can drop manager/runtime
    /// locks before awaiting V8 execution.
    pub fn call_handle(&self) -> Option<PluginCallHandle> {
        if !self.loaded {
            return None;
        }
        self.call_tx.as_ref().cloned().map(|call_tx| PluginCallHandle {
            call_tx,
            isolate_slot: Arc::clone(&self.isolate_slot),
        })
    }

    /// Handle a request through the plugin
    pub async fn handle_request(
        &self,
        request: PluginRequest,
        context: PluginRequestContext,
    ) -> Result<Option<PluginResponse>> {
        let handle = self
            .call_handle()
            .ok_or_else(|| PostGateError::Plugin("Plugin not loaded".into()))?;
        handle.handle_request(request, context).await
    }

    /// Handle response modification through the plugin
    pub async fn handle_response(
        &self,
        request: PluginRequest,
        response: PluginResponse,
        context: PluginRequestContext,
    ) -> Result<PluginResponse> {
        if !self.loaded {
            return Ok(response);
        }
        let handle = self
            .call_handle()
            .ok_or_else(|| PostGateError::Plugin("Plugin thread not running".into()))?;
        handle.handle_response(request, response, context).await
    }
}

/// Execute a plugin handleRequest call inside the dedicated thread.
async fn execute_handle_request(
    runtime: &mut JsRuntime,
    request: PluginRequest,
    context: PluginRequestContext,
) -> Result<Option<PluginResponse>> {
    let request_json = serde_json::to_string(&request)
        .map_err(|e| PostGateError::Plugin(format!("Serialize request failed: {}", e)))?;
    let context_json = serde_json::to_string(&context)
        .map_err(|e| PostGateError::Plugin(format!("Serialize context failed: {}", e)))?;

    let script = format!(
        r#"(async () => {{
            const plugin = globalThis.__plugin;
            if (!plugin || typeof plugin.handleRequest !== 'function') return null;
            const req = {};
            Object.defineProperty(req, 'body_base64', {{
                get() {{ return this.bodyBase64; }},
                set(v) {{ this.bodyBase64 = Boolean(v); }},
                configurable: true,
            }});
            const rawCtx = {};
            const ctx = {{ ...rawCtx, logger: PostGate.createLogger('request') }};
            const result = await plugin.handleRequest(req, ctx);
            if (!result) return null;
            const out = typeof result === 'object' ? {{ ...result }} : result;
            if (out && typeof out === 'object' && 'body_base64' in out) {{
                out.bodyBase64 = Boolean(out.body_base64);
                delete out.body_base64;
            }}
            return JSON.stringify(out);
        }})()"#,
        request_json, context_json
    );

    let result = runtime
        .execute_script("<handleRequest>", script)
        .map_err(|e| PostGateError::Plugin(format!("handleRequest script error: {}", e)))?;

    let resolved = resolve_with_event_loop(runtime, result)
        .await
        .map_err(|e| PostGateError::Plugin(format!("handleRequest promise error: {}", e)))?;

    let scope_storage = std::pin::pin!(deno_core::v8::HandleScope::new(runtime.v8_isolate()));
    let pin_scope = &scope_storage.init();
    let local = deno_core::v8::Local::new(pin_scope, resolved);

    if local.is_null_or_undefined() {
        return Ok(None);
    }

    let str_local =
        deno_core::v8::Local::<deno_core::v8::String>::try_from(local).map_err(|_| {
            PostGateError::Plugin("Plugin handleRequest did not return a JSON string".into())
        })?;

    let rust_str = str_local.to_rust_string_lossy(pin_scope);
    let response: Option<PluginResponse> = serde_json::from_str(&rust_str)
        .map_err(|e| PostGateError::Plugin(format!("handleRequest JSON parse error: {}", e)))?;

    if let Some(response) = &response {
        response.validate()?;
    }

    Ok(response)
}

/// Execute a plugin handleResponse call inside the dedicated thread.
async fn execute_handle_response(
    runtime: &mut JsRuntime,
    request: PluginRequest,
    response: PluginResponse,
    context: PluginRequestContext,
) -> Result<PluginResponse> {
    let request_json = serde_json::to_string(&request)
        .map_err(|e| PostGateError::Plugin(format!("Serialize request failed: {}", e)))?;
    let response_json = serde_json::to_string(&response)
        .map_err(|e| PostGateError::Plugin(format!("Serialize response failed: {}", e)))?;
    let context_json = serde_json::to_string(&context)
        .map_err(|e| PostGateError::Plugin(format!("Serialize context failed: {}", e)))?;

    let script = format!(
        r#"(async () => {{
            const plugin = globalThis.__plugin;
            if (!plugin || typeof plugin.handleResponse !== 'function') return null;
            const req = {};
            Object.defineProperty(req, 'body_base64', {{
                get() {{ return this.bodyBase64; }},
                set(v) {{ this.bodyBase64 = Boolean(v); }},
                configurable: true,
            }});
            const res = {};
            Object.defineProperty(res, 'body_base64', {{
                get() {{ return this.bodyBase64; }},
                set(v) {{ this.bodyBase64 = Boolean(v); }},
                configurable: true,
            }});
            const rawCtx = {};
            const ctx = {{ ...rawCtx, logger: PostGate.createLogger('request') }};
            const result = await plugin.handleResponse(req, res, ctx);
            if (!result) return null;
            const out = typeof result === 'object' ? {{ ...result }} : result;
            if (out && typeof out === 'object' && 'body_base64' in out) {{
                out.bodyBase64 = Boolean(out.body_base64);
                delete out.body_base64;
            }}
            return JSON.stringify(out);
        }})()"#,
        request_json, response_json, context_json
    );

    let result = runtime
        .execute_script("<handleResponse>", script)
        .map_err(|e| PostGateError::Plugin(format!("handleResponse script error: {}", e)))?;

    let resolved = resolve_with_event_loop(runtime, result)
        .await
        .map_err(|e| PostGateError::Plugin(format!("handleResponse promise error: {}", e)))?;

    let scope_storage = std::pin::pin!(deno_core::v8::HandleScope::new(runtime.v8_isolate()));
    let pin_scope = &scope_storage.init();
    let local = deno_core::v8::Local::new(pin_scope, resolved);

    if local.is_null_or_undefined() {
        return Ok(response);
    }

    let str_local =
        deno_core::v8::Local::<deno_core::v8::String>::try_from(local).map_err(|_| {
            PostGateError::Plugin("Plugin handleResponse did not return a JSON string".into())
        })?;

    let rust_str = str_local.to_rust_string_lossy(pin_scope);
    let modified: Option<PluginResponse> = serde_json::from_str(&rust_str)
        .map_err(|e| PostGateError::Plugin(format!("handleResponse JSON parse error: {}", e)))?;

    if let Some(response) = &modified {
        response.validate()?;
    }

    Ok(modified.unwrap_or(response))
}

async fn execute_on_unload(runtime: &mut JsRuntime) -> Result<()> {
    let script = r#"(async () => {
        const plugin = globalThis.__plugin;
        if (plugin && typeof plugin.onUnload === 'function') {
            await plugin.onUnload(globalThis.__pluginContext);
        }
    })()"#;
    let result = runtime
        .execute_script("<onUnload>", script)
        .map_err(|e| PostGateError::Plugin(format!("onUnload script error: {}", e)))?;
    resolve_with_event_loop(runtime, result)
        .await
        .map_err(|e| PostGateError::Plugin(format!("Plugin onUnload failed: {}", e)))?;
    Ok(())
}

async fn resolve_with_event_loop(
    runtime: &mut JsRuntime,
    value: deno_core::v8::Global<deno_core::v8::Value>,
) -> std::result::Result<deno_core::v8::Global<deno_core::v8::Value>, deno_core::error::CoreError> {
    let promise = runtime.resolve(value);
    runtime
        .with_event_loop_promise(promise, PollEventLoopOptions::default())
        .await
}

/// Preprocess ESM source code to make it compatible with our wrapper
/// Converts `export default` to an assignment to `__esm_default.value`
fn preprocess_esm(source: &str) -> String {
    // Replace `export default {` with `__esm_default.value = {`
    // This is a simple regex-based transformation
    let mut result = source.to_string();

    // Handle `export default {` (object literal)
    result = regex::Regex::new(r"export\s+default\s+\{")
        .unwrap()
        .replace_all(&result, "__esm_default.value = {")
        .to_string();

    // Handle `export default async function`
    result = regex::Regex::new(r"export\s+default\s+async\s+function\s*(\w*)")
        .unwrap()
        .replace_all(&result, "__esm_default.value = async function $1")
        .to_string();

    // Handle `export default function`
    result = regex::Regex::new(r"export\s+default\s+function\s*(\w*)")
        .unwrap()
        .replace_all(&result, "__esm_default.value = function $1")
        .to_string();

    // Handle `export default class`
    result = regex::Regex::new(r"export\s+default\s+class\s+(\w+)")
        .unwrap()
        .replace_all(&result, "__esm_default.value = class $1")
        .to_string();

    // Handle `export default <expression>` (must be last, most generic)
    // This catches things like `export default someVariable`
    result = regex::Regex::new(r"export\s+default\s+([^;\n{]+)")
        .unwrap()
        .replace_all(&result, "__esm_default.value = $1")
        .to_string();

    // Remove remaining ESM imports (including multi-line `import { ... } from '...'`)
    // Built-in @postgate/plugin-sdk helpers are exposed on `globalThis` & `PostGate`.
    result = regex::Regex::new(r#"(?s)import\s+(?:type\s+)?[\w*{}\s,$]+\s+from\s+['"][^'"]+['"]\s*;?\n?"#)
        .unwrap()
        .replace_all(&result, "// [import removed - using PostGate globals]\n")
        .to_string();

    // Also handle `import '...'` (side-effect imports)
    result = regex::Regex::new(r#"import\s+['"][^'"]+['"]\s*;?\n?"#)
        .unwrap()
        .replace_all(&result, "// [import removed]\n")
        .to_string();

    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preprocess_esm_strips_multiline_sdk_imports_and_rewrites_default_export() {
        let src = r#"
import {
  definePlugin,
  jsonResponse,
  parseFormBody,
} from '@postgate/plugin-sdk';

export default definePlugin({
  async handleRequest(req) {
    return jsonResponse({ ok: true });
  }
});
"#;
        let out = preprocess_esm(src);
        assert!(!out.contains("from '@postgate/plugin-sdk'"));
        assert!(out.contains("__esm_default.value = definePlugin({"));
    }

    #[tokio::test]
    async fn infinite_loop_plugin_terminates_isolate_and_recovers() {
        let dir = tempfile::tempdir().unwrap();
        let plugin_file = dir.path().join("index.js");
        std::fs::write(
            &plugin_file,
            r#"
import {
  definePlugin,
  jsonResponse,
  parseFormBody,
} from '@postgate/plugin-sdk';

export default definePlugin({
  async handleRequest(req) {
    if (req.path === '/hang') {
      while (true) {}
    }
    if (req.path === '/delay') {
      await new Promise((r) => setTimeout(r, 25));
      const form = parseFormBody('a=hello+world&b=2', false);
      return jsonResponse({ form });
    }
    return null;
  }
});
"#,
        )
        .unwrap();

        let pool = SqlitePool::connect("sqlite::memory:").await.unwrap();
        sqlx::query(
            "CREATE TABLE plugin_storage (plugin_id TEXT NOT NULL, key TEXT NOT NULL, value TEXT NOT NULL, updated_at INTEGER NOT NULL, PRIMARY KEY (plugin_id, key))",
        )
        .execute(&pool)
        .await
        .unwrap();

        let mut rt = PluginRuntime::new("test-hang".into(), plugin_file, Arc::new(DashMap::new()));
        rt.start(HashMap::new(), pool, None).await.unwrap();

        let mk_req = |path: &str| PluginRequest {
            id: "1".into(),
            method: "POST".into(),
            url: format!("http://example.com{path}"),
            host: "example.com".into(),
            path: path.into(),
            query: HashMap::new(),
            headers: HashMap::new(),
            body: None,
            body_base64: false,
            timestamp: 0,
        };
        let ctx = PluginRequestContext {
            rule_config: HashMap::new(),
            matched_pattern: "example.com".into(),
        };

        // 1. Infinite loop must be terminated by IsolateHandle on timeout
        let err = rt.handle_request(mk_req("/hang"), ctx.clone()).await;
        assert!(err.is_err());

        // 2. Isolate must recover and handle subsequent async setTimeout + URLSearchParams calls!
        let ok = rt
            .handle_request(mk_req("/delay"), ctx)
            .await
            .unwrap()
            .expect("jsonResponse");
        assert_eq!(ok.status, 200);
        assert!(ok.body.unwrap().contains(r#""a":"hello world""#));

        rt.stop().await.unwrap();
    }
}
