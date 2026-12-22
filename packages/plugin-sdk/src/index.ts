/**
 * PostGate Plugin SDK
 *
 * This SDK provides TypeScript types and utilities for creating PostGate plugins.
 *
 * **Important**: Plugins run in an embedded V8 runtime (Deno Core), not Node.js.
 * The runtime provides global APIs via the `PostGate` namespace:
 * - `PostGate.storage` - Persistent key-value storage
 * - `PostGate.ui` - UI registration (panels, toasts)
 * - `PostGate.createLogger()` - Logging utilities
 */

export interface PostGatePlugin {
  /** Plugin name (must match npm package name without postgate-plugin- prefix) */
  name: string;

  /** Plugin version (semver) */
  version: string;

  /** Human-readable description */
  description?: string;

  /** Plugin author */
  author?: string;

  /** Called when the plugin is loaded */
  onLoad?(context: PluginContext): Promise<void>;

  /** Called when the plugin is unloaded */
  onUnload?(context: PluginContext): Promise<void>;

  /**
   * Handle an incoming request that matches this plugin's rule
   * Return a response to short-circuit the request, or null to pass through
   */
  handleRequest?(
    request: PluginRequest,
    context: RequestContext
  ): Promise<PluginResponse | null>;

  /**
   * Handle/modify a response before it's sent to the client
   * Return the (possibly modified) response
   */
  handleResponse?(
    request: PluginRequest,
    response: PluginResponse,
    context: RequestContext
  ): Promise<PluginResponse>;
}

export interface PluginContext {
  storage: PluginStorage;
  logger: PluginLogger;
  ui: PluginUI;
  config: Record<string, string>;
}

/** Context of `handleRequest` and `handleResponse`: the plugin context plus rule details */
export interface RequestContext extends PluginContext {
  ruleConfig: Record<string, unknown>;
  matchedPattern: string;
}

export interface PluginRequest {
  id: string;
  method: string;
  url: string;
  host: string;
  path: string;
  query: Record<string, string>;
  headers: Record<string, string>;
  body: string | null;
  /** CamelCase alias provided by the PostGate V8 runtime */
  bodyBase64?: boolean;
  /** Snake_case alias supported for backwards compatibility */
  body_base64: boolean;
  timestamp: number;
}

export interface PluginResponse {
  status: number;
  headers: Record<string, string>;
  body: string | null;
  /** CamelCase alias accepted by the PostGate V8 runtime */
  bodyBase64?: boolean;
  /** Snake_case alias supported for backwards compatibility */
  body_base64?: boolean;
}

export interface CreateResponseOptions {
  status?: number;
  headers?: Record<string, string>;
  body?: string | Uint8Array | object | null;
}

export interface PluginStorage {
  get<T = unknown>(key: string): Promise<T | null>;
  set<T = unknown>(key: string, value: T): Promise<void>;
  delete(key: string): Promise<boolean>;
  has(key: string): Promise<boolean>;
  keys(): Promise<string[]>;
  clear(): Promise<void>;
}

export interface PluginLogger {
  debug(message: string, ...args: unknown[]): void;
  info(message: string, ...args: unknown[]): void;
  warn(message: string, ...args: unknown[]): void;
  error(message: string, ...args: unknown[]): void;
}

export interface PluginUI {
  registerPanel(panel: UIPanel): void;
  unregisterPanel(id: string): void;
  toast(message: string, type?: "info" | "success" | "warning" | "error"): void;
}

export interface UIPanel {
  id: string;
  plugin_id?: string;
  title: string;
  icon?: string;
  content: UIPanelContent;
}

export type UIPanelContent =
  | { type: "html"; html: string }
  | { type: "iframe"; url: string };

// ============================================================================
// Helper functions
// ============================================================================

export function definePlugin(plugin: PostGatePlugin): PostGatePlugin {
  return plugin;
}

function ensureContentType(
  headers: Record<string, string>,
  defaultContentType: string
): Record<string, string> {
  const result = { ...headers };
  const hasContentType = Object.keys(result).some(
    (key) => key.toLowerCase() === "content-type"
  );
  if (!hasContentType) {
    result["content-type"] = defaultContentType;
  }
  return result;
}

/**
 * Helper to create a response (supports both `(status, body, headers)` and `({ status, body, headers })`)
 */
export function createResponse(options: CreateResponseOptions): PluginResponse;
export function createResponse(
  status: number,
  body: string | Uint8Array | object | null,
  headers?: Record<string, string>
): PluginResponse;
export function createResponse(
  statusOrOptions: number | CreateResponseOptions,
  bodyArg?: string | Uint8Array | object | null,
  headersArg: Record<string, string> = {}
): PluginResponse {
  let status = 200;
  let body: string | Uint8Array | object | null | undefined;
  let headers: Record<string, string>;

  if (typeof statusOrOptions === "number") {
    status = statusOrOptions;
    body = bodyArg;
    headers = { ...headersArg };
  } else {
    status = statusOrOptions.status ?? 200;
    body = statusOrOptions.body;
    headers = { ...(statusOrOptions.headers ?? {}) };
  }

  if (body === null || body === undefined) {
    return {
      status,
      headers,
      body: null,
      bodyBase64: false,
      body_base64: false,
    };
  }

  if (typeof body === "string") {
    const encoded = stringToBase64(body);
    return {
      status,
      headers: ensureContentType(headers, "text/plain; charset=utf-8"),
      body: encoded,
      bodyBase64: true,
      body_base64: true,
    };
  }

  if (body instanceof Uint8Array) {
    return {
      status,
      headers,
      body: uint8ArrayToBase64(body),
      bodyBase64: true,
      body_base64: true,
    };
  }

  const encoded = stringToBase64(JSON.stringify(body));
  return {
    status,
    headers: ensureContentType(headers, "application/json; charset=utf-8"),
    body: encoded,
    bodyBase64: true,
    body_base64: true,
  };
}

export function jsonResponse(
  data: unknown,
  status = 200,
  headers: Record<string, string> = {}
): PluginResponse {
  return createResponse(
    status,
    JSON.stringify(data),
    ensureContentType(headers, "application/json; charset=utf-8")
  );
}

export function htmlResponse(
  html: string,
  status = 200,
  headers: Record<string, string> = {}
): PluginResponse {
  return createResponse(
    status,
    html,
    ensureContentType(headers, "text/html; charset=utf-8")
  );
}

export function textResponse(
  text: string,
  status = 200,
  headers: Record<string, string> = {}
): PluginResponse {
  return createResponse(
    status,
    text,
    ensureContentType(headers, "text/plain; charset=utf-8")
  );
}

export function redirectResponse(
  url: string,
  status: 301 | 302 | 303 | 307 | 308 = 302
): PluginResponse {
  return {
    status,
    headers: { location: url },
    body: null,
    bodyBase64: false,
    body_base64: false,
  };
}

export function errorResponse(message: string, status = 500): PluginResponse {
  return jsonResponse({ error: message }, status);
}

type BodyInput =
  | Pick<PluginRequest, "body" | "bodyBase64" | "body_base64">
  | string
  | null
  | undefined;

function extractBodyAndEncoding(
  input: BodyInput,
  isBase64 = false
): { body: string | null; isBase64: boolean } {
  if (input && typeof input === "object" && "body" in input) {
    return {
      body: input.body ?? null,
      isBase64: Boolean(input.bodyBase64 ?? input.body_base64),
    };
  }
  return {
    body: typeof input === "string" ? input : null,
    isBase64: Boolean(isBase64),
  };
}

export function decodeBody(
  requestOrBody: BodyInput,
  isBase64 = false
): Uint8Array | null {
  const { body, isBase64: b64 } = extractBodyAndEncoding(
    requestOrBody,
    isBase64
  );
  if (!body) return null;
  try {
    return b64 ? base64ToUint8Array(body) : utf8Encode(body);
  } catch {
    return null;
  }
}

export function parseTextBody(
  requestOrBody: BodyInput,
  isBase64 = false
): string | null {
  const { body, isBase64: b64 } = extractBodyAndEncoding(
    requestOrBody,
    isBase64
  );
  if (!body) return null;
  if (!b64) return body;
  try {
    return base64ToString(body);
  } catch {
    return null;
  }
}

export function parseJsonBody<T = unknown>(
  requestOrBody: BodyInput,
  isBase64 = false
): T | null {
  const text = parseTextBody(requestOrBody, isBase64);
  if (!text) return null;
  try {
    return JSON.parse(text) as T;
  } catch {
    return null;
  }
}

export function parseFormBody(
  requestOrBody: BodyInput,
  isBase64 = false
): Record<string, string> | null {
  const text = parseTextBody(requestOrBody, isBase64);
  if (text === null) return null;

  try {
    const params = new URLSearchParams(text);
    const result: Record<string, string> = {};
    for (const [key, value] of params) {
      result[key] = value;
    }
    return result;
  } catch {
    return null;
  }
}

export function getResponseBodyText(response: PluginResponse): string | null {
  if (!response.body) return null;
  const isBase64 = Boolean(response.bodyBase64 ?? response.body_base64);
  return isBase64 ? base64ToString(response.body) : response.body;
}

export function getResponseBodyBytes(
  response: PluginResponse
): Uint8Array | null {
  if (!response.body) return null;
  const isBase64 = Boolean(response.bodyBase64 ?? response.body_base64);
  return isBase64
    ? base64ToUint8Array(response.body)
    : utf8Encode(response.body);
}

// ============================================================================
// Internal UTF-8 & Base64 utilities (no deprecated escape/unescape)
// ============================================================================

const BASE64_CHARS =
  "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/=";

function utf8Encode(str: string): Uint8Array {
  if (typeof TextEncoder !== "undefined") {
    return new TextEncoder().encode(str);
  }
  const out: number[] = [];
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
      out.push(
        0xe0 | (code >> 12),
        0x80 | ((code >> 6) & 0x3f),
        0x80 | (code & 0x3f)
      );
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

function utf8Decode(bytes: Uint8Array): string {
  if (typeof TextDecoder !== "undefined") {
    return new TextDecoder("utf-8", { fatal: false }).decode(bytes);
  }
  let out = "";
  for (let i = 0; i < bytes.length; i++) {
    out += String.fromCharCode(bytes[i]);
  }
  return out;
}

function stringToBase64(str: string): string {
  return uint8ArrayToBase64(utf8Encode(str));
}

function base64ToString(base64: string): string {
  return utf8Decode(base64ToUint8Array(base64));
}

export function uint8ArrayToBase64(bytes: Uint8Array): string {
  if (typeof btoa === "function") {
    const chunkSize = 0x8000;
    let binary = "";
    for (let offset = 0; offset < bytes.length; offset += chunkSize) {
      binary += String.fromCharCode(
        ...bytes.subarray(offset, offset + chunkSize)
      );
    }
    return btoa(binary);
  }
  let result = "";
  for (let i = 0; i < bytes.length; i += 3) {
    const a = bytes[i];
    const hasB = i + 1 < bytes.length;
    const hasC = i + 2 < bytes.length;
    const b = hasB ? bytes[i + 1] : 0;
    const c = hasC ? bytes[i + 2] : 0;
    result += BASE64_CHARS[a >> 2];
    result += BASE64_CHARS[((a & 3) << 4) | (b >> 4)];
    result += BASE64_CHARS[hasB ? ((b & 15) << 2) | (c >> 6) : 64];
    result += BASE64_CHARS[hasC ? c & 63 : 64];
  }
  return result;
}

export function base64ToUint8Array(base64: string): Uint8Array {
  const clean = base64.replace(/\s+/g, "");
  if (typeof atob === "function") {
    const binary = atob(clean);
    const bytes = new Uint8Array(binary.length);
    for (let i = 0; i < binary.length; i++) {
      bytes[i] = binary.charCodeAt(i);
    }
    return bytes;
  }
  const stripped = clean.replace(/=+$/, "");
  const bytes: number[] = [];
  for (let i = 0; i < stripped.length; i += 4) {
    const a = BASE64_CHARS.indexOf(stripped[i]);
    const b = BASE64_CHARS.indexOf(stripped[i + 1]);
    const c = i + 2 < stripped.length ? BASE64_CHARS.indexOf(stripped[i + 2]) : 64;
    const d = i + 3 < stripped.length ? BASE64_CHARS.indexOf(stripped[i + 3]) : 64;
    if (a < 0 || a >= 64 || b < 0 || b >= 64) break;
    bytes.push((a << 2) | (b >> 4));
    if (c >= 0 && c < 64) bytes.push(((b & 15) << 4) | (c >> 2));
    if (d >= 0 && d < 64) bytes.push(((c & 3) << 6) | d);
  }
  return new Uint8Array(bytes);
}

// ============================================================================
// Global type declarations for Deno Core runtime
// ============================================================================

declare global {
  const PostGate: {
    storage: PluginStorage;
    ui: PluginUI;
    createLogger: (pluginId?: string) => PluginLogger;
    createContext: (config?: Record<string, string>) => PluginContext;
    _internal: {
      sendResponse: (requestId: string, response: PluginResponse | null) => void;
      sendModifiedResponse: (requestId: string, response: PluginResponse) => void;
      pluginLoaded: () => void;
      pluginError: (message: string) => void;
    };
  };

  function btoa(str: string): string;
  function atob(str: string): string;
}
