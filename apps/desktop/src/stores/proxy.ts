import { create } from "zustand";
import { persist } from "zustand/middleware";
import { invoke } from "@tauri-apps/api/core";

export type ProxyStatus = "stopped" | "starting" | "running" | "stopping" | "error";

export interface ProxyConfig {
  port: number;
  enableHttp2: boolean;
  enableQuic: boolean;
  quicPort: number | null;
  debugPort: number;
  /** Accept connections from other devices on the network. */
  allowLan: boolean;
}

interface ProxyState {
  status: ProxyStatus;
  config: ProxyConfig;
  error: string | null;
  /** Whether the running proxy accepts other devices, `null` if unknown. */
  runningAllowLan: boolean | null;
  /** Keep captured requests on disk so they are still there after a restart. */
  persistHistory: boolean;
  setStatus: (status: ProxyStatus) => void;
  setConfig: (config: Partial<ProxyConfig>) => void;
  setError: (error: string | null) => void;
  setRunningAllowLan: (runningAllowLan: boolean | null) => void;
  setPersistHistory: (persistHistory: boolean) => void;
}

const DEFAULT_PROXY_CONFIG: ProxyConfig = {
  port: 8899,
  enableHttp2: true,
  enableQuic: false,
  quicPort: null,
  debugPort: 9229,
  allowLan: false,
};

function validPort(value: unknown, fallback: number): number {
  return typeof value === "number" &&
    Number.isInteger(value) &&
    value >= 1 &&
    value <= 65535
    ? value
    : fallback;
}

function normalizeConfig(
  config: Partial<ProxyConfig>,
  fallback: ProxyConfig = DEFAULT_PROXY_CONFIG,
): ProxyConfig {
  return {
    port: validPort(config.port, fallback.port),
    enableHttp2:
      typeof config.enableHttp2 === "boolean" ? config.enableHttp2 : fallback.enableHttp2,
    enableQuic:
      typeof config.enableQuic === "boolean" ? config.enableQuic : fallback.enableQuic,
    quicPort:
      config.quicPort === null
        ? null
        : config.quicPort === undefined
          ? fallback.quicPort
          : validPort(config.quicPort, fallback.quicPort ?? fallback.port),
    debugPort: validPort(config.debugPort, fallback.debugPort),
    allowLan: typeof config.allowLan === "boolean" ? config.allowLan : fallback.allowLan,
  };
}

export const useProxyStore = create<ProxyState>()(
  persist(
    (set) => ({
      status: "stopped",
      config: DEFAULT_PROXY_CONFIG,
      error: null,
      setStatus: (status) => set({ status }),
      setConfig: (config) =>
        set((state) => ({ config: normalizeConfig(config, state.config) })),
      setError: (error) => set({ error }),
      runningAllowLan: null,
      setRunningAllowLan: (runningAllowLan) => set({ runningAllowLan }),
      persistHistory: false,
      setPersistHistory: (persistHistory) => set({ persistHistory }),
    }),
    {
      name: "postgate-proxy",
      partialize: (state) => ({
        config: state.config,
        persistHistory: state.persistHistory,
      }),
      onRehydrateStorage: () => (state) => {
        if (state) {
          state.config = normalizeConfig(state.config);
          state.status = "stopped";
          state.error = null;
        }
      },
    },
  ),
);

/** Whether other devices can connect now, or could once the proxy is started. */
export const selectAllowLan = (state: ProxyState): boolean =>
  state.runningAllowLan ?? state.config.allowLan;

let _persistenceApplied: Promise<void> | null = null;

/**
 * Hand the saved "keep capture history" setting to the backend, which always
 * starts with it off. Runs once per app session; await it before starting the
 * proxy or loading history.
 */
export function applyPersistenceSetting(): Promise<void> {
  _persistenceApplied ??= invoke<void>("set_persistence_enabled", {
    enabled: useProxyStore.getState().persistHistory,
  }).catch((e) => {
    console.error("Failed to apply capture history setting:", e);
  });
  return _persistenceApplied;
}
