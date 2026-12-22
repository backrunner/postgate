// Debug store for managing frontend debugging state

import { create } from "zustand";
import { invoke } from "@tauri-apps/api/core";
import { listen, UnlistenFn } from "@tauri-apps/api/event";
import { useProxyStore } from "./proxy";

// Types matching Rust backend

export type ConsoleLevel = "log" | "info" | "warn" | "error" | "debug" | "trace" | "clear";

export interface ConsoleArg {
  type: "string" | "number" | "boolean" | "null" | "undefined" | "object" | "array" | "function" | "symbol" | "bigint" | "date" | "regexp" | "error" | "element" | "circular" | "truncated" | "unknown";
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

export interface PageError {
  id: string;
  session_id: string;
  error_type: string;
  message: string;
  stack: string | null;
  source_url: string | null;
  line_number: number | null;
  column_number: number | null;
  timestamp: number;
}

export interface PageNetworkRequest {
  id: string;
  session_id: string;
  method: string;
  url: string;
  request_headers: Record<string, string>;
  request_body: string | null;
  status: number | null;
  response_headers: Record<string, string> | null;
  response_body: string | null;
  duration_ms: number | null;
  timestamp: number;
  initiator: string | null;
}

export interface DebugStatus {
  is_running: boolean;
  port: number;
  session_count: number;
  total_logs: number;
}

interface DebugState {
  // Server status
  status: DebugStatus;
  isLoading: boolean;
  error: string | null;

  // Sessions
  sessions: DebugSession[];
  selectedSessionId: string | null;

  // Console logs
  logs: ConsoleLog[];
  filteredLogs: ConsoleLog[];
  levelFilter: ConsoleLevel[];
  searchFilter: string;

  // Page errors
  errors: PageError[];

  // Page-level fetch/XHR requests captured by debug injection
  networkRequests: PageNetworkRequest[];

  // Auto-scroll
  autoScroll: boolean;

  // Actions
  fetchStatus: () => Promise<DebugStatus>;
  syncWithRules: () => Promise<void>;
  startServer: (port?: number) => Promise<void>;
  stopServer: () => Promise<void>;
  fetchSessions: () => Promise<void>;
  selectSession: (sessionId: string | null) => void;
  fetchLogs: (sessionId?: string) => Promise<void>;
  clearLogs: (sessionId?: string) => Promise<void>;
  fetchErrors: (sessionId: string) => Promise<void>;
  fetchNetworkRequests: (sessionId: string) => Promise<void>;
  clearAll: () => Promise<void>;
  removeSession: (sessionId: string) => Promise<void>;
  setLevelFilter: (levels: ConsoleLevel[]) => void;
  setSearchFilter: (search: string) => void;
  toggleAutoScroll: () => void;
  addLog: (log: ConsoleLog) => void;
}

/** The running sync, if any; see `syncWithRules`. */
let _ruleSync: Promise<void> | null = null;
let _ruleSyncAgain = false;

export const useDebugStore = create<DebugState>((set, get) => ({
  // Initial state
  status: {
    is_running: false,
    port: 9229,
    session_count: 0,
    total_logs: 0,
  },
  isLoading: false,
  error: null,
  sessions: [],
  selectedSessionId: null,
  logs: [],
  filteredLogs: [],
  levelFilter: [],
  searchFilter: "",
  errors: [],
  networkRequests: [],
  autoScroll: true,

  // Actions
  fetchStatus: async () => {
    try {
      const status = await invoke<DebugStatus>("get_debug_status");
      set({ status });
      return status;
    } catch (e) {
      set({ error: String(e) });
      return get().status;
    }
  },

  syncWithRules: () => {
    // Callers overlap (page load, rule events, saves). Running them one at a
    // time keeps two of them from both starting the server, where the second
    // would fail with "already running". A call that arrives while a sync is
    // running gets one more pass, so it still sees the latest rules.
    if (_ruleSync) {
      _ruleSyncAgain = true;
      return _ruleSync;
    }
    _ruleSync = (async () => {
      do {
        _ruleSyncAgain = false;
        try {
          const hasDebugRules = await invoke<boolean>("has_active_debug_rules");
          const currentStatus = await get().fetchStatus();
          const debugPort = useProxyStore.getState().config.debugPort;

          if (hasDebugRules && !currentStatus.is_running) {
            // Start server if debug rules exist but server is not running
            await get().startServer(debugPort);
          } else if (!hasDebugRules && currentStatus.is_running) {
            // Stop server if no debug rules but server is running
            await get().stopServer();
          }
        } catch (e) {
          set({ error: String(e) });
        }
      } while (_ruleSyncAgain);
      _ruleSync = null;
    })();
    return _ruleSync;
  },

  startServer: async (port?: number) => {
    const debugPort = port ?? useProxyStore.getState().config.debugPort;
    set({ isLoading: true, error: null });
    try {
      await invoke("start_debug_server", { port: debugPort });
      await get().fetchStatus();
    } catch (e) {
      set({ error: String(e) });
    } finally {
      set({ isLoading: false });
    }
  },

  stopServer: async () => {
    set({ isLoading: true, error: null });
    try {
      await invoke("stop_debug_server");
      await get().fetchStatus();
    } catch (e) {
      set({ error: String(e) });
    } finally {
      set({ isLoading: false });
    }
  },

  fetchSessions: async () => {
    try {
      const sessions = await invoke<DebugSession[]>("get_debug_sessions");
      set({ sessions });
    } catch (e) {
      set({ error: String(e) });
    }
  },

  selectSession: (sessionId) => {
    set({
      selectedSessionId: sessionId,
      logs: [],
      filteredLogs: [],
      errors: [],
      networkRequests: [],
    });
    if (sessionId) {
      void get().fetchLogs(sessionId);
      void get().fetchErrors(sessionId);
      void get().fetchNetworkRequests(sessionId);
    }
  },

  fetchLogs: async (sessionId) => {
    try {
      const logs = await invoke<ConsoleLog[]>("get_console_logs", {
        sessionId,
        limit: 1000,
      });
      // The user may have picked another session in the meantime
      if (get().selectedSessionId !== (sessionId ?? null)) return;
      set({ logs });
      applyFilters(get, set);
    } catch (e) {
      set({ error: String(e) });
    }
  },

  clearLogs: async (sessionId) => {
    try {
      await invoke("clear_console_logs", { sessionId });
      set({ logs: [], filteredLogs: [] });
    } catch (e) {
      set({ error: String(e) });
    }
  },

  fetchErrors: async (sessionId) => {
    try {
      const errors = await invoke<PageError[]>("get_page_errors", { sessionId });
      if (get().selectedSessionId !== sessionId) return;
      set({ errors });
    } catch (e) {
      set({ error: String(e) });
    }
  },

  fetchNetworkRequests: async (sessionId) => {
    try {
      const networkRequests = await invoke<PageNetworkRequest[]>("get_network_requests", { sessionId });
      if (get().selectedSessionId !== sessionId) return;
      // The backend returns them in no particular order
      networkRequests.sort((a, b) => a.timestamp - b.timestamp);
      set({ networkRequests });
    } catch (e) {
      set({ error: String(e) });
    }
  },

  clearAll: async () => {
    try {
      await invoke("clear_all_debug_data");
      set({ logs: [], filteredLogs: [], errors: [], networkRequests: [] });
    } catch (e) {
      set({ error: String(e) });
    }
  },

  removeSession: async (sessionId) => {
    try {
      await invoke("remove_debug_session", { sessionId });
      set((state) => {
        const isSelected = state.selectedSessionId === sessionId;
        return {
          sessions: state.sessions.filter((s) => s.id !== sessionId),
          selectedSessionId: isSelected ? null : state.selectedSessionId,
          ...(isSelected
            ? { logs: [], filteredLogs: [], errors: [], networkRequests: [] }
            : {}),
        };
      });
    } catch (e) {
      set({ error: String(e) });
    }
  },

  setLevelFilter: (levels) => {
    set({ levelFilter: levels });
    applyFilters(get, set);
  },

  setSearchFilter: (search) => {
    set({ searchFilter: search });
    applyFilters(get, set);
  },

  toggleAutoScroll: () => {
    set((state) => ({ autoScroll: !state.autoScroll }));
  },

  addLog: (log) => {
    const selectedId = get().selectedSessionId;
    if (selectedId && log.session_id !== selectedId) {
      return;
    }
    set((state) => {
      const logs = [...state.logs, log].slice(-1000); // Keep last 1000 logs
      return { logs };
    });
    applyFilters(get, set);
  },
}));

// Helper to apply filters
function applyFilters(
  get: () => DebugState,
  set: (state: Partial<DebugState>) => void
) {
  const { logs, levelFilter, searchFilter } = get();

  let filtered = logs;

  // Apply level filter
  if (levelFilter.length > 0) {
    filtered = filtered.filter((log) => levelFilter.includes(log.level));
  }

  // Apply search filter
  if (searchFilter) {
    const search = searchFilter.toLowerCase();
    filtered = filtered.filter((log) => {
      // Search in args
      const argsStr = JSON.stringify(log.args).toLowerCase();
      if (argsStr.includes(search)) return true;

      // Search in source URL
      if (log.source_url?.toLowerCase().includes(search)) return true;

      return false;
    });
  }

  set({ filteredLogs: filtered });
}

// Event listener setup (reference-counted so App.tsx and DebugPage share one set)
let unlistenFns: UnlistenFn[] = [];
let debugListenerRefCount = 0;
let debugListenerSetupPromise: Promise<void> | null = null;
let debugListenerGeneration = 0;

export async function setupDebugListeners() {
  debugListenerRefCount += 1;
  if (unlistenFns.length > 0) {
    return;
  }
  if (debugListenerSetupPromise) {
    return debugListenerSetupPromise;
  }

  const setupGeneration = ++debugListenerGeneration;
  const promise = (async () => {
    const installed: UnlistenFn[] = [];
    try {
      // Listen for server started
      installed.push(
        await listen("debug:server_started", async () => {
          const store = useDebugStore.getState();
          await store.fetchStatus();
          await store.fetchSessions();
        })
      );

      // Listen for server stopped
      installed.push(
        await listen("debug:server_stopped", () => {
          void useDebugStore.getState().fetchStatus();
        })
      );

      // Listen for new console logs
      installed.push(
        await listen<ConsoleLog>("debug:console_log", (event) => {
          useDebugStore.getState().addLog(event.payload);
        })
      );

      // Listen for external debug mutations (MCP/CLI clear/remove/start/stop)
      installed.push(
        await listen("debug:changed", async () => {
          const store = useDebugStore.getState();
          await store.fetchStatus();
          await store.fetchSessions();
          const sid = useDebugStore.getState().selectedSessionId;
          if (sid) {
            await store.fetchLogs(sid);
            await store.fetchErrors(sid);
            await store.fetchNetworkRequests(sid);
          } else {
            await store.fetchLogs();
          }
        })
      );

      if (debugListenerRefCount <= 0 || setupGeneration !== debugListenerGeneration) {
        installed.forEach((fn) => fn());
        return;
      }
      unlistenFns = installed;
    } catch (e) {
      installed.forEach((fn) => fn());
      throw e;
    } finally {
      if (setupGeneration === debugListenerGeneration) {
        debugListenerSetupPromise = null;
      }
    }
  })();

  debugListenerSetupPromise = promise;
  return promise;
}

export function cleanupDebugListeners() {
  debugListenerRefCount = Math.max(0, debugListenerRefCount - 1);
  if (debugListenerRefCount === 0) {
    debugListenerGeneration += 1;
    unlistenFns.forEach((fn) => fn());
    unlistenFns = [];
    debugListenerSetupPromise = null;
  }
}
