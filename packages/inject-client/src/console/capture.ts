import type { Transport } from "../transport/websocket";
import {
  serializeConsoleArg,
  type SerializedConsoleArg,
} from "../utils/serializer";
import { getStackTrace, parseStackTrace } from "../utils/stack-trace";

export type ConsoleMethod =
  | "log"
  | "warn"
  | "error"
  | "info"
  | "debug"
  | "trace"
  | "assert"
  | "clear"
  | "count"
  | "countReset"
  | "group"
  | "groupCollapsed"
  | "groupEnd"
  | "table"
  | "time"
  | "timeEnd"
  | "timeLog";

export type WireConsoleLevel =
  | "log"
  | "info"
  | "warn"
  | "error"
  | "debug"
  | "trace"
  | "clear";

const CAPTURED_METHODS: ConsoleMethod[] = [
  "log",
  "warn",
  "error",
  "info",
  "debug",
  "trace",
  "assert",
  "clear",
  "count",
  "countReset",
  "group",
  "groupCollapsed",
  "groupEnd",
  "table",
  "time",
  "timeEnd",
  "timeLog",
];

function methodToLevel(method: ConsoleMethod): WireConsoleLevel {
  switch (method) {
    case "info":
      return "info";
    case "warn":
      return "warn";
    case "error":
    case "assert":
      return "error";
    case "debug":
      return "debug";
    case "trace":
      return "trace";
    case "clear":
      return "clear";
    default:
      return "log";
  }
}

export interface ConsoleMessage {
  type: "console";
  level: WireConsoleLevel;
  args: SerializedConsoleArg[];
  stack?: string;
  source_url?: string;
  line?: number;
  column?: number;
}

/**
 * Captures console output and sends it to PostGate DebugServer
 * using the `ClientMessage::Console` wire format.
 */
export class ConsoleCapture {
  private transport: Transport;
  private originalMethods: Partial<
    Record<ConsoleMethod, (...args: unknown[]) => void>
  > = {};
  private timers: Map<string, number> = new Map();
  private counters: Map<string, number> = new Map();
  private active = false;

  constructor(transport: Transport) {
    this.transport = transport;
  }

  start(): void {
    if (this.active) return;
    this.active = true;

    for (const method of CAPTURED_METHODS) {
      this.captureMethod(method);
    }
  }

  stop(): void {
    if (!this.active) return;
    this.active = false;

    for (const method of CAPTURED_METHODS) {
      if (this.originalMethods[method]) {
        (console as unknown as Record<string, unknown>)[method] =
          this.originalMethods[method];
      }
    }

    this.originalMethods = {};
    this.timers.clear();
    this.counters.clear();
  }

  private captureMethod(method: ConsoleMethod): void {
    const original = console[method] as (...args: unknown[]) => void;
    this.originalMethods[method] = original;

    const self = this;

    (console as unknown as Record<string, (...args: unknown[]) => void>)[
      method
    ] = function (...args: unknown[]) {
      if (original) {
        original.apply(console, args);
      }

      let processedArgs = args;

      switch (method) {
        case "time": {
          const label = typeof args[0] === "string" ? args[0] : "default";
          self.timers.set(label, performance.now());
          return;
        }

        case "timeEnd":
        case "timeLog": {
          const label = typeof args[0] === "string" ? args[0] : "default";
          const start = self.timers.get(label);
          if (start !== undefined) {
            const duration = performance.now() - start;
            processedArgs = [
              `${label}: ${duration.toFixed(2)}ms`,
              ...args.slice(1),
            ];
            if (method === "timeEnd") {
              self.timers.delete(label);
            }
          }
          break;
        }

        case "count": {
          const label = typeof args[0] === "string" ? args[0] : "default";
          const count = (self.counters.get(label) || 0) + 1;
          self.counters.set(label, count);
          processedArgs = [`${label}: ${count}`];
          break;
        }

        case "countReset": {
          const label = typeof args[0] === "string" ? args[0] : "default";
          self.counters.delete(label);
          return;
        }

        case "assert":
          if (args[0]) {
            return;
          }
          processedArgs = ["Assertion failed:", ...args.slice(1)];
          break;

        case "clear":
          processedArgs = [];
          break;
      }

      self.sendMessage(method, processedArgs);
    };
  }

  private sendMessage(method: ConsoleMethod, args: unknown[]): void {
    const level = methodToLevel(method);
    const stack = getStackTrace();
    const topFrame = stack ? parseStackTrace(stack)[0] : undefined;

    const message: ConsoleMessage = {
      type: "console",
      level,
      args: args.map((arg) => serializeConsoleArg(arg)),
      source_url:
        topFrame?.fileName ??
        (typeof window !== "undefined" ? window.location.href : undefined),
      line: topFrame?.lineNumber,
      column: topFrame?.columnNumber,
    };

    if (
      (level === "error" || level === "warn" || level === "trace") &&
      stack
    ) {
      message.stack = stack;
    }

    this.transport.send(message);
  }
}
