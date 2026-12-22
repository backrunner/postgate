//! End-to-end checks of the rule pipeline: rule text → match → modification.

use super::*;
use crate::proxy::forward::ForwardTarget;
use crate::values::RequestCtx;
use bytes::Bytes;
use dashmap::DashMap;
use std::collections::HashMap;

struct Case {
    matched: Vec<MatchedRule>,
    url: String,
    method: String,
    headers: HashMap<String, String>,
    store: DashMap<String, String>,
}

fn case(rules: &str, method: &str, url: &str, headers: &[(&str, &str)]) -> Case {
    let parsed = parse_rules_report(rules);
    assert!(parsed.errors.is_empty(), "{:?}", parsed.errors);
    assert!(parsed.warnings.is_empty(), "{:?}", parsed.warnings);
    let engine = RuleEngine::new();
    engine.upsert_group(RuleGroup {
        id: "g".into(),
        name: "g".into(),
        folder: None,
        enabled: true,
        priority: 0,
        rules: parsed.rules,
        raw_content: rules.into(),
        created_at: 0,
        updated_at: 0,
        inline_values: parsed.inline_values,
    });
    let headers: HashMap<String, String> = headers
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    let parsed = url::Url::parse(url).unwrap();
    Case {
        matched: engine.match_request(
            method,
            parsed.host_str().unwrap(),
            &parsed[url::Position::BeforePath..],
            parsed.scheme(),
            parsed.port_or_known_default().unwrap(),
            &headers,
        ),
        url: url.to_string(),
        method: method.to_string(),
        headers,
        store: DashMap::new(),
    }
}

fn get(rules: &str, url: &str) -> Case {
    case(rules, "GET", url, &[])
}

impl Case {
    fn value(self, name: &str, content: &str) -> Self {
        self.store.insert(name.into(), content.into());
        self
    }

    fn request(&self, body: Option<&str>) -> RequestModification {
        let empty = HashMap::new();
        let ctx = RequestCtx {
            url: &self.url,
            method: &self.method,
            client_ip: "127.0.0.1",
            req_headers: &self.headers,
            query: &empty,
            req_cookies: &empty,
            now_ms: 0,
            response: None,
        };
        apply_request_rules_with_values(
            &self.matched,
            &self.url,
            &self.method,
            &self.headers,
            body.map(|b| Bytes::from(b.to_string())).as_ref(),
            &ResolveCtx {
                store: Some(&self.store),
                ctx: Some(&ctx),
                remote_resources: None,
            },
        )
    }

    fn response(&self, headers: &[(&str, &str)], status: u16, body: &str) -> ResponseModification {
        let headers: HashMap<String, String> = headers
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        apply_response_rules_with_values(
            &self.matched,
            &self.url,
            &self.method,
            &self.headers,
            &headers,
            status,
            Some(&Bytes::from(body.to_string())),
            headers.get("content-type").map(String::as_str),
            &ResolveCtx {
                store: Some(&self.store),
                ctx: Some(&RequestCtx {
                    url: &self.url,
                    method: &self.method,
                    req_headers: &self.headers,
                    ..RequestCtx::empty()
                }),
                remote_resources: None,
            },
        )
    }

    /// The upstream URL after `host://` / URL mapping.
    fn upstream(&self) -> String {
        let request = self.request(None);
        ForwardTarget::parse(
            &request.target_host.expect("a host rule"),
            &request.remaining_path.unwrap_or_default(),
            "http",
        )
        .unwrap()
        .build_url()
    }
}

#[test]
fn bare_host_keeps_the_request_path() {
    for pattern in [
        "a.com",
        "a.com/api",
        "http://a.com/api/",
        "$http://a.com/api/x",
        "/api",
        "/api/*",
        "*.com/api",
        "/a\\.com/",
        "^http://a.com/**",
    ] {
        assert_eq!(
            get(&format!("{pattern} host://1.2.3.4:81"), "http://a.com/api/x?q=1").upstream(),
            "http://1.2.3.4:81/api/x?q=1",
            "{pattern}"
        );
    }
}

#[test]
fn url_mapping_appends_what_the_pattern_left_over() {
    for (rule, expected) in [
        ("a.com http://b.com", "http://b.com/api/x?q=1"),
        ("a.com/api http://b.com/v2", "http://b.com/v2/x?q=1"),
        ("*.com http://b.com", "http://b.com/api/x?q=1"),
        ("a.com/api/* http://b.com/v2/", "http://b.com/v2/x?q=1"),
        ("a.com/api http://b.com/v2?k=0", "http://b.com/v2/x?k=0&q=1"),
        ("$http://a.com/api/x http://b.com/y", "http://b.com/y?q=1"),
        ("/api\\/(.*)\\?/ http://b.com/$1.json", "http://b.com/x.json"),
        ("*.com http://$1.test", "http://a.test/api/x?q=1"),
        ("a.com localhost:3000/base", "http://localhost:3000/base/api/x?q=1"),
        ("a.com host://1.1.1.1\na.com http://b.com", "http://b.com/api/x?q=1"),
    ] {
        assert_eq!(get(rule, "http://a.com/api/x?q=1").upstream(), expected, "{rule}");
    }
}

#[test]
fn patterns_match_like_documented() {
    let hits = |pattern: &str, url: &str| {
        !get(&format!("{pattern} statusCode://200"), url).matched.is_empty()
    };
    for (pattern, url) in [
        ("localhost/api", "http://localhost/api/x"),
        ("localhost:3000/api", "http://localhost:3000/api"),
        ("localhost:3000", "http://localhost:3000/"),
        ("/api/*", "https://any.com/api/x"),
        ("/api/**", "https://any.com/api/x/y"),
        ("*.a.com/api", "https://x.a.com/api/deep?q=1"),
        ("*.a.com", "https://x.y.a.com/"),
        ("https://*.a.com/x", "https://b.a.com/x/y"),
        ("https://a.com/*/x", "https://a.com/1/x"),
        ("a.com/api?type=1", "http://a.com/api?type=1&b=2"),
        ("**.a.com/x?id=*", "http://b.a.com/x?id=9"),
        ("a.com:443", "https://a.com/"),
        ("360.cn", "http://360.cn/"),
        ("127.0.0.1:3000", "http://127.0.0.1:3000/x"),
        ("$a.com/x", "http://a.com/x"),
        ("$a.com/x", "https://a.com/x?q=1"),
        ("$a.com", "https://a.com/"),
        ("$a.com:81/x", "http://a.com:81/x"),
        ("$https://a.com/x", "https://a.com/x"),
    ] {
        assert!(hits(pattern, url), "{pattern} should match {url}");
    }
    for (pattern, url) in [
        ("/api/*", "https://any.com/v1/api/x"),
        ("*.a.com/api", "https://x.a.com/apis"),
        ("https://*.a.com/x", "http://b.a.com/x"),
        ("a.com/api?type=1", "http://a.com/api?type=2"),
        ("a.com/api?type=1", "http://a.com/api"),
        ("a.com:443", "http://a.com/"),
        ("localhost:3000/api", "http://localhost:4000/api"),
        ("$a.com/x", "http://a.com/x/y"),
        ("$a.com/x", "http://b.a.com/x"),
        ("$a.com", "http://a.com/x"),
        ("$https://a.com/x", "http://a.com/x"),
    ] {
        assert!(!hits(pattern, url), "{pattern} should not match {url}");
    }
}

#[test]
fn operators_before_patterns_and_trailing_comments() {
    assert_eq!(get("1.2.3.4 360.cn # why", "http://360.cn/a").upstream(), "http://1.2.3.4/a");
    assert_eq!(get("a.com 1.2.3.4", "http://a.com/a").upstream(), "http://1.2.3.4/a");
    let rule = "127.0.0.1:81 m:GET ua://x";
    assert_eq!(get(rule, "http://127.0.0.1:81/").request(None).headers["user-agent"], "x");
}

#[test]
fn url_filters_accept_wildcards() {
    for (filter, url, expected) in [
        ("*/api", "http://a.com/api", true),
        ("*/api", "http://a.com/api/x?q=1", true),
        ("*/api", "http://a.com/apis", false),
        ("**/x", "http://a.com/x", true),
        ("*.a.com/x", "http://b.a.com/x", true),
        ("*.a.com/x", "http://b.a.com/y", false),
        ("http://*/x", "https://a.com/x", false),
        ("*.com", "http://a.com/x", true),
        ("*.net", "http://a.com/x", false),
        (".png", "http://a.com/i/1.png?v=2", true),
        ("a.com/x", "http://a.com/x", true),
    ] {
        let hits = |operator: &str| {
            !get(&format!("a.com ua://x {operator}://{filter}"), url).matched.is_empty()
        };
        assert_eq!(hits("filter"), expected, "filter {filter} on {url}");
        assert_eq!(hits("includeFilter"), expected, "includeFilter {filter} on {url}");
        assert_eq!(hits("excludeFilter"), !expected, "excludeFilter {filter} on {url}");
    }
}

#[test]
fn include_and_exclude_accept_request_properties() {
    let rule = "a.com ua://x excludeFilter://m:POST includeFilter://h:x-env=dev";
    let applies = |method, env| !case(rule, method, "http://a.com/", &[("x-env", env)]).matched.is_empty();
    assert!(applies("GET", "dev"));
    assert!(!applies("POST", "dev"));
    assert!(!applies("GET", "prod") || {
        // Undecided while matching because it could be a response header.
        let request = case(rule, "GET", "http://a.com/", &[("x-env", "prod")]);
        !request.request(None).headers.contains_key("user-agent")
    });

    let rule = "a.com resBody://gone includeFilter://s:4xx";
    let body = |status| get(rule, "http://a.com/").response(&[], status, "up").body.unwrap();
    assert_eq!(body(404), "gone");
    assert_eq!(body(200), "up");
    assert!(!parse_rules_report("a.com ua://x s:abc").errors.is_empty());
}

#[test]
fn headers_keep_commas_and_accept_query_style() {
    let request = get(
        "a.com reqHeaders://a=1&b=2,c=3 reqHeaders://(cache-control: no-cache, no-store) reqHeaders://{more}",
        "http://a.com/",
    )
    .value("more", "accept: text/html, */*;q=0.1\nx-url: http://b.com/?a=1&b=2")
    .request(None);
    for (name, value) in [
        ("a", "1"),
        ("b", "2"),
        ("c", "3"),
        ("cache-control", "no-cache, no-store"),
        ("accept", "text/html, */*;q=0.1"),
        ("x-url", "http://b.com/?a=1&b=2"),
    ] {
        assert_eq!(request.headers[name], value, "{name}");
    }
}

#[test]
fn replacements_accept_the_documented_syntax() {
    for (rule, expected) in [
        ("resReplace://a=b", "b-b-c1"),
        ("resReplace://a->b", "b-b-c1"),
        ("resReplace://a=b&c=d", "b-b-d1"),
        ("resReplace:///A/i=<$&>", "<a>-<a>-c1"),
        ("resReplace:///c(\\d)/=$1px", "a-a-1px"),
        (r#"resReplace://{"a":"b"}"#, "b-b-c1"),
        ("resReplace://{pairs}", "z-z-c1"),
    ] {
        let response = get(&format!("a.com {rule}"), "http://a.com/")
            .value("pairs", "a=z")
            .response(&[], 200, "a-a-c1");
        assert_eq!(response.body.unwrap(), expected, "{rule}");
    }
    let request = get("a.com pathReplace://v1=v2&x=y", "http://a.com/v1/x?k=x").request(None);
    assert_eq!(request.path.as_deref(), Some("/v2/y"));
    assert_eq!(request.query_params.as_deref(), Some("k=y"));
}

#[test]
fn query_rules_accumulate_without_reencoding() {
    let rule = "a.com urlParams://a=1&s=x%20y\na.com urlParams://a=2&b=3 params://c=4";
    let request = get(rule, "http://a.com/?sig=a%2Bb/c&a=0").request(None);
    assert_eq!(request.body, None);
    let query = request.query_params.unwrap();
    let mut parts: Vec<_> = query.split('&').collect();
    parts.sort_unstable();
    assert_eq!(parts, ["a=1", "b=3", "c=4", "s=x%20y", "sig=a%2Bb/c"]);

    let post = case(
        "a.com params://b=2",
        "POST",
        "http://a.com/",
        &[("content-type", "application/x-www-form-urlencoded")],
    );
    assert_eq!(post.request(Some("z=1&b=1")).body.unwrap(), "z=1&b=2");
}

#[test]
fn values_and_templates_work_in_every_operator() {
    let request = get(
        "a.com ua://{agent} referer://`https://${hostname}${path}` auth://{login} reqCookies://{jar}\n\
         a.com redirect://`https://b.com${url.path}`",
        "http://a.com/p?q=1",
    )
    .value("agent", "Bot/1.0")
    .value("login", "u:p")
    .value("jar", "a=1; b=2")
    .request(None);
    assert_eq!(request.headers["user-agent"], "Bot/1.0");
    assert_eq!(request.headers["referer"], "https://a.com/p?q=1");
    assert_eq!(request.headers["authorization"], "Basic dTpw");
    assert_eq!(request.headers["cookie"], "a=1; b=2");
    assert_eq!(request.short_circuit.unwrap().headers["location"], "https://b.com/p?q=1");
    assert_eq!(
        get("a.com host://{dev}", "http://a.com/x").value("dev", "1.1.1.1:3").upstream(),
        "http://1.1.1.1:3/x"
    );
}

#[test]
fn templates_work_in_actions_with_several_values() {
    let request = get(
        "a.com reqHeaders://`x-path=${path}&x-fixed=1&x-method=${method}` urlParams://`m=${method}`\n\
         a.com reqHeaders://(`x-text: ${hostname} rocks`) reqCookies://`h=${hostname}&b=2`\n\
         a.com auth://`${hostname}:pw`",
        "http://a.com/p",
    )
    .request(None);
    assert_eq!(request.headers["x-path"], "/p");
    assert_eq!(request.headers["x-fixed"], "1");
    assert_eq!(request.headers["x-method"], "GET");
    assert_eq!(request.headers["x-text"], "a.com rocks");
    assert_eq!(request.headers["cookie"], "b=2; h=a.com");
    assert_eq!(request.headers["authorization"], "Basic YS5jb206cHc=");
    assert_eq!(request.query_params.unwrap(), "m=GET");

    let response = get(
        "a.com resHeaders://`x-a=${path}&x-s=${statusCode}&x-t=${resHeaders.server}`\n\
         a.com resReplace://`up=${method}`",
        "http://a.com/p",
    )
    .response(&[("server", "s1")], 201, "up");
    assert_eq!(response.headers["x-s"], "201");
    assert_eq!(response.headers["x-t"], "s1");
    assert_eq!(response.headers["x-a"], "/p");
    assert_eq!(response.body.unwrap(), "GET");
}

#[test]
fn request_cookies_replace_same_name() {
    let request = case("a.com reqCookies://a=9&c=3", "GET", "http://a.com/", &[("cookie", "a=1; b=2")])
        .request(None);
    assert_eq!(request.headers["cookie"], "a=9; b=2; c=3");
}

#[test]
fn files_report_missing_and_serve_index() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("index.html"), "home").unwrap();
    let served = |rule: String| {
        let response = get(&rule, "http://a.com/").request(None).short_circuit.unwrap();
        (response.status, response.body)
    };
    let dir = dir.path().display();
    assert_eq!(served(format!("a.com file://{dir}")), (200, "home".into()));
    assert_eq!(served(format!("a.com file://{dir}/no|{dir}/index.html")), (200, "home".into()));
    assert_eq!(served(format!("a.com file://{dir}/nope.js")).0, 404);
    assert_eq!(served("a.com file://{nope}".into()).0, 404);
    assert_eq!(served("a.com mock://({\"a\":1})".into()), (200, "{\"a\":1}".into()));
}

#[test]
fn types_and_charsets() {
    let ct = |rule: &str| {
        get(&format!("a.com {rule}"), "http://a.com/")
            .response(&[("content-type", "text/html; charset=gbk")], 200, "")
            .headers["content-type"]
            .clone()
    };
    assert_eq!(ct("resType://json"), "application/json; charset=gbk");
    assert_eq!(ct("resType://txt;charset=utf-8"), "text/plain; charset=utf-8");
    assert_eq!(ct("resCharset://utf-8"), "text/html; charset=utf-8");
    let request = case("a.com reqType://form", "POST", "http://a.com/", &[]).request(None);
    assert_eq!(request.headers["content-type"], "application/x-www-form-urlencoded");
}

#[test]
fn cors_never_combines_credentials_with_a_wildcard() {
    let cors = |rule: &str| {
        case(&format!("a.com {rule}"), "GET", "http://a.com/", &[("origin", "http://b.com")])
            .response(&[], 200, "")
            .headers
    };
    let open = cors("resCors://*");
    assert_eq!(open["access-control-allow-origin"], "*");
    assert!(!open.contains_key("access-control-allow-credentials"));
    let enabled = cors("resCors://enable");
    assert_eq!(enabled["access-control-allow-origin"], "http://b.com");
    assert_eq!(enabled["access-control-allow-credentials"], "true");
}

#[test]
fn injected_text_is_unwrapped() {
    let response = get("a.com htmlAppend://(<p>a b</p>) resAppend://(!) resPrepend://don't", "http://a.com/")
        .response(&[("content-type", "text/html")], 200, "x");
    assert_eq!(response.body.unwrap(), "don'tx<p>a b</p>!");
    let response = get("a.com json://{data}", "http://a.com/")
        .value("data", "[1]")
        .response(&[], 200, "x");
    assert_eq!(response.body.unwrap(), "[1]");
}

#[test]
fn replace_status_still_contacts_upstream() {
    let case = get("a.com replaceStatus://503 responseFor://me", "http://a.com/");
    assert!(case.request(None).short_circuit.is_none());
    assert!(rules_have_response_actions(&case.matched));
    let response = case.response(&[], 200, "");
    assert_eq!(response.status_code, Some(503));
    assert_eq!(response.headers["x-whistle-response-for"], "me");
}

#[test]
fn conditional_headers_are_dropped_when_the_body_is_rewritten() {
    let headers = [("if-none-match", "\"1\""), ("accept", "*/*")];
    let keeps = |rule: &str| {
        case(rule, "GET", "http://a.com/", &headers)
            .request(None)
            .headers
            .contains_key("if-none-match")
    };
    assert!(!keeps("a.com resReplace://a=b"));
    assert!(keeps("a.com resHeaders://a=b"));
    assert!(keeps("a.com debug://"));
}
