import { rawConsole, type Transport } from "../transport/websocket";

interface ChobitsuInstance {
  setOnMessage: (cb: (message: string) => void) => void;
  sendRawMessage: (message: string) => void;
}

interface CdpPayload {
  id?: number;
  method?: string;
  params?: Record<string, unknown>;
}

/**
 * DevTools bridge for Chrome DevTools Protocol communication.
 * Aligns with PostGate DebugServer's `ServerMessage::Cdp { message }` and
 * `ClientMessage::Cdp { message }` / `ClientMessage::GetChobitsu` protocol.
 */
export class DevToolsBridge {
  private transport: Transport;
  private chobitsu: ChobitsuInstance | null = null;
  private active = false;

  constructor(transport: Transport) {
    this.transport = transport;
  }

  async start(): Promise<void> {
    if (this.active) return;
    this.active = true;

    this.transport.onMessage((message: unknown) => {
      if (!this.active || typeof message !== "object" || message === null) {
        return;
      }
      const record = message as Record<string, unknown>;

      if (record.type === "chobitsu" && typeof record.source === "string") {
        this.installChobitsuSource(record.source);
        return;
      }

      if (record.type === "cdp") {
        this.handleIncomingCdpEnvelope(record);
      }
    });

    await this.initChobitsu();
  }

  stop(): void {
    this.active = false;
    this.chobitsu = null;
  }

  private async initChobitsu(): Promise<void> {
    const existing =
      typeof window !== "undefined"
        ? ((window as unknown as Record<string, unknown>).chobitsu as
            | ChobitsuInstance
            | undefined)
        : undefined;

    if (
      existing &&
      typeof existing.setOnMessage === "function" &&
      typeof existing.sendRawMessage === "function"
    ) {
      this.bindChobitsu(existing);
      return;
    }

    // Request bundled chobitsu source from DebugServer (`ClientMessage::GetChobitsu`)
    this.transport.send({ type: "get_chobitsu" });
  }

  private installChobitsuSource(source: string): void {
    try {
      (0, eval)(source);
      const loaded =
        typeof window !== "undefined"
          ? ((window as unknown as Record<string, unknown>).chobitsu as
              | ChobitsuInstance
              | undefined)
          : undefined;
      if (
        loaded &&
        typeof loaded.setOnMessage === "function" &&
        typeof loaded.sendRawMessage === "function"
      ) {
        this.bindChobitsu(loaded);
      }
    } catch (e) {
      rawConsole.warn("[PostGate] Failed to evaluate bundled chobitsu:", e);
    }
  }

  private bindChobitsu(instance: ChobitsuInstance): void {
    this.chobitsu = instance;
    instance.setOnMessage((rawResponse: string) => {
      if (!this.active) return;
      try {
        const parsed = JSON.parse(rawResponse) as unknown;
        this.transport.send({ type: "cdp", message: parsed });
      } catch {
        this.transport.send({ type: "cdp", message: rawResponse });
      }
    });
  }

  private handleIncomingCdpEnvelope(envelope: Record<string, unknown>): void {
    if (!this.active) return;

    const rawPayload = "message" in envelope ? envelope.message : envelope;

    if (this.chobitsu) {
      const serialized =
        typeof rawPayload === "string"
          ? rawPayload
          : JSON.stringify(rawPayload);
      this.chobitsu.sendRawMessage(serialized);
      return;
    }

    const payload: CdpPayload =
      typeof rawPayload === "string"
        ? (JSON.parse(rawPayload) as CdpPayload)
        : ((rawPayload as CdpPayload) ?? {});

    this.handleFallbackCdpMessage(payload);
  }

  private handleFallbackCdpMessage(message: CdpPayload): void {
    const { id, method, params } = message;
    let result: unknown = undefined;
    let error: unknown = undefined;

    try {
      switch (method) {
        case "Runtime.evaluate":
          result = this.handleRuntimeEvaluate(params ?? {});
          break;

        case "Page.reload":
          if (typeof window !== "undefined") {
            window.location.reload();
          }
          result = {};
          break;

        case "Page.navigate":
          if (typeof window !== "undefined" && typeof params?.url === "string") {
            window.location.href = params.url;
          }
          result = { frameId: "main" };
          break;

        case "DOM.getDocument":
          result = {
            root: {
              nodeId: 1,
              nodeType: 9,
              nodeName: "#document",
              localName: "",
              nodeValue: "",
              childNodeCount:
                typeof document !== "undefined"
                  ? document.childNodes.length
                  : 0,
            },
          };
          break;

        case "Network.enable":
        case "Page.enable":
        case "Runtime.enable":
        case "DOM.enable":
        case "CSS.enable":
        case "Overlay.enable":
          result = {};
          break;

        default:
          error = {
            code: -32601,
            message: `Method not found: ${String(method)}`,
          };
      }
    } catch (e) {
      error = { code: -32603, message: String(e) };
    }

    if (id !== undefined) {
      this.transport.send({
        type: "cdp",
        message: error !== undefined ? { id, error } : { id, result },
      });
    }
  }

  private handleRuntimeEvaluate(params: Record<string, unknown>): unknown {
    const expression =
      typeof params.expression === "string" ? params.expression : "";
    if (!expression) {
      return { result: { type: "undefined" } };
    }

    try {
      const value = (0, eval)(expression);
      return {
        result: this.serializeValue(value),
      };
    } catch (e) {
      return {
        exceptionDetails: {
          exceptionId: 1,
          text: String(e),
          lineNumber: 0,
          columnNumber: 0,
          exception: {
            type: "object",
            subtype: "error",
            className: "Error",
            description: String(e),
          },
        },
      };
    }
  }

  private serializeValue(value: unknown): Record<string, unknown> {
    if (value === undefined) return { type: "undefined" };
    if (value === null) return { type: "object", subtype: "null", value: null };
    if (typeof value === "boolean") return { type: "boolean", value };
    if (typeof value === "number") {
      return { type: "number", value, description: String(value) };
    }
    if (typeof value === "string") return { type: "string", value };
    if (typeof value === "bigint") {
      return {
        type: "bigint",
        unserializableValue: `${value.toString()}n`,
        description: `${value.toString()}n`,
      };
    }
    if (typeof value === "function") {
      return {
        type: "function",
        className: "Function",
        description: value.toString(),
      };
    }
    if (Array.isArray(value)) {
      return {
        type: "object",
        subtype: "array",
        className: "Array",
        description: `Array(${value.length})`,
      };
    }
    if (typeof value === "object") {
      return {
        type: "object",
        className: value.constructor?.name || "Object",
        description: String(value),
      };
    }
    return { type: "undefined" };
  }
}
