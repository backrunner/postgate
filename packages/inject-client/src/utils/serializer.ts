export interface SerializedConsoleArg {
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

/**
 * Serialize an arbitrary JS value into the `{ type, value }` tagged format
 * expected by PostGate's Rust `ConsoleArg` enum (`#[serde(tag = "type", content = "value")]`).
 */
export function serializeConsoleArg(
  value: unknown,
  seen: WeakSet<object> = new WeakSet(),
  depth = 0
): SerializedConsoleArg {
  if (value === null) return { type: "null" };
  if (value === undefined) return { type: "undefined" };
  if (typeof value === "boolean") return { type: "boolean", value };
  if (typeof value === "number") {
    if (Number.isNaN(value) || !Number.isFinite(value)) {
      return { type: "string", value: String(value) };
    }
    return { type: "number", value };
  }
  if (typeof value === "string") return { type: "string", value };
  if (typeof value === "bigint") {
    return { type: "bigint", value: `${value.toString()}n` };
  }
  if (typeof value === "symbol") {
    return { type: "symbol", value: value.toString() };
  }
  if (typeof value === "function") {
    return {
      type: "function",
      value: `[Function: ${value.name || "anonymous"}]`,
    };
  }

  if (typeof value === "object") {
    if (seen.has(value)) {
      return { type: "circular" };
    }
    if (depth > 5) {
      return { type: "truncated", value: "[Max depth exceeded]" };
    }

    if (value instanceof Error) {
      return {
        type: "error",
        value: {
          name: value.name || "Error",
          message: value.message || "",
          stack: value.stack ?? null,
        },
      };
    }

    if (value instanceof Date) {
      const text = Number.isNaN(value.getTime())
        ? "Invalid Date"
        : value.toISOString();
      return { type: "date", value: text };
    }

    if (value instanceof RegExp) {
      return { type: "regexp", value: value.toString() };
    }

    if (typeof HTMLElement !== "undefined" && value instanceof HTMLElement) {
      const classAttr =
        typeof value.className === "string" ? value.className.trim() : "";
      return {
        type: "element",
        value: {
          tag: value.tagName.toLowerCase(),
          id: value.id || null,
          classes: classAttr ? classAttr.split(/\s+/) : [],
          outerHTML: value.outerHTML.slice(0, 500),
        },
      };
    }

    seen.add(value);
    try {
      if (Array.isArray(value)) {
        const limit = 100;
        const items = value
          .slice(0, limit)
          .map((item) => serializeConsoleArg(item, seen, depth + 1));
        if (value.length > limit) {
          items.push({
            type: "truncated",
            value: `... ${value.length - limit} more items`,
          });
        }
        return { type: "array", value: items };
      }

      return {
        type: "object",
        value: serialize(value, new WeakSet()),
      };
    } finally {
      seen.delete(value);
    }
  }

  return { type: "unknown", value: String(value) };
}

/**
 * Safely serialize a value for transmission as plain JSON.
 * Handles circular references (ancestor tracking, preserving DAG shared refs),
 * Invalid Date, DataView, and BigInt64Array / BigUint64Array.
 */
export function serialize(
  value: unknown,
  seen: WeakSet<object> = new WeakSet()
): unknown {
  if (value === null) return null;
  if (value === undefined) return { __type: "undefined" };
  if (typeof value === "boolean") return value;
  if (typeof value === "number") {
    if (Number.isNaN(value)) return { __type: "NaN" };
    if (!Number.isFinite(value)) {
      return { __type: value > 0 ? "Infinity" : "-Infinity" };
    }
    return value;
  }
  if (typeof value === "string") return value;
  if (typeof value === "bigint") {
    return { __type: "bigint", value: value.toString() };
  }
  if (typeof value === "symbol") {
    return { __type: "symbol", description: value.description };
  }
  if (typeof value === "function") {
    return {
      __type: "function",
      name: value.name || "(anonymous)",
      preview: value.toString().slice(0, 200),
    };
  }

  if (typeof value === "object") {
    if (seen.has(value)) {
      return { __type: "circular" };
    }

    if (value instanceof Error) {
      return {
        __type: "error",
        name: value.name,
        message: value.message,
        stack: value.stack,
      };
    }

    if (value instanceof Date) {
      return {
        __type: "date",
        value: Number.isNaN(value.getTime())
          ? "Invalid Date"
          : value.toISOString(),
      };
    }

    if (value instanceof RegExp) {
      return { __type: "regexp", source: value.source, flags: value.flags };
    }

    if (value instanceof WeakMap) {
      return { __type: "weakmap" };
    }

    if (value instanceof WeakSet) {
      return { __type: "weakset" };
    }

    if (typeof ArrayBuffer !== "undefined" && value instanceof ArrayBuffer) {
      return {
        __type: "arraybuffer",
        byteLength: value.byteLength,
      };
    }

    if (
      typeof SharedArrayBuffer !== "undefined" &&
      value instanceof SharedArrayBuffer
    ) {
      return {
        __type: "sharedarraybuffer",
        byteLength: value.byteLength,
      };
    }

    if (ArrayBuffer.isView(value)) {
      if (value instanceof DataView) {
        return {
          __type: "dataview",
          byteLength: value.byteLength,
        };
      }
      const typedArray = value as unknown as {
        length: number;
        slice?: (start: number, end: number) => ArrayLike<number | bigint>;
      };
      const slice = typedArray.slice ? Array.from(typedArray.slice(0, 10)) : [];
      const preview = slice.map((item) =>
        typeof item === "bigint" ? item.toString() : item
      );
      return {
        __type: "typedarray",
        name: value.constructor?.name || "TypedArray",
        length: typedArray.length ?? value.byteLength,
        preview,
      };
    }

    if (typeof HTMLElement !== "undefined" && value instanceof HTMLElement) {
      return {
        __type: "element",
        tagName: value.tagName.toLowerCase(),
        id: value.id || undefined,
        className:
          typeof value.className === "string" && value.className
            ? value.className
            : undefined,
        outerHTML: value.outerHTML.slice(0, 500),
      };
    }

    if (typeof Node !== "undefined" && value instanceof Node) {
      return {
        __type: "node",
        nodeType: value.nodeType,
        nodeName: value.nodeName,
      };
    }

    if (typeof Window !== "undefined" && value instanceof Window) {
      return { __type: "window" };
    }

    if (typeof Document !== "undefined" && value instanceof Document) {
      return { __type: "document", title: value.title };
    }

    if (value instanceof Promise) {
      return { __type: "promise" };
    }

    seen.add(value);
    try {
      if (value instanceof Map) {
        return {
          __type: "map",
          entries: Array.from(value.entries()).map(([k, v]) => [
            serialize(k, seen),
            serialize(v, seen),
          ]),
        };
      }

      if (value instanceof Set) {
        return {
          __type: "set",
          values: Array.from(value.values()).map((v) => serialize(v, seen)),
        };
      }

      if (Array.isArray(value)) {
        return value.map((item) => serialize(item, seen));
      }

      try {
        const result: Record<string, unknown> = {};
        const keys = Object.keys(value);
        const maxKeys = 100;
        for (let i = 0; i < Math.min(keys.length, maxKeys); i++) {
          const key = keys[i];
          result[key] = serialize(
            (value as Record<string, unknown>)[key],
            seen
          );
        }
        if (keys.length > maxKeys) {
          result.__truncated = `${keys.length - maxKeys} more properties`;
        }
        return result;
      } catch {
        return { __type: "object", preview: String(value) };
      }
    } finally {
      seen.delete(value);
    }
  }

  return { __type: "unknown", preview: String(value) };
}
