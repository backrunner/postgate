import { CapturedRequest } from '@/stores/capture';
import { hasLossyNumbers } from '@/lib/json';
import { saveFile } from '@/lib/saveFile';

// HAR (HTTP Archive) format types
interface HarEntry {
  startedDateTime: string;
  time: number;
  request: {
    method: string;
    url: string;
    httpVersion: string;
    cookies: Array<{ name: string; value: string }>;
    headers: Array<{ name: string; value: string }>;
    queryString: Array<{ name: string; value: string }>;
    postData?: {
      mimeType: string;
      text: string;
    };
    headersSize: number;
    bodySize: number;
  };
  response: {
    status: number;
    statusText: string;
    httpVersion: string;
    cookies: Array<{ name: string; value: string }>;
    headers: Array<{ name: string; value: string }>;
    content: {
      size: number;
      mimeType: string;
      text?: string;
      encoding?: string;
    };
    redirectURL: string;
    headersSize: number;
    bodySize: number;
  };
  cache: Record<string, never>;
  timings: {
    blocked: number;
    dns: number;
    connect: number;
    send: number;
    wait: number;
    receive: number;
    ssl: number;
  };
}

interface HarLog {
  version: string;
  creator: {
    name: string;
    version: string;
  };
  entries: HarEntry[];
}

interface Har {
  log: HarLog;
}

export interface ExportOptions {
  includeSensitive?: boolean;
}

const REDACTED_HEADER_VALUE = '[redacted]';
const SENSITIVE_HEADER_NAMES = new Set([
  'authorization',
  'cookie',
  'set-cookie',
  'proxy-authorization',
]);

function isSensitiveHeader(name: string): boolean {
  return SENSITIVE_HEADER_NAMES.has(name.toLowerCase());
}

function redactHeaders(headers: Record<string, string>): Record<string, string> {
  return Object.fromEntries(
    Object.entries(headers).map(([name, value]) => [
      name,
      isSensitiveHeader(name) ? REDACTED_HEADER_VALUE : value,
    ])
  );
}

function getHeader(headers: Record<string, string> | null | undefined, name: string): string | undefined {
  if (!headers) return undefined;
  const entry = Object.entries(headers).find(([key]) => key.toLowerCase() === name.toLowerCase());
  return entry?.[1];
}

function decodeUtf8Strict(bytes: Uint8Array): string | null {
  try {
    return new TextDecoder('utf-8', { fatal: true }).decode(bytes);
  } catch {
    return null;
  }
}

function uint8ArrayToBase64(bytes: Uint8Array): string {
  const chunkSize = 0x8000;
  let binary = '';
  for (let offset = 0; offset < bytes.length; offset += chunkSize) {
    binary += String.fromCharCode(...bytes.subarray(offset, offset + chunkSize));
  }
  return btoa(binary);
}

function base64ToUint8Array(base64: string): Uint8Array {
  const normalized = base64.replace(/\s+/g, '');
  const binary = atob(normalized);
  const bytes = new Uint8Array(binary.length);
  for (let i = 0; i < binary.length; i++) {
    bytes[i] = binary.charCodeAt(i);
  }
  return bytes;
}

function resolveRequestUrl(
  request: Pick<CapturedRequest, 'url' | 'host' | 'method' | 'tlsInfo'>
): URL {
  const raw = request.url.trim();
  try {
    if (/^(https?|wss?):\/\//i.test(raw)) {
      return new URL(raw);
    }
    if (raw.startsWith('//')) {
      return new URL(`${request.tlsInfo ? 'https:' : 'http:'}${raw}`);
    }
    if (
      request.method.toUpperCase() === 'CONNECT' ||
      (!raw.startsWith('/') && (/^[a-z0-9.-]+:\d+$/i.test(raw) || /^\[[0-9a-f:]+\]:\d+$/i.test(raw)))
    ) {
      return new URL(`https://${raw}/`);
    }
    const scheme = request.tlsInfo ? 'https' : 'http';
    const host = request.host || 'localhost';
    const path = raw.startsWith('/') ? raw : `/${raw}`;
    return new URL(`${scheme}://${host}${path}`);
  } catch {
    return new URL('http://localhost/');
  }
}

function protocolToHarHttpVersion(protocol: CapturedRequest['protocol']): string {
  switch (protocol) {
    case 'http2':
      return 'HTTP/2.0';
    case 'quic':
      return 'HTTP/3.0';
    case 'http1':
    case 'websocket':
    case 'sse':
    default:
      return 'HTTP/1.1';
  }
}

/**
 * Convert captured requests to HAR format
 */
export function requestsToHar(
  requests: CapturedRequest[],
  requestBodies?: Map<string, Uint8Array>,
  responseBodies?: Map<string, Uint8Array>,
  options?: ExportOptions
): Har {
  const entries: HarEntry[] = requests.map(request => {
    const url = resolveRequestUrl(request);
    const safeRequestHeaders = options?.includeSensitive
      ? request.requestHeaders
      : redactHeaders(request.requestHeaders);
    const safeResponseHeaders = request.responseHeaders
      ? options?.includeSensitive
        ? request.responseHeaders
        : redactHeaders(request.responseHeaders)
      : null;
    
    // Parse query string
    const queryString = Array.from(url.searchParams.entries()).map(([name, value]) => ({
      name,
      value,
    }));

    // Convert headers to HAR format
    const requestHeaders = Object.entries(safeRequestHeaders).map(([name, value]) => ({
      name,
      value,
    }));

    const responseHeaders = safeResponseHeaders
      ? Object.entries(safeResponseHeaders).flatMap(([name, value]) =>
          // Repeated Set-Cookie headers are captured joined with newlines
          (name.toLowerCase() === 'set-cookie' ? value.split('\n') : [value]).map((v) => ({
            name,
            value: v,
          }))
        )
      : [];

    // Parse cookies from headers
    const requestCookieHeader = getHeader(safeRequestHeaders, 'cookie');
    const responseCookieHeader = getHeader(safeResponseHeaders, 'set-cookie');
    const requestCookies =
      requestCookieHeader && requestCookieHeader !== REDACTED_HEADER_VALUE
        ? parseCookies(requestCookieHeader)
        : [];
    const responseCookies =
      responseCookieHeader && responseCookieHeader !== REDACTED_HEADER_VALUE
        ? parseSetCookies(responseCookieHeader)
        : [];

    // Get body content
    const reqBody = requestBodies?.get(request.id) ?? request.requestBody ?? undefined;
    const resBody = responseBodies?.get(request.id) ?? request.responseBody ?? undefined;
    const httpVersion = protocolToHarHttpVersion(request.protocol);
    const responseSize = request.responseSize ?? resBody?.length ?? 0;
    const requestSize = request.requestSize > 0 ? request.requestSize : reqBody?.length ?? 0;

    const entry: HarEntry = {
      startedDateTime: new Date(request.timestamp).toISOString(),
      time: request.durationMs ?? 0,
      request: {
        method: request.method,
        url: url.toString(),
        httpVersion,
        cookies: requestCookies,
        headers: requestHeaders,
        queryString,
        headersSize: calculateHeadersSize(safeRequestHeaders),
        bodySize: requestSize,
      },
      response: {
        status: request.responseStatus ?? 0,
        statusText: getStatusText(request.responseStatus ?? 0),
        httpVersion,
        cookies: responseCookies,
        headers: responseHeaders,
        content: {
          size: responseSize,
          mimeType: request.contentType || getHeader(safeResponseHeaders, 'content-type') || 'application/octet-stream',
        },
        redirectURL: getHeader(safeResponseHeaders, 'location') || '',
        headersSize: calculateHeadersSize(safeResponseHeaders || {}),
        bodySize: responseSize,
      },
      cache: {},
      timings: {
        blocked: -1,
        dns: -1,
        connect: request.timing?.connectMs ?? -1,
        send: -1,
        wait: request.timing?.waitMs ?? request.durationMs ?? -1,
        receive: request.timing?.receiveMs ?? -1,
        ssl: -1,
      },
    };

    // Add request body if available
    if (reqBody && reqBody.length > 0) {
      const decodedReq = decodeUtf8Strict(reqBody);
      if (decodedReq !== null) {
        entry.request.postData = {
          mimeType: getHeader(safeRequestHeaders, 'content-type') || 'application/octet-stream',
          text: decodedReq,
        };
      }
    }

    // Add response body if available (UTF-8 text or base64 for binary payloads)
    if (resBody && resBody.length > 0) {
      const decodedRes = decodeUtf8Strict(resBody);
      if (decodedRes !== null) {
        entry.response.content.text = decodedRes;
      } else {
        entry.response.content.text = uint8ArrayToBase64(resBody);
        entry.response.content.encoding = 'base64';
      }
    }

    return entry;
  });

  return {
    log: {
      version: '1.2',
      creator: {
        name: 'PostGate',
        version: '0.1.0',
      },
      entries,
    },
  };
}

/**
 * Export requests as HAR file (asks the user where to save it)
 */
export async function exportToHar(
  requests: CapturedRequest[],
  requestBodies?: Map<string, Uint8Array>,
  responseBodies?: Map<string, Uint8Array>,
  options?: ExportOptions
): Promise<void> {
  const har = requestsToHar(requests, requestBodies, responseBodies, options);
  const json = JSON.stringify(har, null, 2);
  await saveFile(`postgate-export-${new Date().toISOString().split('T')[0]}.har`, json);
}

/**
 * Convert a request to cURL command
 */
export function requestToCurl(
  request: CapturedRequest,
  requestBody?: Uint8Array,
  options?: ExportOptions
): string {
  const parts: string[] = ['curl'];
  const fullUrl = /^(https?|wss?):\/\//i.test(request.url)
    ? request.url
    : resolveRequestUrl(request).toString();

  // Method (if not GET)
  if (request.method !== 'GET') {
    parts.push(`-X '${escapeShell(request.method)}'`);
  }

  // URL
  parts.push(`'${escapeShell(fullUrl)}'`);

  // Headers
  const effectiveHeaders = options?.includeSensitive
    ? request.requestHeaders
    : redactHeaders(request.requestHeaders);
  for (const [name, value] of Object.entries(effectiveHeaders)) {
    // Skip pseudo-headers and host (curl adds it)
    if (name.startsWith(':') || name.toLowerCase() === 'host') continue;
    // Skip content-length (curl calculates it)
    if (name.toLowerCase() === 'content-length') continue;
    
    parts.push(`-H '${escapeShell(name)}: ${escapeShell(value)}'`);
  }

  // Body
  const bodyBytes = requestBody ?? request.requestBody ?? undefined;
  if (bodyBytes && bodyBytes.length > 0) {
    const text = decodeUtf8Strict(bodyBytes);
    if (text !== null) {
      // Always use --data-raw so pre-encoded form bodies are not double-encoded
      // and payloads starting with '@' are not treated as local file reads.
      parts.push(`--data-raw '${escapeShell(text)}'`);
    } else {
      parts.push('--data-binary @-');
    }
  }

  // Additional flags
  parts.push('-v'); // Verbose
  parts.push('--compressed'); // Accept compression

  return parts.join(' \\\n  ');
}

/**
 * Copy request as cURL to clipboard
 */
export async function copyAsCurl(
  request: CapturedRequest,
  requestBody?: Uint8Array,
  options?: ExportOptions
): Promise<void> {
  const curl = requestToCurl(request, requestBody, options);
  await navigator.clipboard.writeText(curl);
}

/**
 * Convert a request to fetch() code
 */
export function requestToFetch(
  request: CapturedRequest,
  requestBody?: Uint8Array,
  options?: ExportOptions
): string {
  const optionsList: string[] = [];
  const fullUrl = /^(https?|wss?):\/\//i.test(request.url)
    ? request.url
    : resolveRequestUrl(request).toString();
  
  // Method
  optionsList.push(`method: ${JSON.stringify(request.method)}`);

  // Headers
  const headers: Record<string, string> = {};
  const effectiveHeaders = options?.includeSensitive
    ? request.requestHeaders
    : redactHeaders(request.requestHeaders);
  for (const [name, value] of Object.entries(effectiveHeaders)) {
    if (name.startsWith(':') || name.toLowerCase() === 'host') continue;
    if (name.toLowerCase() === 'content-length') continue;
    headers[name] = value;
  }
  
  if (Object.keys(headers).length > 0) {
    optionsList.push(`headers: ${JSON.stringify(headers, null, 2).split('\n').join('\n  ')}`);
  }

  // Body
  const bodyBytes = requestBody ?? request.requestBody ?? undefined;
  if (bodyBytes && bodyBytes.length > 0) {
    const text = decodeUtf8Strict(bodyBytes);
    if (text !== null) {
      const contentType = getHeader(effectiveHeaders, 'content-type') || '';
      
      if (contentType.includes('json') && !hasLossyNumbers(text)) {
        try {
          const json = JSON.parse(text);
          optionsList.push(`body: JSON.stringify(${JSON.stringify(json, null, 2).split('\n').join('\n  ')})`);
        } catch {
          optionsList.push(`body: ${JSON.stringify(text)}`);
        }
      } else {
        optionsList.push(`body: ${JSON.stringify(text)}`);
      }
    } else {
      optionsList.push(`body: /* binary data */ undefined`);
    }
  }

  return `fetch(${JSON.stringify(fullUrl)}, {
  ${optionsList.join(',\n  ')}
})
  .then(response => response.json())
  .then(data => console.log(data))
  .catch(error => console.error('Error:', error));`;
}

// Helper functions

function escapeShell(str: string): string {
  return str.replace(/'/g, "'\\''");
}

function parseCookies(cookieHeader: string): Array<{ name: string; value: string }> {
  if (!cookieHeader) return [];
  
  return cookieHeader.split(';').map(cookie => {
    const [name, ...valueParts] = cookie.trim().split('=');
    return {
      name: name?.trim() || '',
      value: valueParts.join('=').trim(),
    };
  }).filter(c => c.name);
}

function parseSetCookies(setCookieHeader: string): Array<{ name: string; value: string }> {
  if (!setCookieHeader) return [];
  
  // Repeated Set-Cookie headers are captured joined with newlines
  return setCookieHeader.split('\n').map(cookie => {
    const [nameValue] = cookie.split(';');
    const [name, ...valueParts] = nameValue.trim().split('=');
    return {
      name: name?.trim() || '',
      value: valueParts.join('=').trim(),
    };
  }).filter(c => c.name);
}

function calculateHeadersSize(headers: Record<string, string>): number {
  let size = 0;
  for (const [name, value] of Object.entries(headers)) {
    size += name.length + value.length + 4; // ": " and "\r\n"
  }
  return size;
}

function getStatusText(status: number): string {
  const statusTexts: Record<number, string> = {
    100: 'Continue',
    101: 'Switching Protocols',
    200: 'OK',
    201: 'Created',
    202: 'Accepted',
    204: 'No Content',
    301: 'Moved Permanently',
    302: 'Found',
    303: 'See Other',
    304: 'Not Modified',
    307: 'Temporary Redirect',
    308: 'Permanent Redirect',
    400: 'Bad Request',
    401: 'Unauthorized',
    403: 'Forbidden',
    404: 'Not Found',
    405: 'Method Not Allowed',
    408: 'Request Timeout',
    409: 'Conflict',
    410: 'Gone',
    413: 'Payload Too Large',
    415: 'Unsupported Media Type',
    429: 'Too Many Requests',
    500: 'Internal Server Error',
    501: 'Not Implemented',
    502: 'Bad Gateway',
    503: 'Service Unavailable',
    504: 'Gateway Timeout',
  };
  
  return statusTexts[status] || 'Unknown';
}

/**
 * Parse HAR file and convert to CapturedRequest array
 */
export function parseHar(harContent: string): CapturedRequest[] {
  const har: Har = JSON.parse(harContent);
  
  return har.log.entries.map((entry, index) => {
    const url = new URL(entry.request.url);
    
    // Convert headers from array to object
    const requestHeaders: Record<string, string> = {};
    for (const header of entry.request.headers) {
      requestHeaders[header.name.toLowerCase()] = header.value;
    }
    
    const responseHeaders: Record<string, string> = {};
    for (const header of entry.response.headers) {
      const name = header.name.toLowerCase();
      responseHeaders[name] =
        name === 'set-cookie' && responseHeaders[name]
          ? `${responseHeaders[name]}\n${header.value}`
          : header.value;
    }
    
    // Parse protocol
    const httpVersion = entry.request.httpVersion.toLowerCase();
    let protocol: CapturedRequest['protocol'] = 'http1';
    if (httpVersion.includes('2')) {
      protocol = 'http2';
    } else if (httpVersion.includes('3') || httpVersion.includes('quic')) {
      protocol = 'quic';
    }
    
    // Generate unique ID
    const id = `har-${Date.now()}-${index}`;
    
    // Parse request body
    let requestBody: Uint8Array | null = null;
    if (entry.request.postData?.text) {
      requestBody = new TextEncoder().encode(entry.request.postData.text);
    }
    
    // Parse response body (honoring base64 encoding for binary HAR payloads)
    let responseBody: Uint8Array | null = null;
    if (entry.response.content.text) {
      if (entry.response.content.encoding?.toLowerCase() === 'base64') {
        try {
          responseBody = base64ToUint8Array(entry.response.content.text);
        } catch {
          responseBody = new TextEncoder().encode(entry.response.content.text);
        }
      } else {
        responseBody = new TextEncoder().encode(entry.response.content.text);
      }
    }
    
    return {
      id,
      timestamp: new Date(entry.startedDateTime).getTime(),
      method: entry.request.method,
      url: entry.request.url,
      host: url.host,
      path: url.pathname + url.search,
      requestHeaders: redactHeaders(requestHeaders),
      requestBody,
      responseStatus: entry.response.status,
      responseHeaders: redactHeaders(responseHeaders),
      responseBody,
      durationMs: entry.time > 0 ? entry.time : null,
      matchedRules: [],
      protocol,
      tlsInfo: url.protocol === 'https:' ? { version: 'TLS 1.2', cipher: '', serverName: url.host } : null,
      contentType: entry.response.content.mimeType || null,
      requestSize: entry.request.bodySize > 0 ? entry.request.bodySize : requestBody?.length ?? 0,
      responseSize: entry.response.bodySize > 0 ? entry.response.bodySize : responseBody?.length ?? null,
      remoteAddr: null,
    };
  });
}

/**
 * Import HAR file via file picker
 */
export async function importFromHar(): Promise<CapturedRequest[]> {
  return new Promise((resolve, reject) => {
    const input = document.createElement('input');
    input.type = 'file';
    input.accept = '.har,application/json';
    
    input.onchange = async (e) => {
      const file = (e.target as HTMLInputElement).files?.[0];
      if (!file) {
        resolve([]);
        return;
      }
      
      try {
        const content = await file.text();
        const requests = parseHar(content);
        resolve(requests);
      } catch (error) {
        reject(new Error(`Failed to parse HAR file: ${error}`));
      }
    };
    
    input.oncancel = () => {
      resolve([]);
    };
    
    input.click();
  });
}
