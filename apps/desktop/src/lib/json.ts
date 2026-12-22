/** A JSON number that a JS number cannot hold exactly; keeps the source text. */
export class RawNumber {
  constructor(readonly source: string) {}
}

const STRING_OR_NUMBER = /"[^"\\]*(?:\\.[^"\\]*)*"|-?\d+(?:\.\d+)?(?:[eE][+-]?\d+)?/g;
const MARKER = "\u0000number:";

function isLossy(token: string): boolean {
  // Up to 15 digits always survive the round trip.
  return !token.startsWith('"') && token.length > 15 && String(Number(token)) !== token;
}

/** True when JSON.parse would silently change a number in `text`. */
export function hasLossyNumbers(text: string): boolean {
  for (const [token] of text.matchAll(STRING_OR_NUMBER)) {
    if (isLossy(token)) return true;
  }
  return false;
}

/** JSON.parse that returns `RawNumber` for numbers JS would round. */
export function parseJsonLossless(text: string): unknown {
  const parsed: unknown = JSON.parse(text);
  if (!hasLossyNumbers(text)) return parsed;
  const marked = text.replace(STRING_OR_NUMBER, (token) =>
    isLossy(token) ? JSON.stringify(MARKER + token) : token
  );
  return JSON.parse(marked, (_key, value: unknown) =>
    typeof value === "string" && value.startsWith(MARKER)
      ? new RawNumber(value.slice(MARKER.length))
      : value
  );
}
