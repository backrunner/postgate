//! Deno Core ops for plugin runtime
//!
//! This module defines the custom ops (operations) that plugins can call
//! to interact with the host application. These ops are registered with
//! the Deno Core runtime and exposed to JavaScript code.

use crate::plugin::storage::PluginStorage;
use crate::plugin::types::{PluginPanel, PluginPanelRef, PluginResponse};
use dashmap::DashMap;
use deno_core::{extension, op2, OpState};
use deno_error::JsError;
use serde::Serialize;
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

/// Custom error type for plugin operations that implements JsErrorClass
#[derive(Debug, thiserror::Error, JsError)]
#[class(generic)]
pub enum PluginOpError {
    #[error("Storage error: {0}")]
    Storage(String),
    #[error("Plugin error: {0}")]
    Plugin(String),
}

/// Op state that is shared with all ops
pub struct PluginOpState {
    pub plugin_id: String,
    pub storage: PluginStorage,
    pub panels: Arc<DashMap<String, PluginPanel>>,
    pub app_handle: Option<tauri::AppHandle>,
}

fn panel_key(plugin_id: &str, panel_id: &str) -> String {
    format!("{plugin_id}\0{panel_id}")
}

// ============================================================================
// Console/Logging Ops
// ============================================================================

#[op2(fast)]
fn op_log(state: &mut OpState, #[string] level: String, #[string] message: String) {
    let op_state = state.borrow::<PluginOpState>();
    let plugin_id = &op_state.plugin_id;

    // Log to tracing
    match level.as_str() {
        "debug" => tracing::debug!("[plugin:{}] {}", plugin_id, message),
        "info" => tracing::info!("[plugin:{}] {}", plugin_id, message),
        "warn" => tracing::warn!("[plugin:{}] {}", plugin_id, message),
        "error" => tracing::error!("[plugin:{}] {}", plugin_id, message),
        _ => tracing::info!("[plugin:{}] {}", plugin_id, message),
    }
}

// ============================================================================
// Storage Ops
// ============================================================================

#[op2]
#[serde]
async fn op_storage_get(
    state: Rc<RefCell<OpState>>,
    #[string] key: String,
) -> Result<Option<serde_json::Value>, PluginOpError> {
    let storage = {
        let state = state.borrow();
        let op_state = state.borrow::<PluginOpState>();
        op_state.storage.clone()
    };

    storage
        .get(&key)
        .await
        .map_err(|e| PluginOpError::Storage(e.to_string()))
}

#[op2]
async fn op_storage_set(
    state: Rc<RefCell<OpState>>,
    #[string] key: String,
    #[serde] value: serde_json::Value,
) -> Result<(), PluginOpError> {
    let storage = {
        let state = state.borrow();
        let op_state = state.borrow::<PluginOpState>();
        op_state.storage.clone()
    };

    storage
        .set(&key, &value)
        .await
        .map_err(|e| PluginOpError::Storage(e.to_string()))
}

#[op2]
async fn op_storage_delete(
    state: Rc<RefCell<OpState>>,
    #[string] key: String,
) -> Result<bool, PluginOpError> {
    let storage = {
        let state = state.borrow();
        let op_state = state.borrow::<PluginOpState>();
        op_state.storage.clone()
    };

    storage
        .delete(&key)
        .await
        .map_err(|e| PluginOpError::Storage(e.to_string()))
}

#[op2]
async fn op_storage_has(
    state: Rc<RefCell<OpState>>,
    #[string] key: String,
) -> Result<bool, PluginOpError> {
    let storage = {
        let state = state.borrow();
        let op_state = state.borrow::<PluginOpState>();
        op_state.storage.clone()
    };

    storage
        .has(&key)
        .await
        .map_err(|e| PluginOpError::Storage(e.to_string()))
}

#[op2]
#[serde]
async fn op_storage_keys(state: Rc<RefCell<OpState>>) -> Result<Vec<String>, PluginOpError> {
    let storage = {
        let state = state.borrow();
        let op_state = state.borrow::<PluginOpState>();
        op_state.storage.clone()
    };

    storage
        .keys()
        .await
        .map_err(|e| PluginOpError::Storage(e.to_string()))
}

#[op2]
async fn op_storage_clear(state: Rc<RefCell<OpState>>) -> Result<(), PluginOpError> {
    let storage = {
        let state = state.borrow();
        let op_state = state.borrow::<PluginOpState>();
        op_state.storage.clone()
    };

    storage
        .clear()
        .await
        .map(|_| ())
        .map_err(|e| PluginOpError::Storage(e.to_string()))
}

// ============================================================================
// UI Ops
// ============================================================================

#[op2]
fn op_ui_register_panel(state: &mut OpState, #[serde] mut panel: PluginPanel) {
    use tauri::Emitter;
    let op_state = state.borrow::<PluginOpState>();
    panel.plugin_id = op_state.plugin_id.clone();
    op_state
        .panels
        .insert(panel_key(&op_state.plugin_id, &panel.id), panel.clone());

    // Emit to frontend via Tauri
    if let Some(ref app_handle) = op_state.app_handle {
        let _ = app_handle.emit("plugin:panel-registered", &panel);
    }
}

#[op2(fast)]
fn op_ui_unregister_panel(state: &mut OpState, #[string] panel_id: String) {
    use tauri::Emitter;
    let op_state = state.borrow::<PluginOpState>();
    op_state
        .panels
        .remove(&panel_key(&op_state.plugin_id, &panel_id));
    let panel_ref = PluginPanelRef {
        plugin_id: op_state.plugin_id.clone(),
        panel_id,
    };

    // Emit to frontend via Tauri
    if let Some(ref app_handle) = op_state.app_handle {
        let _ = app_handle.emit("plugin:panel-unregistered", &panel_ref);
    }
}

#[op2]
fn op_ui_toast(
    state: &mut OpState,
    #[string] message: String,
    #[string] toast_type: Option<String>,
) {
    use tauri::Emitter;
    let op_state = state.borrow::<PluginOpState>();

    // Emit to frontend via Tauri
    if let Some(ref app_handle) = op_state.app_handle {
        #[derive(Serialize)]
        struct ToastPayload {
            message: String,
            toast_type: Option<String>,
        }
        let _ = app_handle.emit(
            "plugin:toast",
            &ToastPayload {
                message: message.clone(),
                toast_type: toast_type.clone(),
            },
        );
    }
}

// ============================================================================
// Response Ops (for request/response handling)
// ============================================================================

#[op2]
fn op_resp_send(
    _state: &mut OpState,
    #[string] request_id: String,
    #[serde] response: Option<PluginResponse>,
) {
    let _ = (request_id, response);
}

#[op2]
fn op_resp_send_modified(
    _state: &mut OpState,
    #[string] request_id: String,
    #[serde] response: PluginResponse,
) {
    let _ = (request_id, response);
}

#[op2(fast)]
fn op_lifecycle_loaded(_state: &mut OpState) {}

#[op2(fast)]
fn op_lifecycle_error(_state: &mut OpState, #[string] _message: String) {}

#[op2]
async fn op_sleep(#[bigint] delay_ms: u64) {
    tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
}

// ============================================================================
// Extension definition using extension! macro
// ============================================================================

extension!(
    postgate_plugin,
    ops = [
        op_log,
        op_storage_get,
        op_storage_set,
        op_storage_delete,
        op_storage_has,
        op_storage_keys,
        op_storage_clear,
        op_ui_register_panel,
        op_ui_unregister_panel,
        op_ui_toast,
        op_resp_send,
        op_resp_send_modified,
        op_lifecycle_loaded,
        op_lifecycle_error,
        op_sleep,
    ],
);

/// JavaScript runtime code that sets up the plugin environment
pub const RUNTIME_JS: &str = r#"
// PostGate Plugin Runtime
// This code runs before any plugin code and sets up the global environment

const __safeStringify = (value) => {
  const seen = new WeakSet();
  try {
    return JSON.stringify(value, (_key, val) => {
      if (val instanceof Error) {
        return { name: val.name, message: val.message, stack: val.stack };
      }
      if (typeof val === 'bigint') {
        return val.toString() + 'n';
      }
      if (typeof val === 'object' && val !== null) {
        if (seen.has(val)) return '[Circular]';
        seen.add(val);
      }
      return val;
    });
  } catch (_) {
    try {
      return String(value);
    } catch (__) {
      return '[Unserializable]';
    }
  }
};

const __formatArg = (arg) => {
  if (arg instanceof Error) {
    return arg.stack || `${arg.name || 'Error'}: ${arg.message || ''}`;
  }
  if (typeof arg === 'string') return arg;
  if (typeof arg === 'object' && arg !== null) return __safeStringify(arg);
  return String(arg);
};

const formatLogArgs = (args) => args.map(__formatArg).join(' ');

// Console implementation
globalThis.console = {
  log: (...args) => Deno.core.ops.op_log('info', formatLogArgs(args)),
  info: (...args) => Deno.core.ops.op_log('info', formatLogArgs(args)),
  warn: (...args) => Deno.core.ops.op_log('warn', formatLogArgs(args)),
  error: (...args) => Deno.core.ops.op_log('error', formatLogArgs(args)),
  debug: (...args) => Deno.core.ops.op_log('debug', formatLogArgs(args)),
};

// Storage API
const storage = {
  get: async (key) => await Deno.core.ops.op_storage_get(key),
  set: async (key, value) => await Deno.core.ops.op_storage_set(key, value),
  delete: async (key) => await Deno.core.ops.op_storage_delete(key),
  has: async (key) => await Deno.core.ops.op_storage_has(key),
  keys: async () => await Deno.core.ops.op_storage_keys(),
  clear: async () => await Deno.core.ops.op_storage_clear(),
};

// Logger API
const createLogger = (_pluginId) => ({
  debug: (...args) => Deno.core.ops.op_log('debug', formatLogArgs(args)),
  info: (...args) => Deno.core.ops.op_log('info', formatLogArgs(args)),
  warn: (...args) => Deno.core.ops.op_log('warn', formatLogArgs(args)),
  error: (...args) => Deno.core.ops.op_log('error', formatLogArgs(args)),
});

// UI API
const ui = {
  registerPanel: (panel) => Deno.core.ops.op_ui_register_panel(panel),
  unregisterPanel: (panelId) => Deno.core.ops.op_ui_unregister_panel(panelId),
  toast: (message, type) => Deno.core.ops.op_ui_toast(message, type),
};

// Spec-compliant UTF-8 TextEncoder / TextDecoder (handles surrogate pairs & binary safely)
globalThis.TextEncoder = class TextEncoder {
  get encoding() { return 'utf-8'; }
  encode(input = '') {
    const str = String(input);
    const out = [];
    for (let i = 0; i < str.length; i++) {
      let code = str.charCodeAt(i);
      if (code >= 0xd800 && code <= 0xdbff && i + 1 < str.length) {
        const next = str.charCodeAt(i + 1);
        if (next >= 0xdc00 && next <= 0xdfff) {
          code = ((code - 0xd800) << 10) + (next - 0xdc00) + 0x10000;
          i++;
        } else {
          code = 0xfffd;
        }
      } else if (code >= 0xdc00 && code <= 0xdfff) {
        code = 0xfffd;
      }
      if (code <= 0x7f) {
        out.push(code);
      } else if (code <= 0x7ff) {
        out.push(0xc0 | (code >> 6), 0x80 | (code & 0x3f));
      } else if (code <= 0xffff) {
        out.push(0xe0 | (code >> 12), 0x80 | ((code >> 6) & 0x3f), 0x80 | (code & 0x3f));
      } else {
        out.push(
          0xf0 | (code >> 18),
          0x80 | ((code >> 12) & 0x3f),
          0x80 | ((code >> 6) & 0x3f),
          0x80 | (code & 0x3f)
        );
      }
    }
    return new Uint8Array(out);
  }
};

globalThis.TextDecoder = class TextDecoder {
  constructor(label = 'utf-8', options = {}) {
    const norm = String(label || 'utf-8').trim().toLowerCase();
    if (norm !== 'utf-8' && norm !== 'utf8') {
      throw new RangeError(`Unsupported encoding: ${label}`);
    }
    this.encoding = 'utf-8';
    this.fatal = Boolean(options && options.fatal);
    this.ignoreBOM = Boolean(options && options.ignoreBOM);
  }
  decode(input) {
    if (!input) return '';
    const arr = input instanceof Uint8Array
      ? input
      : ArrayBuffer.isView(input)
        ? new Uint8Array(input.buffer, input.byteOffset, input.byteLength)
        : new Uint8Array(input);
    let out = '';
    let i = 0;
    const failOrReplace = () => {
      if (this.fatal) throw new TypeError('Invalid UTF-8 byte sequence');
      out += '\uFFFD';
    };
    while (i < arr.length) {
      const b0 = arr[i];
      if (b0 < 0x80) {
        out += String.fromCharCode(b0);
        i++;
      } else if ((b0 & 0xe0) === 0xc0) {
        if (i + 1 >= arr.length || (arr[i + 1] & 0xc0) !== 0x80 || b0 < 0xc2) {
          failOrReplace();
          i++;
        } else {
          out += String.fromCharCode(((b0 & 0x1f) << 6) | (arr[i + 1] & 0x3f));
          i += 2;
        }
      } else if ((b0 & 0xf0) === 0xe0) {
        if (
          i + 2 >= arr.length ||
          (arr[i + 1] & 0xc0) !== 0x80 ||
          (arr[i + 2] & 0xc0) !== 0x80 ||
          (b0 === 0xe0 && arr[i + 1] < 0xa0) ||
          (b0 === 0xed && arr[i + 1] >= 0xa0)
        ) {
          failOrReplace();
          i++;
        } else {
          out += String.fromCharCode(
            ((b0 & 0x0f) << 12) | ((arr[i + 1] & 0x3f) << 6) | (arr[i + 2] & 0x3f)
          );
          i += 3;
        }
      } else if ((b0 & 0xf8) === 0xf0 && b0 <= 0xf4) {
        if (
          i + 3 >= arr.length ||
          (arr[i + 1] & 0xc0) !== 0x80 ||
          (arr[i + 2] & 0xc0) !== 0x80 ||
          (arr[i + 3] & 0xc0) !== 0x80 ||
          (b0 === 0xf0 && arr[i + 1] < 0x90) ||
          (b0 === 0xf4 && arr[i + 1] >= 0x90)
        ) {
          failOrReplace();
          i++;
        } else {
          const cp =
            ((b0 & 0x07) << 18) |
            ((arr[i + 1] & 0x3f) << 12) |
            ((arr[i + 2] & 0x3f) << 6) |
            (arr[i + 3] & 0x3f);
          const adj = cp - 0x10000;
          out += String.fromCharCode(0xd800 + (adj >> 10), 0xdc00 + (adj & 0x3ff));
          i += 4;
        }
      } else {
        failOrReplace();
        i++;
      }
    }
    if (!this.ignoreBOM && out.charCodeAt(0) === 0xfeff) {
      return out.slice(1);
    }
    return out;
  }
};

// Spec-compliant Base64 helpers (rejecting non-Latin1 code points > 0xFF)
const BASE64_CHARS = 'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/=';

globalThis.btoa = function(input) {
  const str = String(input);
  for (let i = 0; i < str.length; i++) {
    if (str.charCodeAt(i) > 0xff) {
      const err = new Error('InvalidCharacterError: String contains characters outside Latin1 range');
      err.name = 'InvalidCharacterError';
      throw err;
    }
  }
  let output = '';
  for (let i = 0; i < str.length; i += 3) {
    const a = str.charCodeAt(i);
    const hasB = i + 1 < str.length;
    const hasC = i + 2 < str.length;
    const b = hasB ? str.charCodeAt(i + 1) : 0;
    const c = hasC ? str.charCodeAt(i + 2) : 0;
    output += BASE64_CHARS[a >> 2];
    output += BASE64_CHARS[((a & 3) << 4) | (b >> 4)];
    output += hasB ? BASE64_CHARS[((b & 15) << 2) | (c >> 6)] : '=';
    output += hasC ? BASE64_CHARS[c & 63] : '=';
  }
  return output;
};

globalThis.atob = function(input) {
  const clean = String(input).replace(/[\t\n\f\r ]+/g, '');
  if (clean.length % 4 === 1) {
    const err = new Error('InvalidCharacterError: Invalid base64 string length');
    err.name = 'InvalidCharacterError';
    throw err;
  }
  const str = clean.replace(/=+$/, '');
  let output = '';
  for (let i = 0; i < str.length; i += 4) {
    const a = BASE64_CHARS.indexOf(str[i]);
    const b = BASE64_CHARS.indexOf(str[i + 1]);
    const c = i + 2 < str.length ? BASE64_CHARS.indexOf(str[i + 2]) : 64;
    const d = i + 3 < str.length ? BASE64_CHARS.indexOf(str[i + 3]) : 64;
    if (a < 0 || a >= 64 || b < 0 || b >= 64 || c < 0 || d < 0) {
      const err = new Error('InvalidCharacterError: Invalid base64 character');
      err.name = 'InvalidCharacterError';
      throw err;
    }
    output += String.fromCharCode((a << 2) | (b >> 4));
    if (c !== 64) output += String.fromCharCode(((b & 15) << 4) | (c >> 2));
    if (d !== 64) output += String.fromCharCode(((c & 3) << 6) | d);
  }
  return output;
};

// URLSearchParams implementation for form/query parsing
if (typeof globalThis.URLSearchParams === 'undefined') {
  const decodeComp = (s) => {
    const plusDecoded = String(s).replace(/\+/g, ' ');
    try {
      return decodeURIComponent(plusDecoded);
    } catch (_) {
      return plusDecoded;
    }
  };
  globalThis.URLSearchParams = class URLSearchParams {
    constructor(init = '') {
      this._list = [];
      if (!init) return;
      if (typeof init === 'string') {
        const q = init.startsWith('?') ? init.slice(1) : init;
        if (!q) return;
        for (const part of q.split('&')) {
          if (!part) continue;
          const eq = part.indexOf('=');
          if (eq === -1) {
            this._list.push([decodeComp(part), '']);
          } else {
            this._list.push([decodeComp(part.slice(0, eq)), decodeComp(part.slice(eq + 1))]);
          }
        }
      } else if (init instanceof URLSearchParams) {
        for (const [k, v] of init._list) this._list.push([k, v]);
      } else if (Array.isArray(init)) {
        for (const pair of init) {
          if (pair && pair.length >= 2) this._list.push([String(pair[0]), String(pair[1])]);
        }
      } else if (typeof init === 'object') {
        for (const k of Object.keys(init)) {
          this._list.push([String(k), String(init[k])]);
        }
      }
    }
    append(name, value) { this._list.push([String(name), String(value)]); }
    delete(name) {
      const n = String(name);
      this._list = this._list.filter(([k]) => k !== n);
    }
    get(name) {
      const n = String(name);
      const found = this._list.find(([k]) => k === n);
      return found ? found[1] : null;
    }
    getAll(name) {
      const n = String(name);
      return this._list.filter(([k]) => k === n).map(([, v]) => v);
    }
    has(name) {
      const n = String(name);
      return this._list.some(([k]) => k === n);
    }
    set(name, value) {
      const n = String(name);
      const v = String(value);
      let replaced = false;
      this._list = this._list.filter(([k], idx) => {
        if (k !== n) return true;
        if (!replaced) {
          this._list[idx] = [n, v];
          replaced = true;
          return true;
        }
        return false;
      });
      if (!replaced) this._list.push([n, v]);
    }
    forEach(cb, thisArg) {
      for (const [k, v] of this._list) cb.call(thisArg, v, k, this);
    }
    *entries() { for (const pair of this._list) yield [pair[0], pair[1]]; }
    *keys() { for (const [k] of this._list) yield k; }
    *values() { for (const [, v] of this._list) yield v; }
    [Symbol.iterator]() { return this.entries(); }
    toString() {
      const enc = (s) => encodeURIComponent(s).replace(/%20/g, '+');
      return this._list.map(([k, v]) => `${enc(k)}=${enc(v)}`).join('&');
    }
  };
}

// Real async timers backed by Tokio sleep (`op_sleep`)
const __timers = new Map();
let __timerId = 0;

globalThis.setTimeout = function(fn, delay = 0, ...args) {
  const id = ++__timerId;
  const ms = Math.max(0, Math.floor(Number(delay) || 0));
  __timers.set(id, true);
  Deno.core.ops.op_sleep(ms).then(() => {
    if (!__timers.has(id)) return;
    __timers.delete(id);
    if (typeof fn === 'function') fn(...args);
  });
  return id;
};

globalThis.clearTimeout = function(id) {
  __timers.delete(id);
};

globalThis.setInterval = function(fn, delay = 0, ...args) {
  const id = ++__timerId;
  const ms = Math.max(1, Math.floor(Number(delay) || 0));
  __timers.set(id, true);
  const tick = () => {
    Deno.core.ops.op_sleep(ms).then(() => {
      if (!__timers.has(id)) return;
      try {
        if (typeof fn === 'function') fn(...args);
      } finally {
        if (__timers.has(id)) tick();
      }
    });
  };
  tick();
  return id;
};

globalThis.clearInterval = function(id) {
  __timers.delete(id);
};

// Built-in @postgate/plugin-sdk helpers so unbundled ESM plugins work out of the box
const __bytesToBase64 = (bytes) => {
  let bin = '';
  for (let i = 0; i < bytes.length; i++) bin += String.fromCharCode(bytes[i]);
  return globalThis.btoa(bin);
};
const __base64ToBytes = (b64) => {
  const bin = globalThis.atob(b64);
  const out = new Uint8Array(bin.length);
  for (let i = 0; i < bin.length; i++) out[i] = bin.charCodeAt(i);
  return out;
};
const __dedupContentType = (headers, defaultType) => {
  const out = { ...(headers || {}) };
  const hasCt = Object.keys(out).some((k) => k.toLowerCase() === 'content-type');
  if (!hasCt) out['content-type'] = defaultType;
  return out;
};

globalThis.definePlugin = (plugin) => plugin;
globalThis.createResponse = (statusOrOptions, bodyArg, headersArg = {}) => {
  let status = 200;
  let headers = {};
  let body = undefined;
  if (typeof statusOrOptions === 'number') {
    status = statusOrOptions;
    body = bodyArg;
    headers = { ...(headersArg || {}) };
  } else {
    const opts = statusOrOptions || {};
    status = opts.status ?? 200;
    headers = { ...(opts.headers || {}) };
    body = opts.body;
  }
  if (body === undefined || body === null) {
    return { status, headers, body: null, bodyBase64: false };
  }
  if (typeof body === 'string') {
    return {
      status,
      headers: __dedupContentType(headers, 'text/plain; charset=utf-8'),
      body,
      bodyBase64: false,
    };
  }
  if (body instanceof Uint8Array) {
    return { status, headers, body: __bytesToBase64(body), bodyBase64: true };
  }
  return {
    status,
    headers: __dedupContentType(headers, 'application/json; charset=utf-8'),
    body: JSON.stringify(body),
    bodyBase64: false,
  };
};
globalThis.jsonResponse = (data, status = 200, headers = {}) => ({
  status,
  headers: __dedupContentType(headers, 'application/json; charset=utf-8'),
  body: JSON.stringify(data),
  bodyBase64: false,
});
globalThis.htmlResponse = (html, status = 200, headers = {}) => ({
  status,
  headers: __dedupContentType(headers, 'text/html; charset=utf-8'),
  body: html,
  bodyBase64: false,
});
globalThis.textResponse = (text, status = 200, headers = {}) => ({
  status,
  headers: __dedupContentType(headers, 'text/plain; charset=utf-8'),
  body: text,
  bodyBase64: false,
});
globalThis.redirectResponse = (url, status = 302) => ({
  status,
  headers: { location: url },
  body: null,
  bodyBase64: false,
});
globalThis.errorResponse = (message, status = 500) =>
  globalThis.jsonResponse({ error: message }, status);
const __extractBodyPair = (reqOrBody, isBase64 = false) => {
  if (reqOrBody && typeof reqOrBody === 'object' && 'body' in reqOrBody) {
    return {
      body: reqOrBody.body ?? null,
      isBase64: Boolean(reqOrBody.bodyBase64 ?? reqOrBody.body_base64),
    };
  }
  return { body: reqOrBody ?? null, isBase64: Boolean(isBase64) };
};
globalThis.decodeBody = (reqOrBody, isBase64 = false) => {
  const { body, isBase64: b64 } = __extractBodyPair(reqOrBody, isBase64);
  if (!body) return null;
  return b64 ? __base64ToBytes(body) : new globalThis.TextEncoder().encode(body);
};
globalThis.parseTextBody = (reqOrBody, isBase64 = false) => {
  const { body, isBase64: b64 } = __extractBodyPair(reqOrBody, isBase64);
  if (!body) return null;
  if (!b64) return body;
  try {
    return new globalThis.TextDecoder('utf-8', { fatal: false }).decode(__base64ToBytes(body));
  } catch (_) {
    return null;
  }
};
globalThis.parseJsonBody = (reqOrBody, isBase64 = false) => {
  const text = globalThis.parseTextBody(reqOrBody, isBase64);
  if (!text) return null;
  try {
    return JSON.parse(text);
  } catch (_) {
    return null;
  }
};
globalThis.parseFormBody = (reqOrBody, isBase64 = false) => {
  const text = globalThis.parseTextBody(reqOrBody, isBase64);
  if (text === null) return null;
  try {
    const params = new globalThis.URLSearchParams(text);
    const result = {};
    params.forEach((v, k) => { result[k] = v; });
    return result;
  } catch (_) {
    return null;
  }
};

// PostGate namespace for plugin APIs
globalThis.PostGate = {
  storage,
  ui,
  createLogger,
  definePlugin: globalThis.definePlugin,
  createResponse: globalThis.createResponse,
  jsonResponse: globalThis.jsonResponse,
  htmlResponse: globalThis.htmlResponse,
  textResponse: globalThis.textResponse,
  redirectResponse: globalThis.redirectResponse,
  errorResponse: globalThis.errorResponse,
  decodeBody: globalThis.decodeBody,
  parseTextBody: globalThis.parseTextBody,
  parseJsonBody: globalThis.parseJsonBody,
  parseFormBody: globalThis.parseFormBody,

  // Internal APIs used by the runtime
  _internal: {
    sendResponse: (requestId, response) => Deno.core.ops.op_resp_send(requestId, response),
    sendModifiedResponse: (requestId, response) => Deno.core.ops.op_resp_send_modified(requestId, response),
    pluginLoaded: () => Deno.core.ops.op_lifecycle_loaded(),
    pluginError: (message) => Deno.core.ops.op_lifecycle_error(message),
  },
};

// Helper to create plugin context
globalThis.PostGate.createContext = (config) => ({
  storage,
  logger: createLogger('plugin'),
  ui,
  config: config || {},
});
"#;
