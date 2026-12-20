import { ConsoleCapture } from "./console/capture";
import {
  rawConsole,
  Transport,
  WebSocketTransport,
} from "./transport/websocket";
import { DevToolsBridge } from "./devtools/bridge";

export interface PostGateClientOptions {
  /** PostGate WebSocket endpoint */
  endpoint: string;
  /** Session name for identification */
  sessionName?: string;
  /** Enable console capture */
  captureConsole?: boolean;
  /** Enable uncaught page error & unhandledrejection capture */
  captureErrors?: boolean;
  /** Enable DevTools bridge */
  enableDevTools?: boolean;
  /** Reconnect on disconnect */
  autoReconnect?: boolean;
  /** Reconnect interval in ms */
  reconnectInterval?: number;
}

function classifyErrorType(error: unknown): string {
  if (error instanceof SyntaxError) return "syntax";
  if (error instanceof ReferenceError) return "reference";
  if (error instanceof TypeError) return "type";
  if (error instanceof RangeError) return "range";
  if (error instanceof URIError) return "uri";
  return "runtime";
}

export class PostGateClient {
  private transport: Transport;
  private consoleCapture: ConsoleCapture | null = null;
  private devToolsBridge: DevToolsBridge | null = null;
  private errorCleanup: (() => void) | null = null;
  private options: Required<PostGateClientOptions>;

  constructor(options: PostGateClientOptions) {
    this.options = {
      endpoint: options.endpoint,
      sessionName:
        options.sessionName ??
        (typeof document !== "undefined" ? document.title : "") ??
        "Unknown",
      captureConsole: options.captureConsole ?? true,
      captureErrors: options.captureErrors ?? true,
      enableDevTools: options.enableDevTools ?? false,
      autoReconnect: options.autoReconnect ?? true,
      reconnectInterval: options.reconnectInterval ?? 3000,
    };

    this.transport = new WebSocketTransport({
      endpoint: this.options.endpoint,
      sessionName: this.options.sessionName,
      cdpEnabled: this.options.enableDevTools,
      autoReconnect: this.options.autoReconnect,
      reconnectInterval: this.options.reconnectInterval,
    });
  }

  async start(): Promise<void> {
    await this.transport.connect();

    if (this.options.captureConsole) {
      this.consoleCapture = new ConsoleCapture(this.transport);
      this.consoleCapture.start();
    }

    if (this.options.captureErrors && typeof window !== "undefined") {
      this.installErrorListeners();
    }

    if (this.options.enableDevTools) {
      this.devToolsBridge = new DevToolsBridge(this.transport);
      await this.devToolsBridge.start();
    }

    rawConsole.log("[PostGate] Client started");
  }

  private installErrorListeners(): void {
    const onError = (event: ErrorEvent) => {
      this.transport.send({
        type: "error",
        error_type: classifyErrorType(event.error),
        message: event.message || String(event.error ?? "Uncaught error"),
        stack: event.error instanceof Error ? event.error.stack : undefined,
        source_url: event.filename || window.location.href,
        line: event.lineno || undefined,
        column: event.colno || undefined,
      });
    };

    const onRejection = (event: PromiseRejectionEvent) => {
      const reason = event.reason;
      this.transport.send({
        type: "error",
        error_type: "promise",
        message:
          reason instanceof Error
            ? `${reason.name}: ${reason.message}`
            : String(reason ?? "Unhandled promise rejection"),
        stack: reason instanceof Error ? reason.stack : undefined,
        source_url: window.location.href,
      });
    };

    window.addEventListener("error", onError);
    window.addEventListener("unhandledrejection", onRejection);
    this.errorCleanup = () => {
      window.removeEventListener("error", onError);
      window.removeEventListener("unhandledrejection", onRejection);
    };
  }

  stop(): void {
    if (this.errorCleanup) {
      this.errorCleanup();
      this.errorCleanup = null;
    }

    if (this.consoleCapture) {
      this.consoleCapture.stop();
      this.consoleCapture = null;
    }

    if (this.devToolsBridge) {
      this.devToolsBridge.stop();
      this.devToolsBridge = null;
    }

    this.transport.disconnect();
    rawConsole.log("[PostGate] Client stopped");
  }

  getTransport(): Transport {
    return this.transport;
  }
}

if (typeof document !== "undefined") {
  const script = document.currentScript as HTMLScriptElement | null;
  if (script) {
    const endpoint = script.dataset.postgate;
    const sessionName = script.dataset.session;
    const captureConsole = script.dataset.console !== "false";
    const enableDevTools = script.dataset.devtools === "true";

    if (endpoint) {
      const client = new PostGateClient({
        endpoint,
        sessionName,
        captureConsole,
        enableDevTools,
      });

      client.start().catch((err) => {
        rawConsole.error("[PostGate] Failed to start:", err);
      });

      (window as unknown as Record<string, unknown>).__POSTGATE_CLIENT__ =
        client;
    }
  }
}

export { ConsoleCapture } from "./console/capture";
export { WebSocketTransport } from "./transport/websocket";
export { DevToolsBridge } from "./devtools/bridge";
export { serialize, serializeConsoleArg } from "./utils/serializer";
export type { Transport } from "./transport/websocket";
