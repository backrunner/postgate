import { serialize } from "../utils/serializer";

// Preserve un-hijacked console references at module load so internal
// transport diagnostics never re-enter ConsoleCapture and recurse infinitely.
export const rawConsole = {
  log: console.log.bind(console),
  warn: console.warn.bind(console),
  error: console.error.bind(console),
};

export interface Transport {
  connect(): Promise<void>;
  disconnect(): void;
  send(message: unknown): void;
  onMessage(callback: (message: unknown) => void): void;
  isConnected(): boolean;
}

export interface WebSocketTransportOptions {
  endpoint: string;
  sessionName: string;
  cdpEnabled?: boolean;
  autoReconnect?: boolean;
  reconnectInterval?: number;
}

export class WebSocketTransport implements Transport {
  private ws: WebSocket | null = null;
  private options: Required<WebSocketTransportOptions>;
  private messageQueue: unknown[] = [];
  private messageCallbacks: ((message: unknown) => void)[] = [];
  private reconnectTimer: ReturnType<typeof setTimeout> | null = null;
  private connected = false;
  private shouldReconnect = true;

  constructor(options: WebSocketTransportOptions) {
    this.options = {
      endpoint: options.endpoint,
      sessionName: options.sessionName,
      cdpEnabled: options.cdpEnabled ?? false,
      autoReconnect: options.autoReconnect ?? true,
      reconnectInterval: options.reconnectInterval ?? 3000,
    };
  }

  async connect(): Promise<void> {
    return new Promise((resolve, reject) => {
      this.shouldReconnect = true;
      let settled = false;

      try {
        const socket = new WebSocket(this.options.endpoint);
        this.ws = socket;

        socket.onopen = () => {
          this.connected = true;

          // Register session using PostGate DebugServer's `ClientMessage::Hello` schema
          this.send({
            type: "hello",
            url: typeof window !== "undefined" ? window.location.href : "",
            title:
              this.options.sessionName ||
              (typeof document !== "undefined" ? document.title : null),
            user_agent:
              typeof navigator !== "undefined" ? navigator.userAgent : null,
            cdp_enabled: this.options.cdpEnabled,
          });

          // Flush queued messages
          while (this.messageQueue.length > 0 && this.isConnected()) {
            const msg = this.messageQueue.shift();
            if (msg !== undefined) {
              this.send(msg);
            }
          }

          if (!settled) {
            settled = true;
            resolve();
          }
        };

        socket.onclose = () => {
          const wasConnected = this.connected;
          this.connected = false;
          if (this.ws === socket) {
            this.ws = null;
          }

          if (!settled && !wasConnected) {
            settled = true;
            reject(new Error("WebSocket closed before opening"));
          }

          if (this.shouldReconnect && this.options.autoReconnect) {
            this.scheduleReconnect();
          }
        };

        socket.onerror = (event) => {
          rawConsole.error("[PostGate] WebSocket error:", event);
          if (!settled && !this.connected) {
            settled = true;
            reject(new Error("WebSocket connection failed"));
          }
        };

        socket.onmessage = (event) => {
          try {
            const message = JSON.parse(String(event.data)) as Record<
              string,
              unknown
            >;
            this.handleBuiltInServerMessage(message);
            for (const callback of this.messageCallbacks) {
              callback(message);
            }
          } catch (e) {
            rawConsole.error("[PostGate] Failed to parse message:", e);
          }
        };
      } catch (e) {
        settled = true;
        reject(e);
      }
    });
  }

  private handleBuiltInServerMessage(message: Record<string, unknown>): void {
    if (!message || typeof message.type !== "string") return;

    if (message.type === "ping") {
      this.send({ type: "pong" });
      return;
    }

    if (
      message.type === "eval" &&
      typeof message.id === "string" &&
      typeof message.code === "string"
    ) {
      try {
        // Indirect eval executes in global scope as requested by DebugServer
        const value = (0, eval)(message.code);
        this.send({
          type: "eval_result",
          id: message.id,
          result: serialize(value),
        });
      } catch (err) {
        this.send({
          type: "eval_error",
          id: message.id,
          error: serialize(err),
        });
      }
    }
  }

  disconnect(): void {
    this.shouldReconnect = false;

    if (this.reconnectTimer) {
      clearTimeout(this.reconnectTimer);
      this.reconnectTimer = null;
    }

    if (this.ws) {
      const socket = this.ws;
      this.ws = null;
      this.connected = false;
      try {
        socket.close();
      } catch {
        // Ignore close errors
      }
    } else {
      this.connected = false;
    }
  }

  send(message: unknown): void {
    if (
      !this.connected ||
      !this.ws ||
      this.ws.readyState !== WebSocket.OPEN
    ) {
      this.enqueue(message);
      return;
    }

    try {
      this.ws.send(JSON.stringify(message));
    } catch (e) {
      rawConsole.error("[PostGate] Failed to send message:", e);
      this.enqueue(message);
    }
  }

  private enqueue(message: unknown): void {
    this.messageQueue.push(message);
    if (this.messageQueue.length > 1000) {
      this.messageQueue.shift();
    }
  }

  onMessage(callback: (message: unknown) => void): void {
    this.messageCallbacks.push(callback);
  }

  isConnected(): boolean {
    return (
      this.connected &&
      this.ws !== null &&
      this.ws.readyState === WebSocket.OPEN
    );
  }

  private scheduleReconnect(): void {
    if (this.reconnectTimer) return;

    this.reconnectTimer = setTimeout(() => {
      this.reconnectTimer = null;
      this.connect().catch((e) => {
        rawConsole.error("[PostGate] Reconnect failed:", e);
      });
    }, this.options.reconnectInterval);
  }
}
