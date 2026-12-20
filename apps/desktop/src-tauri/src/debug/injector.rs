// Script injector for HTML responses with Chobitsu CDP support

use regex::Regex;
use std::sync::OnceLock;

static HEAD_REGEX: OnceLock<Regex> = OnceLock::new();
static BODY_REGEX: OnceLock<Regex> = OnceLock::new();
static META_REGEX: OnceLock<Regex> = OnceLock::new();
static CSP_HTTP_EQUIV_REGEX: OnceLock<Regex> = OnceLock::new();

/// Script injector for inserting debug scripts into HTML responses
pub struct ScriptInjector {
    debug_port: u16,
}

impl ScriptInjector {
    pub fn new(debug_port: u16) -> Self {
        Self { debug_port }
    }

    /// Get the inject script content with Chobitsu CDP support
    pub fn get_inject_script(&self) -> String {
        format!(
            r#"<script data-postgate-inject="true">
(function() {{
  'use strict';

  // Prevent double injection
  if (window.__POSTGATE_DEBUG_INJECTED__) return;
  window.__POSTGATE_DEBUG_INJECTED__ = true;

  const POSTGATE_DEBUG_PORT = {port};
  const WS_URL = 'ws://127.0.0.1:' + POSTGATE_DEBUG_PORT;

  // Capture un-hijacked console references up front so internal [PostGate]
  // diagnostics never recurse into our console wrapper or pollute page logs.
  var originalConsole = {{}};
  var consoleMethods = ['log', 'info', 'warn', 'error', 'debug', 'trace', 'clear'];
  consoleMethods.forEach(function(m) {{
    originalConsole[m] = typeof console[m] === 'function' ? console[m].bind(console) : function() {{}};
  }});
  function pgLog(level) {{
    var fn = originalConsole[level] || originalConsole.log;
    var args = Array.prototype.slice.call(arguments, 1);
    try {{ fn.apply(console, args); }} catch (_) {{}}
  }}

  let ws = null;
  let sessionId = null;
  let chobitsu = null;
  let messageQueue = [];
  let reconnectAttempts = 0;
  let bootstrapTimer = null;
  let bootstrapStarted = false;
  let helloSent = false;
  const MAX_RECONNECT = 5;

  function flushMessageQueue() {{
    if (!ws || ws.readyState !== WebSocket.OPEN || !sessionId) return;
    while (messageQueue.length > 0) {{
      const msg = messageQueue.shift();
      ws.send(JSON.stringify(msg));
    }}
  }}

  function loadScript(src) {{
    return new Promise((resolve, reject) => {{
      const script = document.createElement('script');
      const timeout = setTimeout(() => {{
        script.remove();
        reject(new Error('Timed out loading ' + src));
      }}, 5000);

      script.src = src;
      script.async = true;
      script.onload = () => {{
        clearTimeout(timeout);
        if (window.chobitsu) {{
          resolve(window.chobitsu);
        }} else {{
          reject(new Error('Chobitsu failed to initialize from ' + src));
        }}
      }};
      script.onerror = () => {{
        clearTimeout(timeout);
        script.remove();
        reject(new Error('Failed to load ' + src));
      }};
      (document.head || document.documentElement).appendChild(script);
    }});
  }}

  // Prefer the copy bundled with PostGate so local debugging does not depend
  // on a third-party CDN. The HTTPS CDN remains a fallback for browsers that
  // reject an HTTP loopback script from a secure page.
  function loadChobitsu() {{
    if (window.chobitsu) return Promise.resolve(window.chobitsu);
    return loadScript('http://127.0.0.1:{port}/__postgate/chobitsu.js')
      .catch(() => loadScript('https://cdn.jsdelivr.net/npm/chobitsu@1.8.6/dist/chobitsu.min.js'));
  }}

  // Initialize Chobitsu and set up CDP message handling
  async function initChobitsu() {{
    try {{
      chobitsu = await loadChobitsu();

      // Set up message handler - forward CDP responses to PostGate
      chobitsu.setOnMessage((message) => {{
        send({{
          type: 'cdp',
          message: typeof message === 'string' ? JSON.parse(message) : message
        }});
      }});

      pgLog('log', '[PostGate] Chobitsu CDP initialized');
      return true;
    }} catch (err) {{
      pgLog('error', '[PostGate] Failed to initialize Chobitsu:', err);
      return false;
    }}
  }}

  async function bootstrapChobitsu(source) {{
    if (bootstrapStarted) return;
    bootstrapStarted = true;
    if (bootstrapTimer) {{
      clearTimeout(bootstrapTimer);
      bootstrapTimer = null;
    }}

    if (source && !window.chobitsu) {{
      try {{
        (0, eval)(source + '\n//# sourceURL=postgate://chobitsu.js');
      }} catch (err) {{
        pgLog('warn', '[PostGate] Failed to evaluate bundled Chobitsu:', err);
      }}
    }}

    const cdpReady = await initChobitsu();
    if (!helloSent && ws && ws.readyState === WebSocket.OPEN) {{
      helloSent = true;
      send({{
        type: 'hello',
        url: window.location.href,
        title: document.title,
        user_agent: navigator.userAgent,
        cdp_enabled: cdpReady
      }});
    }}
  }}

  // Connect to PostGate debug server
  function connect() {{
    try {{
      ws = new WebSocket(WS_URL);

      ws.onopen = function() {{
        reconnectAttempts = 0;
        bootstrapStarted = false;
        helloSent = false;
        pgLog('log', '[PostGate] Connected to debug server');

        if (window.chobitsu) {{
          void bootstrapChobitsu();
        }} else {{
          ws.send(JSON.stringify({{ type: 'get_chobitsu' }}));
          // Compatibility fallback for an older PostGate server.
          bootstrapTimer = setTimeout(() => void bootstrapChobitsu(), 1000);
        }}
      }};

      ws.onclose = function() {{
        ws = null;
        sessionId = null;
        if (bootstrapTimer) clearTimeout(bootstrapTimer);
        bootstrapTimer = null;
        pgLog('log', '[PostGate] Disconnected from debug server');
        
        if (reconnectAttempts < MAX_RECONNECT) {{
          reconnectAttempts++;
          const delay = Math.min(1000 * Math.pow(2, reconnectAttempts - 1), 10000);
          setTimeout(connect, delay);
        }}
      }};

      ws.onerror = function(err) {{
        pgLog('error', '[PostGate] WebSocket error:', err);
        ws = null;
      }};

      ws.onmessage = function(event) {{
        try {{
          const msg = JSON.parse(event.data);
          handleServerMessage(msg);
        }} catch (e) {{
          pgLog('error', '[PostGate] Failed to parse message:', e);
        }}
      }};
    }} catch (e) {{
      pgLog('error', '[PostGate] Failed to connect:', e);
    }}
  }}

  // Send message to PostGate server
  function send(msg) {{
    const isHello = msg && msg.type === 'hello';
    if (ws && ws.readyState === WebSocket.OPEN && (isHello || sessionId)) {{
      ws.send(JSON.stringify(msg));
    }} else {{
      messageQueue.push(msg);
    }}
  }}

  // Handle messages from PostGate server
  function handleServerMessage(msg) {{
    switch (msg.type) {{
      case 'chobitsu':
        void bootstrapChobitsu(msg.source);
        break;

      case 'welcome':
        sessionId = msg.session_id;
        pgLog('log', '[PostGate] Session established:', sessionId);
        flushMessageQueue();
        break;

      case 'cdp':
        // Forward CDP message to Chobitsu
        if (chobitsu && msg.message) {{
          chobitsu.sendRawMessage(JSON.stringify(msg.message));
        }}
        break;

      case 'eval':
        // Execute JavaScript code
        try {{
          const result = eval(msg.code);
          send({{
            type: 'eval_result',
            id: msg.id,
            result: serialize(result)
          }});
        }} catch (e) {{
          send({{
            type: 'eval_error',
            id: msg.id,
            error: {{ name: e.name, message: e.message, stack: e.stack }}
          }});
        }}
        break;

      case 'pong':
        break;

      default:
        pgLog('log', '[PostGate] Unknown message type:', msg.type);
    }}
  }}

  // Serialize values for transmission
	  function serialize(value, depth, seen) {{
	    depth = depth || 0;
	    seen = seen || new WeakSet();

    if (depth > 10) return {{ type: 'truncated', value: '[Max depth]' }};
    if (value === null) return {{ type: 'null' }};
    if (value === undefined) return {{ type: 'undefined' }};

    var t = typeof value;
    if (t === 'boolean') return {{ type: 'boolean', value: value }};
    if (t === 'number') return {{ type: 'number', value: value }};
    if (t === 'string') return {{ type: 'string', value: value.length > 10000 ? value.slice(0, 10000) + '...' : value }};
    if (t === 'function') return {{ type: 'function', value: value.name || 'anonymous' }};
    if (t === 'symbol') return {{ type: 'symbol', value: value.toString() }};
    if (t === 'bigint') return {{ type: 'bigint', value: value.toString() }};

    if (t === 'object') {{
      if (value instanceof Error) {{
        return {{ type: 'error', value: {{ name: value.name, message: value.message, stack: value.stack }} }};
      }}
      if (value instanceof Date) {{
        var ts = value.getTime();
        return {{ type: 'date', value: Number.isNaN(ts) ? 'Invalid Date' : value.toISOString() }};
      }}
      if (value instanceof RegExp) return {{ type: 'regexp', value: value.toString() }};
      if (typeof Element !== 'undefined' && value instanceof Element) {{
        return {{ type: 'element', value: {{ tag: value.tagName.toLowerCase(), id: value.id || null, classes: Array.from(value.classList) }} }};
      }}

      if (seen.has(value)) return {{ type: 'circular' }};
      seen.add(value);
      try {{
        if (Array.isArray(value)) {{
          return {{ type: 'array', value: value.slice(0, 100).map(function(v) {{ return serialize(v, depth + 1, seen); }}) }};
        }}

        var obj = {{}};
        var keys = Object.keys(value).slice(0, 50);
        for (var i = 0; i < keys.length; i++) {{
          try {{ obj[keys[i]] = serialize(value[keys[i]], depth + 1, seen); }}
          catch (e) {{ obj[keys[i]] = {{ type: 'error', value: {{ name: 'Error', message: 'Failed to serialize' }} }}; }}
        }}
        return {{ type: 'object', value: obj }};
      }} finally {{
        seen.delete(value);
      }}
    }}

	    return {{ type: 'unknown', value: String(value) }};
	  }}

	  function nextNetworkId() {{
	    return 'net-' + Date.now().toString(36) + '-' + Math.random().toString(36).slice(2);
	  }}

	  function headersToObject(headers) {{
	    var out = {{}};
	    if (!headers) return out;
	    try {{
	      if (headers instanceof Headers) {{
	        headers.forEach(function(value, key) {{ out[key] = value; }});
	        return out;
	      }}
	      if (Array.isArray(headers)) {{
	        headers.forEach(function(pair) {{
	          if (pair && pair.length >= 2) out[String(pair[0])] = String(pair[1]);
	        }});
	        return out;
	      }}
	      Object.keys(headers).forEach(function(key) {{
	        var value = headers[key];
	        if (value != null) out[key] = String(value);
	      }});
	    }} catch (_) {{}}
	    return out;
	  }}

	  function bodyPreview(body) {{
	    if (body == null) return null;
	    if (typeof body === 'string') return body.length > 10000 ? body.slice(0, 10000) + '...' : body;
	    if (body instanceof URLSearchParams) return body.toString();
	    if (body instanceof FormData) return '[FormData]';
	    if (body instanceof Blob) return '[Blob ' + body.size + ' bytes]';
	    if (body instanceof ArrayBuffer) return '[ArrayBuffer ' + body.byteLength + ' bytes]';
	    if (ArrayBuffer.isView(body)) return '[' + body.constructor.name + ' ' + body.byteLength + ' bytes]';
	    try {{ return JSON.stringify(body); }} catch (_) {{ return String(body); }}
	  }}

	  function requestInfoFromFetch(input, init) {{
	    var method = (init && init.method) || 'GET';
	    var url = '';
	    var headers = {{}};
	    var requestBody = init ? init.body : null;

	    try {{
	      if (input instanceof Request) {{
	        url = input.url;
	        method = (init && init.method) || input.method || method;
	        headers = headersToObject(input.headers);
	      }} else {{
	        url = String(input);
	      }}
	    }} catch (_) {{
	      url = String(input);
	    }}

	    if (init && init.headers) {{
	      Object.assign(headers, headersToObject(init.headers));
	    }}

	    return {{
	      method: String(method || 'GET').toUpperCase(),
	      url: url,
	      headers: headers,
	      body: bodyPreview(requestBody)
	    }};
	  }}

	  function sendNetworkStart(id, info, initiator) {{
	    send({{
	      type: 'network',
	      id: id,
	      phase: 'start',
	      method: info.method,
	      url: info.url,
	      request_headers: info.headers,
	      request_body: info.body,
	      initiator: initiator
	    }});
	  }}

	  function sendNetworkEnd(id, status, responseHeaders, startedAt) {{
	    send({{
	      type: 'network',
	      id: id,
	      phase: 'end',
	      status: status,
	      response_headers: responseHeaders || {{}},
	      duration_ms: Math.round(performance.now() - startedAt)
	    }});
	  }}

	  function installNetworkCapture() {{
	    if (window.__POSTGATE_NETWORK_CAPTURED__) return;
	    window.__POSTGATE_NETWORK_CAPTURED__ = true;

	    if (typeof window.fetch === 'function') {{
	      var originalFetch = window.fetch.bind(window);
	      window.fetch = function(input, init) {{
	        var id = nextNetworkId();
	        var startedAt = performance.now();
	        var info = requestInfoFromFetch(input, init);
	        sendNetworkStart(id, info, 'fetch');

	        return originalFetch(input, init).then(function(response) {{
	          sendNetworkEnd(id, response.status, headersToObject(response.headers), startedAt);
	          return response;
	        }}, function(error) {{
	          sendNetworkEnd(id, 0, {{}}, startedAt);
	          send({{
	            type: 'error',
	            error_type: 'NetworkError',
	            message: error && error.message ? error.message : String(error),
	            stack: error && error.stack ? error.stack : null
	          }});
	          throw error;
	        }});
	      }};
	    }}

	    if (typeof window.XMLHttpRequest === 'function') {{
	      var OriginalXHR = window.XMLHttpRequest;
	      var originalOpen = OriginalXHR.prototype.open;
	      var originalSetRequestHeader = OriginalXHR.prototype.setRequestHeader;
	      var originalSend = OriginalXHR.prototype.send;

	      OriginalXHR.prototype.open = function(method, url) {{
	        this.__postgateNetwork = {{
	          id: nextNetworkId(),
	          method: String(method || 'GET').toUpperCase(),
	          url: String(url || ''),
	          headers: {{}},
	          startedAt: 0
	        }};
	        return originalOpen.apply(this, arguments);
	      }};

	      OriginalXHR.prototype.setRequestHeader = function(name, value) {{
	        if (this.__postgateNetwork) {{
	          this.__postgateNetwork.headers[String(name)] = String(value);
	        }}
	        return originalSetRequestHeader.apply(this, arguments);
	      }};

	      OriginalXHR.prototype.send = function(body) {{
	        var info = this.__postgateNetwork || {{
	          id: nextNetworkId(),
	          method: 'GET',
	          url: '',
	          headers: {{}}
	        }};
	        info.startedAt = performance.now();
	        sendNetworkStart(info.id, {{
	          method: info.method,
	          url: info.url,
	          headers: info.headers,
	          body: bodyPreview(body)
	        }}, 'xhr');

	        this.addEventListener('loadend', function() {{
	          var responseHeaders = {{}};
	          try {{
	            var raw = this.getAllResponseHeaders();
	            raw.trim().split(/[\r\n]+/).forEach(function(line) {{
	              var idx = line.indexOf(':');
	              if (idx > 0) responseHeaders[line.slice(0, idx).trim().toLowerCase()] = line.slice(idx + 1).trim();
	            }});
	          }} catch (_) {{}}
	          sendNetworkEnd(info.id, this.status || 0, responseHeaders, info.startedAt);
	        }});

	        return originalSend.apply(this, arguments);
	      }};
	    }}
	  }}

	  // Capture console for fallback/legacy support (never throw into host page!)
  consoleMethods.forEach(function(method) {{
    console[method] = function() {{
      var args = Array.prototype.slice.call(arguments);
      originalConsole[method].apply(console, args);
      try {{
        send({{
          type: 'console',
          level: method,
          args: args.map(function(arg) {{
            try {{ return serialize(arg); }}
            catch (_) {{ return {{ type: 'unknown', value: '[Unserializable]' }}; }}
          }}),
          timestamp: Date.now(),
          stack: method === 'trace' ? new Error().stack : null
        }});
      }} catch (_) {{}}
    }};
  }});

  // Capture uncaught errors
  window.addEventListener('error', function(event) {{
    send({{
      type: 'error',
      error_type: event.error && event.error.name ? event.error.name : 'Error',
      message: event.message,
      stack: event.error ? event.error.stack : null,
      source_url: event.filename,
      line: event.lineno,
      column: event.colno,
      timestamp: Date.now()
    }});
  }});

  // Capture unhandled promise rejections
	  window.addEventListener('unhandledrejection', function(event) {{
	    var reason = event.reason;
	    send({{
      type: 'error',
      error_type: 'UnhandledRejection',
      message: reason && reason.message ? reason.message : String(reason),
      stack: reason ? reason.stack : null,
      timestamp: Date.now()
	    }});
	  }});

	  installNetworkCapture();

	  // Keep-alive ping
  setInterval(function() {{
    if (ws && ws.readyState === WebSocket.OPEN) {{
      send({{ type: 'ping' }});
    }}
  }}, 30000);

  // Start connection
  connect();

  pgLog('log', '[PostGate] Debug injection initialized (CDP enabled)');
}})();
</script>"#,
            port = self.debug_port
        )
    }

    /// Inject the debug script into an HTML response body
    pub fn inject_into_html(&self, html: &str) -> String {
        let script = self.get_inject_script();
        let html = Self::remove_csp_meta_tags(html);

        // Try to inject after <head>
        let head_regex = HEAD_REGEX.get_or_init(|| Regex::new(r"(?i)(<head[^>]*>)").unwrap());

        if let Some(caps) = head_regex.captures(&html) {
            if let Some(m) = caps.get(1) {
                let pos = m.end();
                let mut result = String::with_capacity(html.len() + script.len());
                result.push_str(&html[..pos]);
                result.push_str(&script);
                result.push_str(&html[pos..]);
                return result;
            }
        }

        // Fallback: inject after <body>
        let body_regex = BODY_REGEX.get_or_init(|| Regex::new(r"(?i)(<body[^>]*>)").unwrap());

        if let Some(caps) = body_regex.captures(&html) {
            if let Some(m) = caps.get(1) {
                let pos = m.end();
                let mut result = String::with_capacity(html.len() + script.len());
                result.push_str(&html[..pos]);
                result.push_str(&script);
                result.push_str(&html[pos..]);
                return result;
            }
        }

        // Last resort: prepend to document
        format!("{}{}", script, html)
    }

    fn remove_csp_meta_tags(html: &str) -> std::borrow::Cow<'_, str> {
        let meta_regex = META_REGEX
            .get_or_init(|| Regex::new(r#"(?is)<meta\b(?:[^>"']|"[^"]*"|'[^']*')*>"#).unwrap());
        let csp_http_equiv_regex = CSP_HTTP_EQUIV_REGEX.get_or_init(|| {
            Regex::new(
                r#"(?i)\bhttp-equiv\s*=\s*(?:"\s*content-security-policy(?:-report-only)?\s*"|'\s*content-security-policy(?:-report-only)?\s*'|content-security-policy(?:-report-only)?\b)"#,
            )
            .unwrap()
        });

        let mut matches = meta_regex
            .find_iter(html)
            .filter(|matched| csp_http_equiv_regex.is_match(matched.as_str()))
            .peekable();
        if matches.peek().is_none() {
            return std::borrow::Cow::Borrowed(html);
        }

        let mut sanitized = String::with_capacity(html.len());
        let mut cursor = 0;
        for matched in matches {
            sanitized.push_str(&html[cursor..matched.start()]);
            cursor = matched.end();
        }
        sanitized.push_str(&html[cursor..]);
        std::borrow::Cow::Owned(sanitized)
    }

    /// Check if a content type is HTML
    pub fn is_html_content_type(content_type: &str) -> bool {
        let ct = content_type.to_lowercase();
        ct.contains("text/html") || ct.contains("application/xhtml")
    }

    /// Check if already injected
    pub fn is_already_injected(html: &str) -> bool {
        html.contains("data-postgate-inject")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_inject_after_head() {
        let injector = ScriptInjector::new(9229);
        let html = "<html><head><title>Test</title></head><body>Hello</body></html>";
        let result = injector.inject_into_html(html);

        assert!(result.contains("data-postgate-inject"));
        assert!(result.contains("<head><script"));
        assert!(result.contains("chobitsu"));
        assert!(result.contains("get_chobitsu"));
        assert!(result.contains("postgate://chobitsu.js"));
    }

    #[test]
    fn test_inject_after_body_fallback() {
        let injector = ScriptInjector::new(9229);
        let html = "<html><body>Hello</body></html>";
        let result = injector.inject_into_html(html);

        assert!(result.contains("data-postgate-inject"));
        assert!(result.contains("<body><script"));
    }

    #[test]
    fn test_inject_removes_csp_meta_tags() {
        let injector = ScriptInjector::new(9229);
        let html = r#"<html><head>
            <meta content="default-src 'none'" HTTP-EQUIV="Content-Security-Policy">
            <meta http-equiv=content-security-policy-report-only content="script-src 'none'">
            <title>Test</title>
        </head><body>Hello</body></html>"#;
        let result = injector.inject_into_html(html);

        assert!(!result.to_lowercase().contains("http-equiv"));
        assert!(!result.contains("default-src 'none'"));
        assert!(!result.contains("script-src 'none'"));
        assert!(result.contains("<head><script"));
    }

    #[test]
    fn test_inject_preserves_non_csp_meta_tags() {
        let injector = ScriptInjector::new(9229);
        let html = r#"<html><head>
            <meta charset="utf-8">
            <meta name="viewport" content="width=device-width, initial-scale=1">
            <meta http-equiv="refresh" content="30">
        </head><body>Hello</body></html>"#;
        let result = injector.inject_into_html(html);

        assert!(result.contains(r#"<meta charset="utf-8">"#));
        assert!(result
            .contains(r#"<meta name="viewport" content="width=device-width, initial-scale=1">"#));
        assert!(result.contains(r#"<meta http-equiv="refresh" content="30">"#));
        assert!(result.contains("<head><script"));
    }

    #[test]
    fn test_is_html_content_type() {
        assert!(ScriptInjector::is_html_content_type("text/html"));
        assert!(ScriptInjector::is_html_content_type(
            "text/html; charset=utf-8"
        ));
        assert!(ScriptInjector::is_html_content_type(
            "application/xhtml+xml"
        ));
        assert!(!ScriptInjector::is_html_content_type("application/json"));
    }

    #[test]
    fn test_already_injected() {
        let injector = ScriptInjector::new(9229);
        let html = "<html><head></head><body>Hello</body></html>";
        let injected = injector.inject_into_html(html);

        assert!(ScriptInjector::is_already_injected(&injected));
        assert!(!ScriptInjector::is_already_injected(html));
    }
}
