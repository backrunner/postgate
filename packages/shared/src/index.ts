/**
 * Shared types and utilities for PostGate
 * Aligned with the authoritative Rust serde definitions in `apps/desktop/src-tauri/src`.
 */

// ============================================================================
// Protocol & Proxy Types
// ============================================================================

export type Protocol = "http1" | "http2" | "quic" | "websocket" | "sse";

export type ProxyStatus =
  | "stopped"
  | "starting"
  | "running"
  | "stopping"
  | "error";

export interface ProxyConfig {
  port: number;
  enableHttp2: boolean;
  enableQuic: boolean;
  quicPort: number | null;
  debugPort?: number;
  allowLan?: boolean;
}

export interface ProxyStatusResponse {
  status: ProxyStatus;
  port: number;
  error: string | null;
  config?: ProxyConfig | null;
  persistenceEnabled?: boolean;
}

// ============================================================================
// Request & Capture Types
// ============================================================================

export interface TlsInfo {
  version: string;
  cipher: string;
  serverName: string;
}

export interface RequestTiming {
  ruleMatchMs?: number | null;
  connectMs?: number | null;
  waitMs?: number | null;
  receiveMs?: number | null;
  totalMs?: number | null;
  connectionReused?: boolean | null;
}

export interface CapturedRequest {
  id: string;
  timestamp: number;
  method: string;
  url: string;
  host: string;
  path: string;
  requestHeaders: Record<string, string>;
  requestBody: Uint8Array | null;
  responseStatus: number | null;
  responseHeaders: Record<string, string> | null;
  responseBody: Uint8Array | null;
  durationMs: number | null;
  matchedRules: string[];
  protocol: Protocol;
  tlsInfo: TlsInfo | null;
  contentType: string | null;
  requestSize: number;
  responseSize: number | null;
  remoteAddr?: string | null;
  error?: string | null;
  timing?: RequestTiming | null;
}

export interface CapturedRequestEvent {
  id: string;
  eventType: "started" | "response_received" | "completed" | "error";
  data: Partial<CapturedRequest>;
}

// ============================================================================
// Rule Types (matching `rules/types.rs` serde representation)
// ============================================================================

export interface RuleGroup {
  id: string;
  name: string;
  folder?: string | null;
  enabled: boolean;
  priority: number;
  rules: Rule[];
  rawContent: string;
  createdAt: number;
  updatedAt: number;
}

export interface Rule {
  id: string;
  pattern: Pattern;
  filters?: RuleFilters;
  actions: RuleAction[];
  enabled: boolean;
  priority: number;
  rawLine: string;
}

export type Pattern =
  | { type: "Exact"; value: string }
  | { type: "Wildcard"; value: string }
  | { type: "Regex"; value: string }
  | { type: "PathPrefix"; value: string }
  | { type: "Domain"; value: string }
  | {
      type: "Url";
      protocol?: string;
      host: string;
      path?: string;
    }
  | {
      type: "NoSchema";
      host: string;
      path?: string;
    }
  | { type: "Port"; value: number }
  | { type: "All" };

export interface RuleFilters {
  methods: string[];
  protocols: string[];
  ports: number[];
  headers: Record<string, string>;
  contentTypes: string[];
  exclude: string[];
  include: string[];
  clientIps: string[];
  hosts: string[];
  statusCodes: number[];
}

export type RuleAction =
  | { type: "Host"; target: string }
  | { type: "Proxy"; url: string; auth?: { username: string; password: string } | null }
  | { type: "Pac"; url: string }
  | { type: "File"; path: string }
  | { type: "RawFile"; path: string }
  | { type: "Tpl"; path: string }
  | { type: "Redirect"; url: string; status: number }
  | { type: "StatusCode"; code: number }
  | { type: "RequestHeaders"; modifications: HeaderModifications }
  | { type: "ResponseHeaders"; modifications: HeaderModifications }
  | { type: "RequestBody"; content: BodyContent }
  | { type: "ResponseBody"; content: BodyContent }
  | { type: "Json"; value: unknown }
  | { type: "HtmlAppend"; content: BodyContent }
  | { type: "HtmlPrepend"; content: BodyContent }
  | { type: "HtmlBody"; content: BodyContent }
  | { type: "JsAppend"; content: BodyContent }
  | { type: "JsPrepend"; content: BodyContent }
  | { type: "JsBody"; content: BodyContent }
  | { type: "CssAppend"; content: BodyContent }
  | { type: "CssPrepend"; content: BodyContent }
  | { type: "CssBody"; content: BodyContent }
  | { type: "Delay"; request_ms: number | null; response_ms: number | null }
  | { type: "Speed"; kbps: number }
  | { type: "PathReplace"; pattern: string; replacement: string }
  | { type: "Method"; method: string }
  | { type: "RequestCors"; origin: string | null; credentials: boolean }
  | {
      type: "ResponseCors";
      origin: string | null;
      methods: string | null;
      headers: string | null;
      credentials: boolean;
    }
  | { type: "Debug"; enabled: boolean }
  | { type: "Plugin"; name: string; config: Record<string, unknown> }
  | { type: "Enable"; features: string[] }
  | { type: "Disable"; features: string[] }
  | { type: "Log"; prefix: string | null }
  | { type: string; [key: string]: unknown };

export interface HeaderModifications {
  set: Record<string, string>;
  remove: string[];
  append: Record<string, string>;
}

export type BodyContent =
  | { type: "Inline"; value: string }
  | { type: "File"; path: string }
  | { type: "ValueRef"; name: string };

// ============================================================================
// Replay Types (matching `replay/types.rs`)
// ============================================================================

export interface SavedRequest {
  id: string;
  name: string;
  collection_id: string | null;
  method: string;
  url: string;
  headers: KeyValuePair[];
  query_params: KeyValuePair[];
  body: RequestBody;
  created_at: number;
  updated_at: number;
}

export interface KeyValuePair {
  key: string;
  value: string;
  enabled: boolean;
  description?: string;
}

export type RequestBody =
  | { type: "none" }
  | { type: "raw"; content: string; contentType: string }
  | { type: "json"; content: string }
  | { type: "form-data"; fields: FormDataItem[] }
  | { type: "x-www-form-urlencoded"; fields: KeyValuePair[] }
  | { type: "binary"; fileName?: string; data?: string };

export interface FormDataItem {
  key: string;
  value: string;
  type: "text" | "file";
  enabled: boolean;
  fileName?: string;
  contentType?: string;
}

export interface ReplayResponse {
  status: number;
  statusText: string;
  headers: Record<string, string>;
  body: string | null;
  bodyIsBase64: boolean;
  bodySize: number;
  durationMs: number;
  contentType: string | null;
}

export interface Collection {
  id: string;
  name: string;
  description?: string;
  parent_id: string | null;
  sort_order: number;
  created_at: number;
  updated_at: number;
}

// ============================================================================
// Debug Types (matching `debug/types.rs`)
// ============================================================================

export interface DebugSession {
  id: string;
  url: string;
  title: string | null;
  user_agent: string | null;
  connected_at: number;
  last_activity: number;
  is_connected: boolean;
  cdp_enabled: boolean;
  webSocketDebuggerUrl: string;
}

export type ConsoleLevel =
  | "log"
  | "info"
  | "warn"
  | "error"
  | "debug"
  | "trace"
  | "clear";

export type ConsoleMethod =
  | ConsoleLevel
  | "assert"
  | "count"
  | "countReset"
  | "group"
  | "groupCollapsed"
  | "groupEnd"
  | "table"
  | "time"
  | "timeEnd"
  | "timeLog";

export interface ConsoleArg {
  type:
    | "string"
    | "number"
    | "boolean"
    | "null"
    | "undefined"
    | "object"
    | "array"
    | "function"
    | "symbol"
    | "bigint"
    | "date"
    | "regexp"
    | "error"
    | "element"
    | "circular"
    | "truncated"
    | "unknown";
  value?: unknown;
}

export interface ConsoleLog {
  id: string;
  session_id: string;
  level: ConsoleLevel;
  args: ConsoleArg[];
  timestamp: number;
  stack_trace: string | null;
  source_url: string | null;
  line_number: number | null;
  column_number: number | null;
}

// ============================================================================
// Plugin & Certificate Types
// ============================================================================

export interface PluginInfo {
  id: string;
  name: string;
  version: string;
  description: string | null;
  author: string | null;
  path: string;
  entry: string;
  enabled: boolean;
  loaded: boolean;
}

export interface CertificateInfo {
  installed: boolean;
  pem: string;
  fingerprint?: string;
  validFrom?: string;
  validTo?: string;
}

// ============================================================================
// Filter & Utility Types
// ============================================================================

export interface FilterOptions {
  search: string;
  methods: string[];
  statusCodes: string[];
  contentTypes: string[];
  hosts: string[];
  hasRules: boolean | null;
  protocols: Protocol[];
}

export type DeepPartial<T> = {
  [P in keyof T]?: T[P] extends object ? DeepPartial<T[P]> : T[P];
};

export type Result<T, E = Error> =
  | { ok: true; value: T }
  | { ok: false; error: E };
