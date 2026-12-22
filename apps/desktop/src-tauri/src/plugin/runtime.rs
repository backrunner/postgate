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
use futures_util::stream::{FuturesUnordered, StreamExt};
use sqlx::sqlite::SqlitePool;
use std::collections::HashMap;
use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;
use std::task::Poll;
use std::time::{Duration, Instant};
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

/// Cross-thread view of a plugin's V8 isolate, used to interrupt runaway code.
#[derive(Default)]
struct IsolateSlot {
    handle: parking_lot::Mutex<Option<deno_core::v8::IsolateHandle>>,
    /// When the plugin thread last entered V8; `None` while it is idle or every
    /// call is merely awaiting I/O or timers.
    entered_at: parking_lot::Mutex<Option<Instant>>,
}

impl IsolateSlot {
    fn terminate(&self) {
        if let Some(ref handle) = *self.handle.lock() {
            handle.terminate_execution();
        }
    }

    /// Terminate only if plugin code has been hogging the thread. A call that
    /// timed out while awaiting must not take down the calls running next to it.
    /// Returns `false` if V8 is busy but not (yet) considered stuck.
    fn terminate_if_stuck(&self) -> bool {
        // Hold the lock while terminating so `run` cannot leave V8 in between
        // and have the termination hit an unrelated later call.
        let entered_at = self.entered_at.lock();
        match *entered_at {
            Some(at) if at.elapsed() >= PLUGIN_CALL_TIMEOUT / 5 => {
                self.terminate();
                true
            }
            Some(_) => false,
            None => true,
        }
    }

    /// Run `f` in V8, keeping track of how long it has been executing.
    fn run<T>(&self, runtime: &mut JsRuntime, f: impl FnOnce(&mut JsRuntime) -> T) -> T {
        *self.entered_at.lock() = Some(Instant::now());
        let result = f(runtime);
        *self.entered_at.lock() = None;
        // A termination request belongs to the code that just returned.
        runtime.v8_isolate().cancel_terminate_execution();
        result
    }
}

fn handle_call_timeout(slot: &Arc<IsolateSlot>) {
    if !slot.terminate_if_stuck() {
        // The plugin thread only just became busy: check again in a moment.
        let slot = Arc::clone(slot);
        tokio::spawn(async move {
            tokio::time::sleep(PLUGIN_CALL_TIMEOUT / 5).await;
            slot.terminate_if_stuck();
        });
    }
}

/// Where the result of an in-flight hook goes.
enum Responder {
    Request(oneshot::Sender<Result<Option<PluginResponse>>>),
    Response {
        original: PluginResponse,
        respond_to: oneshot::Sender<Result<PluginResponse>>,
    },
}

impl Responder {
    fn hook(&self) -> &'static str {
        match self {
            Self::Request(_) => "handleRequest",
            Self::Response { .. } => "handleResponse",
        }
    }

    fn is_closed(&self) -> bool {
        match self {
            Self::Request(respond_to) => respond_to.is_closed(),
            Self::Response { respond_to, .. } => respond_to.is_closed(),
        }
    }

    async fn closed(&mut self) {
        match self {
            Self::Request(respond_to) => respond_to.closed().await,
            Self::Response { respond_to, .. } => respond_to.closed().await,
        }
    }

    fn send(self, result: Result<Option<PluginResponse>>) {
        match self {
            Self::Request(respond_to) => {
                let _ = respond_to.send(result);
            }
            Self::Response {
                original,
                respond_to,
            } => {
                let _ = respond_to.send(result.map(|modified| modified.unwrap_or(original)));
            }
        }
    }
}

type HookResult =
    std::result::Result<deno_core::v8::Global<deno_core::v8::Value>, Box<deno_core::error::JsError>>;

/// Wait for a hook's promise, giving up once its caller has timed out.
async fn await_hook(
    mut responder: Responder,
    promise: impl Future<Output = HookResult>,
) -> Option<(Responder, HookResult)> {
    tokio::select! {
        biased;
        result = promise => Some((responder, result)),
        _ = responder.closed() => None,
    }
}

/// Next thing for the plugin thread to do. Only one exists at a time, on the
/// stack, so its size does not matter.
#[allow(clippy::large_enum_variant)]
enum Step {
    Call(JsCall),
    Finished(Responder, HookResult),
    EventLoopError(deno_core::error::CoreError),
    Unload,
    Closed,
}

/// Cloneable, lock-free handle to invoke a loaded plugin without holding
/// `PluginManager` or `runtimes` `RwLock` guards across `.await` points.
#[derive(Clone)]
pub struct PluginCallHandle {
    call_tx: mpsc::UnboundedSender<JsCall>,
    isolate_slot: Arc<IsolateSlot>,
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
                handle_call_timeout(&self.isolate_slot);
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
                handle_call_timeout(&self.isolate_slot);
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
    isolate_slot: Arc<IsolateSlot>,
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
            isolate_slot: Arc::default(),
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
        let isolate_slot = Arc::new(IsolateSlot::default());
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
                isolate_slot.terminate();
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
        isolate_slot: Arc<IsolateSlot>,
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
            *isolate_slot.handle.lock() = Some(runtime.v8_isolate().thread_safe_handle());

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

            // Hooks run concurrently on the JS event loop: a hook awaiting a timer
            // or storage does not hold up the others. Polling the event loop here
            // also keeps timers started by `onLoad` running between calls.
            let mut pending = FuturesUnordered::new();
            let mut shutdown = None;

            loop {
                let step = std::future::poll_fn(|cx| {
                    while let Poll::Ready(Some(done)) = pending.poll_next_unpin(cx) {
                        if let Some((responder, result)) = done {
                            return Poll::Ready(Step::Finished(responder, result));
                        }
                    }
                    match shutdown.as_mut() {
                        // Let in-flight hooks finish before `onUnload`, within reason.
                        Some((_, deadline)) => {
                            let deadline: &mut std::pin::Pin<Box<tokio::time::Sleep>> = deadline;
                            if pending.is_empty() || deadline.as_mut().poll(cx).is_ready() {
                                return Poll::Ready(Step::Unload);
                            }
                        }
                        None => {
                            if let Poll::Ready(call) = call_rx.poll_recv(cx) {
                                return Poll::Ready(call.map_or(Step::Closed, Step::Call));
                            }
                        }
                    }
                    match isolate_slot.run(&mut runtime, |runtime| {
                        runtime.poll_event_loop(cx, PollEventLoopOptions::default())
                    }) {
                        Poll::Ready(Err(error)) => Poll::Ready(Step::EventLoopError(error)),
                        _ => Poll::Pending,
                    }
                })
                .await;

                let (responder, script) = match step {
                    Step::Call(JsCall::HandleRequest { request, context, respond_to }) => (
                        Responder::Request(respond_to),
                        hook_script("handleRequest", &request, None, &context),
                    ),
                    Step::Call(JsCall::HandleResponse { request, response, context, respond_to }) => {
                        let script = hook_script("handleResponse", &request, Some(&response), &context);
                        (Responder::Response { original: response, respond_to }, script)
                    }
                    Step::Call(JsCall::Shutdown { respond_to }) => {
                        let deadline = Box::pin(tokio::time::sleep(PLUGIN_SHUTDOWN_TIMEOUT / 2));
                        shutdown = Some((respond_to, deadline));
                        continue;
                    }
                    Step::Finished(responder, result) => {
                        let hook = responder.hook();
                        let result = result
                            .map_err(|e| PostGateError::Plugin(format!("{hook} promise error: {e}")))
                            .and_then(|value| read_hook_result(&mut runtime, hook, value));
                        responder.send(result);
                        continue;
                    }
                    Step::EventLoopError(error) => {
                        tracing::warn!("[plugin:{}] Uncaught error: {}", plugin_id, error);
                        continue;
                    }
                    Step::Unload => {
                        let result = tokio::time::timeout(
                            PLUGIN_SHUTDOWN_TIMEOUT,
                            execute_on_unload(&mut runtime),
                        )
                        .await
                        .unwrap_or_else(|_| {
                            Err(PostGateError::Plugin("Plugin onUnload timed out".into()))
                        });
                        if let Some((respond_to, _)) = shutdown.take() {
                            let _ = respond_to.send(result);
                        }
                        break;
                    }
                    Step::Closed => break,
                };

                // The caller timed out while this call was queued.
                if responder.is_closed() {
                    continue;
                }
                let hook = responder.hook();
                let started = script.and_then(|script| {
                    isolate_slot
                        .run(&mut runtime, |runtime| {
                            runtime.execute_script(format!("<{hook}>"), script)
                        })
                        .map_err(|e| PostGateError::Plugin(format!("{hook} script error: {e}")))
                });
                match started {
                    Ok(value) => {
                        let promise = runtime.resolve(value);
                        pending.push(await_hook(responder, promise));
                    }
                    Err(error) => responder.send(Err(error)),
                }
            }

            *isolate_slot.handle.lock() = None;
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
                        self.isolate_slot.terminate();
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

/// Build the script that invokes `plugin[hook]` and resolves to a JSON string,
/// or `null` when the plugin has nothing to change.
fn hook_script(
    hook: &str,
    request: &PluginRequest,
    response: Option<&PluginResponse>,
    context: &PluginRequestContext,
) -> Result<String> {
    let to_json = |what: &str, value: serde_json::Result<String>| {
        value.map_err(|e| PostGateError::Plugin(format!("Serialize {what} failed: {e}")))
    };
    let request_json = to_json("request", serde_json::to_string(request))?;
    let response_json = to_json("response", serde_json::to_string(&response))?;
    let context_json = to_json("context", serde_json::to_string(context))?;

    Ok(format!(
        r#"(async () => {{
            const plugin = globalThis.__plugin;
            if (!plugin || typeof plugin.{hook} !== 'function') return null;
            const withBodyAlias = (message) => message && Object.defineProperty(message, 'body_base64', {{
                get() {{ return this.bodyBase64; }},
                set(v) {{ this.bodyBase64 = Boolean(v); }},
                configurable: true,
            }});
            const req = withBodyAlias({request_json});
            const res = withBodyAlias({response_json});
            const ctx = {{
                ...globalThis.__pluginContext,
                ...{context_json},
                logger: PostGate.createLogger('request'),
            }};
            const result = await (res ? plugin.{hook}(req, res, ctx) : plugin.{hook}(req, ctx));
            if (!result) return null;
            const out = typeof result === 'object' ? {{ ...result }} : result;
            if (out && typeof out === 'object' && 'body_base64' in out) {{
                out.bodyBase64 = Boolean(out.body_base64);
                delete out.body_base64;
            }}
            return JSON.stringify(out);
        }})()"#
    ))
}

/// Decode the JSON string a hook resolved to.
fn read_hook_result(
    runtime: &mut JsRuntime,
    hook: &str,
    value: deno_core::v8::Global<deno_core::v8::Value>,
) -> Result<Option<PluginResponse>> {
    let scope_storage = std::pin::pin!(deno_core::v8::HandleScope::new(runtime.v8_isolate()));
    let pin_scope = &scope_storage.init();
    let local = deno_core::v8::Local::new(pin_scope, value);

    if local.is_null_or_undefined() {
        return Ok(None);
    }

    let str_local =
        deno_core::v8::Local::<deno_core::v8::String>::try_from(local).map_err(|_| {
            PostGateError::Plugin(format!("Plugin {hook} did not return a JSON string"))
        })?;

    let rust_str = str_local.to_rust_string_lossy(pin_scope);
    let response: Option<PluginResponse> = serde_json::from_str(&rust_str)
        .map_err(|e| PostGateError::Plugin(format!("{hook} JSON parse error: {e}")))?;

    if let Some(response) = &response {
        response.validate()?;
    }

    Ok(response)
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

/// Rewrite export lists, which is how tsup/esbuild/rollup emit every export:
/// `export { plugin as default, helper };`. The default export is assigned after
/// the rest of the module has run; other exports have no consumer.
fn rewrite_export_lists(source: &str) -> String {
    let mut default_export = None;
    let rewritten = regex::Regex::new(
        r#"(?m)(^|[;}])([ \t]*)export\s*\{([^{}]*)\}(\s*from\s*['"][^'"]*['"])?[ \t]*;?"#,
    )
    .unwrap()
    .replace_all(source, |captures: &regex::Captures| {
        // Re-exports need a module loader; keep them so loading fails loudly.
        if captures.get(4).is_some() {
            return captures[0].to_string();
        }
        for item in captures[3].split(',') {
            let mut words = item.split_whitespace();
            if let (Some(local), Some("as"), Some("default")) =
                (words.next(), words.next(), words.next())
            {
                default_export = Some(local.to_string());
            }
        }
        format!("{}{}", &captures[1], &captures[2])
    })
    .to_string();

    let rewritten = regex::Regex::new(
        r"(?m)^([ \t]*)export\s+((?:const|let|var|class|function|async\s+function)\b)",
    )
    .unwrap()
    .replace_all(&rewritten, "$1$2")
    .to_string();

    match default_export {
        Some(local) => format!("{rewritten}\n;__esm_default.value = {local};\n"),
        None => rewritten,
    }
}

/// Preprocess ESM source code to make it compatible with our wrapper
/// Converts `export default` to an assignment to `__esm_default.value`
fn preprocess_esm(source: &str) -> String {
    let source = rewrite_export_lists(source);
    // Replace `export default {` with `__esm_default.value = {`
    // This is a simple regex-based transformation
    let mut result = source;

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

    async fn start_plugin(source: &str) -> (tempfile::TempDir, PluginRuntime) {
        let dir = tempfile::tempdir().unwrap();
        let plugin_file = dir.path().join("index.js");
        std::fs::write(&plugin_file, source).unwrap();
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        PluginStorage::init_table(&pool).await.unwrap();
        let mut runtime =
            PluginRuntime::new("test".into(), plugin_file, Arc::new(DashMap::new()));
        runtime
            .start(HashMap::from([("greeting".into(), "hi".into())]), pool, None)
            .await
            .unwrap();
        (dir, runtime)
    }

    async fn call(runtime: &PluginRuntime, path: &str) -> Result<Option<PluginResponse>> {
        let request = PluginRequest {
            id: "1".into(),
            method: "GET".into(),
            url: format!("http://example.com{path}"),
            host: "example.com".into(),
            path: path.into(),
            query: HashMap::new(),
            headers: HashMap::new(),
            body: None,
            body_base64: false,
            timestamp: 0,
        };
        let context = PluginRequestContext {
            rule_config: HashMap::new(),
            matched_pattern: "example.com".into(),
        };
        runtime.handle_request(request, context).await
    }

    #[tokio::test]
    async fn slow_hooks_run_concurrently_and_do_not_time_out_in_the_queue() {
        // 20 x 150 ms is far beyond the 500 ms test timeout when run serially.
        let (_dir, mut runtime) = start_plugin(
            r#"module.exports = {
                async handleRequest(req) {
                    await new Promise((r) => setTimeout(r, 150));
                    return textResponse(req.path);
                }
            };"#,
        )
        .await;

        let paths: Vec<String> = (0..20).map(|i| format!("/{i}")).collect();
        let results =
            futures_util::future::join_all(paths.iter().map(|path| call(&runtime, path))).await;
        for (path, result) in paths.iter().zip(results) {
            assert_eq!(result.unwrap().unwrap().body.as_deref(), Some(path.as_str()));
        }
        runtime.stop().await.unwrap();
    }

    #[tokio::test]
    async fn timed_out_await_does_not_disturb_other_hooks() {
        let (_dir, mut runtime) = start_plugin(
            r#"module.exports = {
                async handleRequest(req) {
                    if (req.path === '/never') await new Promise(() => {});
                    if (req.path === '/reject') Promise.reject(new Error('unhandled'));
                    await new Promise((r) => setTimeout(r, 300));
                    return textResponse('ok');
                }
            };"#,
        )
        .await;

        let late = async {
            tokio::time::sleep(Duration::from_millis(350)).await;
            call(&runtime, "/late").await
        };
        let (never, late, rejecting) =
            tokio::join!(call(&runtime, "/never"), late, call(&runtime, "/reject"));
        assert!(never.is_err());
        assert!(late.unwrap().is_some());
        assert!(rejecting.unwrap().is_some());
        runtime.stop().await.unwrap();
    }

    #[tokio::test]
    async fn loop_after_await_is_terminated_and_runtime_recovers() {
        let (_dir, mut runtime) = start_plugin(
            r#"module.exports = {
                async handleRequest(req) {
                    if (req.path === '/hang') {
                        // Become stuck only shortly before the call times out.
                        await new Promise((r) => setTimeout(r, 450));
                        while (true) {}
                    }
                    return textResponse('ok');
                }
            };"#,
        )
        .await;

        assert!(call(&runtime, "/hang").await.is_err());
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(call(&runtime, "/ok").await.unwrap().is_some());
        runtime.stop().await.unwrap();
    }

    #[tokio::test]
    async fn on_load_timers_keep_running_between_calls() {
        let (_dir, mut runtime) = start_plugin(
            r#"let ticks = 0;
            module.exports = {
                onLoad() { setInterval(() => { ticks++; }, 10); },
                handleRequest() { return textResponse(String(ticks)); }
            };"#,
        )
        .await;

        tokio::time::sleep(Duration::from_millis(200)).await;
        let ticks: u32 = call(&runtime, "/")
            .await
            .unwrap()
            .unwrap()
            .body
            .unwrap()
            .parse()
            .unwrap();
        assert!(ticks >= 3, "only {ticks} ticks");
        runtime.stop().await.unwrap();
    }

    #[tokio::test]
    async fn hooks_receive_storage_config_and_ui() {
        let (_dir, mut runtime) = start_plugin(
            r#"module.exports = {
                async handleRequest(req, ctx) {
                    await ctx.storage.set('seen', req.path);
                    return jsonResponse({
                        seen: await ctx.storage.get('seen'),
                        greeting: ctx.config.greeting,
                        ui: typeof ctx.ui.toast,
                        pattern: ctx.matchedPattern,
                    });
                }
            };"#,
        )
        .await;

        let body = call(&runtime, "/x").await.unwrap().unwrap().body.unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&body).unwrap(),
            serde_json::json!({
                "seen": "/x", "greeting": "hi", "ui": "function", "pattern": "example.com"
            })
        );
        runtime.stop().await.unwrap();
    }

    #[tokio::test]
    async fn loads_bundler_style_export_lists() {
        // Shape of `tsup --format esm` / rollup output.
        let (_dir, mut runtime) = start_plugin(
            r#"// src/index.ts
import { definePlugin, textResponse } from "@postgate/plugin-sdk";
export const VERSION = "1";
var src_default = definePlugin({
  handleRequest() {
    return textResponse(VERSION);
  }
});
function helper() {}
export {
  src_default as default,
  helper
};
"#,
        )
        .await;
        let response = call(&runtime, "/").await.unwrap().unwrap();
        assert_eq!(response.body.as_deref(), Some("1"));
        runtime.stop().await.unwrap();
    }

    #[test]
    fn export_lists_handle_minified_output_and_keep_reexports() {
        let out = preprocess_esm("var a={};export{a as default,b as c};");
        assert!(!out.contains("export"));
        assert!(out.trim_end().ends_with("__esm_default.value = a;"));

        let reexport = "export { default } from './plugin.js';";
        assert_eq!(preprocess_esm(reexport), reexport);
    }
}
