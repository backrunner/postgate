---
title: Matching and filters
description: Match by domain, URL, path, wildcard, regular expression, method, protocol, headers, and status.
navTitle: Matching and filters
order: 11
---

# Matching and filters

The first token in a rule selects the traffic to match. Use the narrowest pattern that still expresses your intent.

## Common patterns

```text
# all requests to a domain
api.example.com host://localhost:3000

# URL or path prefix
https://api.example.com/v1/ host://localhost:3000

# wildcard
*.example.com resHeaders://x-environment=local

# regular expression
/^https:\/\/api\.example\.com\/v[12]\//i reqHeaders://x-debug=1

# port
:8080 reqDelay://100

# exactly this URL, without subpaths
$https://api.example.com/v1/user file:///Users/me/fixtures/user.json
```

- A domain also matches its subdomains. `*.example.com` matches subdomains at any depth, but not `example.com` itself.
- A path is a prefix that ends at a segment boundary: `/v1` matches `/v1` and `/v1/users`, not `/v10`.
- A query in the pattern has to match: `api.example.com/list?type=1` matches `/list?type=1&page=2`, not `/list`.

PostGate supports domain, full-URL, path-prefix, exact, wildcard, regular-expression, scheme-free, and port patterns. Where negation is supported, prefix the pattern with `!` to exclude matching traffic.

## Inline filters

Filters narrow a matching pattern without changing its action:

```text
api.example.com filter://m:POST reqHeaders://x-write=1
api.example.com filter://p:https resHeaders://strict-transport-security=
api.example.com filter://port:443 reqHeaders://x-tls=1
api.example.com filter://h:content-type=json resDelay://200
api.example.com filter:///\/v2\//i reqHeaders://x-api-version=2
```

Supported filters include method, protocol, port, content type, header, host, client IP, include/exclude patterns, and response status.

`filter://` keeps the traffic it describes. Start the value with `!` to keep everything else, or use `excludeFilter://`:

```text
api.example.com filter://!m:OPTIONS reqHeaders://x-debug=1
api.example.com excludeFilter://*/health resDelay://200
```

Different kinds of filters all have to match. When a rule has several URL filters, one match is enough.

## Rule ordering

Rules apply from top to bottom, first across groups and then within a group. When several matching rules set the same thing, the first one wins, so put specific rules above broad ones:

```text
api.example.com/v1/user file:///Users/me/fixtures/user.json
api.example.com http://127.0.0.1:3000
```

- Only one rule decides where a response comes from. URL mappings, `file`, `mock`, redirects, and `statusCode` compete with each other.
- Actions that can be combined, such as headers, query parameters, and appended content, apply from every matching rule. If two of them set the same header, the first one wins.

Keep environment-wide headers and traffic controls in separate groups so they can be enabled or disabled independently.
