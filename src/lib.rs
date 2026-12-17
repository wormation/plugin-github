use base64::Engine;
use serde_json::{Map, Value, json};
use url::Url;
use wormation_plugin_sdk::guest_v3::{self as api, *};

const REPOSITORY: &str = "github.repository";
const API: &str = "github.api";
const BASE: &str = "https://api.github.com";
const LIMIT: u32 = 10 * 1024 * 1024;
const USER_AGENT: &str = concat!("wormation-plugin-github/", env!("CARGO_PKG_VERSION"));
struct GitHub;

/// One URL path segment: fixed text, one rendered field, or a rendered
/// slash-separated path whose segments are encoded individually.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Part {
    Lit(&'static str),
    Field(&'static str),
    Path(&'static str),
}
use Part::*;

#[derive(Debug, PartialEq)]
struct Route {
    method: &'static str,
    parts: Vec<Part>,
    /// Prepend `q` from the `search` field.
    search: bool,
    /// Decode base64 file content into `text`.
    contents: bool,
}

fn descriptor(kind: &str, name: &str, description: &str, schema: &str) -> Descriptor {
    Descriptor {
        kind: kind.into(),
        display_name: name.into(),
        category: "Integrations".into(),
        description: description.into(),
        icon: "brand:github".into(),
        inputs: vec!["main".into()],
        outputs: vec!["main".into()],
        dynamic_outputs: false,
        automatic_retry: false,
        requires: vec![Capability::Batch, Capability::Http, Capability::Expressions],
        config_schema: schema.into(),
    }
}

impl api::exports::wormation::node::node::Guest for GitHub {
    fn descriptors() -> Vec<Descriptor> {
        vec![
            descriptor(
                REPOSITORY,
                "GitHub",
                "Read and change repositories, issues, pull requests, releases and Actions workflows.",
                include_str!("repository.json"),
            ),
            descriptor(
                API,
                "GitHub API",
                "Read the signed-in account and rate limit, search GitHub or call any REST endpoint.",
                include_str!("api.json"),
            ),
        ]
    }
    fn output_ports(_: String, _: String) -> Vec<String> {
        vec!["main".into()]
    }
    fn execute(kind: String, ctx: Context) -> Result<NodeResult, NodeError> {
        if !matches!(kind.as_str(), REPOSITORY | API) || ctx.resumed {
            return Err(NodeError::Config(
                "Expected a fresh GitHub invocation".into(),
            ));
        }
        let batch = ctx
            .batch
            .ok_or_else(|| NodeError::Config("Expected a batch window".into()))?;
        let config: Value = serde_json::from_str(&ctx.config)
            .map_err(|_| NodeError::Config("Invalid configuration".into()))?;
        let route = validate(&kind, &config).map_err(NodeError::Config)?;
        let mut rows = Vec::new();
        for port in ctx.inputs.iter().filter(|p| p.port == "main") {
            let items: Vec<serde::de::IgnoredAny> = serde_json::from_str(&port.items)
                .map_err(|_| NodeError::Config("Invalid input".into()))?;
            for index in 0..items.len() {
                let source = Source {
                    port: "main".into(),
                    index: batch.offset + index as u32,
                };
                let result = request(&route, &config, |field| {
                    serde_json::from_str(&host::render(field, &source)?)
                        .map_err(|_| format!("Invalid {field}"))
                })
                .and_then(|req| host::http_fetch(&req))
                .and_then(|reply| envelope(reply, route.contents));
                match result {
                    Ok(item) => rows.push(Outcome::Item(OutputItem {
                        port: "main".into(),
                        item,
                        origin: Some(source),
                    })),
                    Err(message) => {
                        rows.push(Outcome::Failure(ItemError {
                            origin: source,
                            message,
                        }));
                        if !ctx.collect_item_errors {
                            break;
                        }
                    }
                }
            }
        }
        Ok(NodeResult::Output(rows))
    }
}
api::export_v3!(GitHub with_types_in api);

fn route(kind: &str, operation: &str, config: &Value) -> Option<Route> {
    let repo = |method, rest: &[Part]| {
        let mut parts = vec![Lit("repos"), Field("owner"), Field("repository")];
        parts.extend_from_slice(rest);
        (method, parts)
    };
    let (method, parts) = match (kind, operation) {
        (REPOSITORY, "getRepository") => repo("GET", &[]),
        (REPOSITORY, "listBranches") => repo("GET", &[Lit("branches")]),
        (REPOSITORY, "getContents") => repo("GET", &[Lit("contents"), Path("path")]),
        (REPOSITORY, "listReleases") => repo("GET", &[Lit("releases")]),
        (REPOSITORY, "getLatestRelease") => repo("GET", &[Lit("releases"), Lit("latest")]),
        (REPOSITORY, "issues") => repo("GET", &[Lit("issues")]),
        (REPOSITORY, "getIssue") => repo("GET", &[Lit("issues"), Field("number")]),
        (REPOSITORY, "createIssue") => repo("POST", &[Lit("issues")]),
        (REPOSITORY, "updateIssue") => repo("PATCH", &[Lit("issues"), Field("number")]),
        (REPOSITORY, "listIssueComments") => {
            repo("GET", &[Lit("issues"), Field("number"), Lit("comments")])
        }
        (REPOSITORY, "createIssueComment") => {
            repo("POST", &[Lit("issues"), Field("number"), Lit("comments")])
        }
        (REPOSITORY, "addLabels") => repo("POST", &[Lit("issues"), Field("number"), Lit("labels")]),
        (REPOSITORY, "pullRequests") => repo("GET", &[Lit("pulls")]),
        (REPOSITORY, "getPullRequest") => repo("GET", &[Lit("pulls"), Field("number")]),
        (REPOSITORY, "createPullRequest") => repo("POST", &[Lit("pulls")]),
        (REPOSITORY, "listPullRequestFiles") => {
            repo("GET", &[Lit("pulls"), Field("number"), Lit("files")])
        }
        (REPOSITORY, "listPullRequestReviews") => {
            repo("GET", &[Lit("pulls"), Field("number"), Lit("reviews")])
        }
        (REPOSITORY, "listWorkflowRuns") => repo("GET", &[Lit("actions"), Lit("runs")]),
        (REPOSITORY, "dispatchWorkflow") => repo(
            "POST",
            &[
                Lit("actions"),
                Lit("workflows"),
                Field("workflow"),
                Lit("dispatches"),
            ],
        ),
        (API, "getAuthenticatedUser") => ("GET", vec![Lit("user")]),
        (API, "getRateLimit") => ("GET", vec![Lit("rate_limit")]),
        (API, "searchIssues") => ("GET", vec![Lit("search"), Lit("issues")]),
        (API, "searchRepositories") => ("GET", vec![Lit("search"), Lit("repositories")]),
        (API, "request") => {
            let method = match config["method"].as_str().unwrap_or("GET") {
                "GET" => "GET",
                "POST" => "POST",
                "PATCH" => "PATCH",
                "PUT" => "PUT",
                "DELETE" => "DELETE",
                _ => return None,
            };
            (method, vec![Path("path")])
        }
        _ => return None,
    };
    Some(Route {
        method,
        parts,
        search: operation.starts_with("search"),
        contents: operation == "getContents",
    })
}

fn default_operation(kind: &str) -> &'static str {
    if kind == API {
        "getAuthenticatedUser"
    } else {
        "issues"
    }
}

fn validate(kind: &str, config: &Value) -> Result<Route, String> {
    if config["baseUrl"]
        .as_str()
        .unwrap_or(BASE)
        .trim_end_matches('/')
        != BASE
    {
        return Err("Use https://api.github.com for GitHub".into());
    }
    let operation = config["operation"]
        .as_str()
        .unwrap_or(default_operation(kind));
    let route = route(kind, operation, config).ok_or("select a supported operation and method")?;
    let mut required: Vec<&str> = route
        .parts
        .iter()
        .filter_map(|part| match part {
            Field(name) => Some(*name),
            Path("path") if kind == API => Some("path"),
            _ => None,
        })
        .collect();
    if route.search {
        required.push("search");
    }
    for key in required {
        if config[key].as_str().is_none_or(|s| s.trim().is_empty()) && !config[key].is_number() {
            return Err(format!("fill in `{key}`"));
        }
    }
    Ok(route)
}

fn text(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

fn segment(value: &str) -> Result<&str, String> {
    if matches!(value, "" | "." | "..") {
        return Err("API path segments cannot be empty or dot segments".into());
    }
    if value
        .chars()
        .any(|c| c.is_control() || matches!(c, '\\' | '?' | '#'))
    {
        return Err("API path segments cannot contain `\\`, `?`, `#` or control characters".into());
    }
    Ok(value)
}

fn request(
    route: &Route,
    config: &Value,
    render: impl Fn(&str) -> Result<Value, String>,
) -> Result<host::HttpRequest, String> {
    let mut url = Url::parse(BASE).unwrap();
    {
        let mut path = url.path_segments_mut().unwrap();
        path.pop_if_empty();
        for part in &route.parts {
            match part {
                Lit(value) => {
                    path.push(value);
                }
                Field(name) => {
                    let value = text(&render(name)?);
                    let value = value.trim();
                    if *name == "number"
                        && (value.is_empty()
                            || value.len() > 20
                            || !value.bytes().all(|b| b.is_ascii_digit()))
                    {
                        return Err(
                            "`number` must be a positive issue or pull request number".into()
                        );
                    }
                    path.push(segment(value)?);
                }
                Path(name) => {
                    let value = text(&render(name)?);
                    let value = value.trim();
                    let custom = route.parts.len() == 1;
                    let relative = if custom {
                        if value.contains("://")
                            || !value.starts_with('/')
                            || value.starts_with("//")
                        {
                            return Err("Enter a path relative to https://api.github.com, such as /user/repos".into());
                        }
                        &value[1..]
                    } else {
                        value.trim_start_matches('/')
                    };
                    if relative.is_empty() {
                        if custom {
                            return Err("fill in `path`".into());
                        }
                        continue;
                    }
                    for piece in relative.split('/') {
                        path.push(segment(piece)?);
                    }
                }
            }
        }
    }
    if route.search {
        let query = text(&render("search")?);
        if query.trim().is_empty() {
            return Err("fill in `search`".into());
        }
        url.query_pairs_mut().append_pair("q", &query);
    }
    if let Some(raw) = config["query"].as_array() {
        let rendered = render("query")?;
        let pairs = rendered
            .as_array()
            .filter(|a| a.len() == raw.len())
            .ok_or("Invalid query pairs")?;
        for (original, pair) in raw.iter().zip(pairs) {
            if original["name"]
                .as_str()
                .is_some_and(|s| !s.trim().is_empty())
            {
                url.query_pairs_mut()
                    .append_pair(&text(&pair["name"]), &text(&pair["value"]));
            }
        }
    }
    let mut req = host::HttpRequest {
        url: url.into(),
        method: route.method.into(),
        headers: vec![
            ("accept".into(), "application/vnd.github+json".into()),
            ("x-github-api-version".into(), "2022-11-28".into()),
            ("user-agent".into(), USER_AGENT.into()),
        ],
        body: None,
        timeout_ms: 30000,
        max_response_bytes: LIMIT,
    };
    let body = if route.method == "GET" {
        None
    } else if config["body"].is_string() {
        let raw = text(&render("body")?);
        if raw.trim().is_empty() {
            None
        } else {
            let value: Value = serde_json::from_str(&raw).map_err(|_| "body is not valid JSON")?;
            Some(value.to_string().into_bytes())
        }
    } else if route.method == "POST" {
        Some(b"{}".to_vec())
    } else {
        None
    };
    if body.is_some() {
        req.headers
            .push(("content-type".into(), "application/json".into()));
    }
    req.body = body;
    Ok(req)
}

/// Format a Unix epoch as UTC RFC 3339 without a date library.
fn utc(epoch: i64) -> String {
    let days = epoch.div_euclid(86_400);
    let secs = epoch.rem_euclid(86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        secs / 3600,
        secs % 3600 / 60,
        secs % 60
    )
}

fn rate_limit(headers: &Map<String, Value>) -> Option<Value> {
    let mut limit = Map::new();
    for name in ["limit", "remaining", "used", "reset"] {
        if let Some(value) = headers
            .get(&format!("x-ratelimit-{name}"))
            .and_then(Value::as_str)
            .and_then(|v| v.trim().parse::<u64>().ok())
        {
            limit.insert(name.into(), value.into());
        }
    }
    if let Some(resource) = headers.get("x-ratelimit-resource").and_then(Value::as_str) {
        limit.insert("resource".into(), resource.into());
    }
    (!limit.is_empty()).then_some(Value::Object(limit))
}

fn failure(status: u16, headers: &Map<String, Value>, raw: &[u8]) -> String {
    let header = |name: &str| headers.get(name).and_then(Value::as_str).map(str::trim);
    let detail: String = serde_json::from_slice::<Value>(raw)
        .ok()
        .and_then(|v| v["message"].as_str().map(str::to_owned))
        .unwrap_or_else(|| String::from_utf8_lossy(raw).into_owned())
        .chars()
        .take(500)
        .collect();
    let secondary = detail.to_ascii_lowercase().contains("secondary rate limit");
    if matches!(status, 403 | 429) {
        if let Some(seconds) = header("retry-after").and_then(|v| v.parse::<u64>().ok()) {
            return format!(
                "GitHub secondary rate limit (status {status}); retry after {seconds} seconds: {detail}"
            );
        }
        if header("x-ratelimit-remaining") == Some("0") {
            let resource = header("x-ratelimit-resource").unwrap_or("core");
            let reset = header("x-ratelimit-reset")
                .and_then(|v| v.parse::<i64>().ok())
                .map(|epoch| format!("; resets at {}", utc(epoch)))
                .unwrap_or_default();
            return format!(
                "GitHub rate limit exhausted for `{resource}` (status {status}){reset}: {detail}"
            );
        }
        if secondary || status == 429 {
            return format!(
                "GitHub secondary rate limit (status {status}); wait at least one minute before retrying: {detail}"
            );
        }
    }
    match status {
        401 => format!(
            "GitHub rejected the credential (status 401); check or replace the access token: {detail}"
        ),
        403 => {
            let permissions = header("x-accepted-github-permissions")
                .filter(|v| !v.is_empty())
                .map(|v| format!(" Required token permissions: {v}."))
                .unwrap_or_default();
            format!("GitHub denied access (status 403).{permissions} {detail}")
        }
        404 => format!(
            "GitHub resource not found (status 404); it may not exist, or it may be private or hidden from this token: {detail}"
        ),
        _ => format!("GitHub request failed with status {status}: {detail}"),
    }
}

fn envelope(reply: host::HttpResponse, contents: bool) -> Result<String, String> {
    let mut headers = Map::new();
    for (name, value) in reply.headers {
        match headers.get_mut(&name) {
            Some(Value::String(previous)) => {
                previous.push_str(", ");
                previous.push_str(&value);
            }
            _ => {
                headers.insert(name, Value::String(value));
            }
        }
    }
    if !(200..300).contains(&reply.status) {
        return Err(failure(reply.status, &headers, &reply.body));
    }
    let body: Value = if reply.body.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&reply.body).map_err(|_| "response is not valid JSON")?
    };
    let limit = rate_limit(&headers);
    let mut item = json!({"status": reply.status, "headers": headers, "body": body});
    if let Some(limit) = limit {
        item["rateLimit"] = limit;
    }
    if contents && item["body"]["encoding"] == "base64" {
        let encoded: String = item["body"]["content"]
            .as_str()
            .unwrap_or_default()
            .chars()
            .filter(|c| !c.is_ascii_whitespace())
            .collect();
        if let Some(text) = base64::engine::general_purpose::STANDARD
            .decode(encoded)
            .ok()
            .and_then(|bytes| String::from_utf8(bytes).ok())
        {
            item["text"] = text.into();
        }
    }
    Ok(item.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build(kind: &str, config: Value) -> Result<host::HttpRequest, String> {
        request(&validate(kind, &config)?, &config, |key| {
            Ok(config[key].clone())
        })
    }

    fn reply(status: u16, headers: &[(&str, &str)], body: &str) -> host::HttpResponse {
        host::HttpResponse {
            status,
            headers: headers
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            body: body.as_bytes().to_vec(),
        }
    }

    #[test]
    fn default_issues_and_ordered_filters() {
        let req = build(
            REPOSITORY,
            json!({"owner":"a/b","repository":"My #1 %2F?",
            "query":[{"name":"labels","value":"a & b"},{"name":"labels","value":"c"}]}),
        );
        let req = req.unwrap_err();
        assert!(req.contains("`#`"), "{req}");
        let req = build(
            REPOSITORY,
            json!({"owner":"a/b","repository":"My 1 %2F",
            "query":[{"name":"labels","value":"a & b"},{"name":"labels","value":"c"}]}),
        )
        .unwrap();
        assert_eq!(
            req.url,
            "https://api.github.com/repos/a%2Fb/My%201%20%252F/issues?labels=a+%26+b&labels=c"
        );
        assert_eq!(req.method, "GET");
        assert!(req.body.is_none());
        assert!(req.headers.iter().all(|(k, _)| k != "authorization"));
        assert!(
            req.headers
                .contains(&("user-agent".into(), USER_AGENT.into()))
        );
    }

    #[test]
    fn repository_routes() {
        let base = json!({"owner":"octo","repository":"demo","number":"42","workflow":"ci.yml",
            "path":"docs/read me.md","body":"{\"title\":\"x\"}"});
        for (operation, method, path) in [
            ("getRepository", "GET", ""),
            ("listBranches", "GET", "/branches"),
            ("getContents", "GET", "/contents/docs/read%20me.md"),
            ("listReleases", "GET", "/releases"),
            ("getLatestRelease", "GET", "/releases/latest"),
            ("issues", "GET", "/issues"),
            ("getIssue", "GET", "/issues/42"),
            ("createIssue", "POST", "/issues"),
            ("updateIssue", "PATCH", "/issues/42"),
            ("listIssueComments", "GET", "/issues/42/comments"),
            ("createIssueComment", "POST", "/issues/42/comments"),
            ("addLabels", "POST", "/issues/42/labels"),
            ("pullRequests", "GET", "/pulls"),
            ("getPullRequest", "GET", "/pulls/42"),
            ("createPullRequest", "POST", "/pulls"),
            ("listPullRequestFiles", "GET", "/pulls/42/files"),
            ("listPullRequestReviews", "GET", "/pulls/42/reviews"),
            ("listWorkflowRuns", "GET", "/actions/runs"),
            (
                "dispatchWorkflow",
                "POST",
                "/actions/workflows/ci.yml/dispatches",
            ),
        ] {
            let mut config = base.clone();
            config["operation"] = json!(operation);
            let req = build(REPOSITORY, config).unwrap();
            assert_eq!(
                req.url,
                format!("https://api.github.com/repos/octo/demo{path}"),
                "{operation}"
            );
            assert_eq!(req.method, method, "{operation}");
            assert_eq!(req.body.is_some(), method != "GET", "{operation}");
        }
        let root = build(
            REPOSITORY,
            json!({"owner":"o","repository":"r","operation":"getContents","path":""}),
        );
        assert_eq!(
            root.unwrap().url,
            "https://api.github.com/repos/o/r/contents"
        );
        let number = build(
            REPOSITORY,
            json!({"owner":"o","repository":"r","operation":"getIssue","number":7}),
        );
        assert_eq!(
            number.unwrap().url,
            "https://api.github.com/repos/o/r/issues/7"
        );
        let default = build(
            REPOSITORY,
            json!({"owner":"o","repository":"r","operation":"createIssue"}),
        );
        assert_eq!(default.unwrap().body.unwrap(), b"{}");
    }

    #[test]
    fn api_routes_and_search() {
        let user = build(API, json!({})).unwrap();
        assert_eq!(user.url, "https://api.github.com/user");
        let limit = build(API, json!({"operation":"getRateLimit"})).unwrap();
        assert_eq!(limit.url, "https://api.github.com/rate_limit");
        let search = build(
            API,
            json!({"operation":"searchIssues","search":"repo:o/r is:open",
            "query":[{"name":"per_page","value":"5"}]}),
        )
        .unwrap();
        assert_eq!(
            search.url,
            "https://api.github.com/search/issues?q=repo%3Ao%2Fr+is%3Aopen&per_page=5"
        );
        assert!(build(API, json!({"operation":"searchRepositories","search":" "})).is_err());
        let custom = build(
            API,
            json!({"operation":"request","method":"PUT",
            "path":"/user/starred/octo/demo","body":""}),
        )
        .unwrap();
        assert_eq!(custom.url, "https://api.github.com/user/starred/octo/demo");
        assert_eq!(custom.method, "PUT");
        assert!(custom.body.is_none());
        let get = build(
            API,
            json!({"operation":"request","path":"/orgs/acme/repos","body":"{}"}),
        )
        .unwrap();
        assert!(get.body.is_none() && get.method == "GET");
    }

    #[test]
    fn reject_invalid_targets() {
        for id in ["", ".", ".."] {
            assert!(build(REPOSITORY, json!({"owner":"org","repository":id})).is_err());
        }
        assert!(
            build(
                REPOSITORY,
                json!({"owner":"org","repository":"demo","baseUrl":"https://other.invalid"})
            )
            .is_err()
        );
        for number in ["", "4a", "-1", "1/2"] {
            let config =
                json!({"owner":"o","repository":"r","operation":"getIssue","number":number});
            assert!(build(REPOSITORY, config).is_err(), "{number}");
        }
        for path in [
            "",
            "user",
            "//evil.example/x",
            "https://evil.example/x",
            "/repos/../user",
            "/repos//x",
            "/user?x=1",
            "/a\\b",
            "/a#b",
            "/",
        ] {
            let config = json!({"operation":"request","path":path});
            assert!(build(API, config).is_err(), "{path}");
        }
        let traversal =
            json!({"owner":"o","repository":"r","operation":"getContents","path":"a/../b"});
        assert!(build(REPOSITORY, traversal).is_err());
        assert!(
            build(
                API,
                json!({"operation":"request","method":"TRACE","path":"/user"})
            )
            .is_err()
        );
        assert!(
            build(
                REPOSITORY,
                json!({"owner":"o","repository":"r","operation":"getRateLimit"})
            )
            .is_err()
        );
        let malformed = json!({"owner":"o","repository":"r","operation":"createIssue","body":"{"});
        assert!(build(REPOSITORY, malformed).is_err());
    }

    #[test]
    fn envelope_projects_rate_limit_and_contents() {
        let item: Value = serde_json::from_str(
            &envelope(
                reply(
                    200,
                    &[
                        ("x-ratelimit-limit", "5000"),
                        ("x-ratelimit-remaining", "4999"),
                        ("x-ratelimit-used", "1"),
                        ("x-ratelimit-reset", "1767225600"),
                        ("x-ratelimit-resource", "core"),
                        ("link", "<a>; rel=\"next\""),
                        ("link", "<b>; rel=\"last\""),
                    ],
                    r#"{"encoding":"base64","content":"Q2Fm\nw6kK"}"#,
                ),
                true,
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(
            item["rateLimit"],
            json!({"limit":5000,"remaining":4999,"used":1,"reset":1767225600u64,"resource":"core"})
        );
        assert_eq!(item["text"], "Café\n");
        assert_eq!(
            item["headers"]["link"],
            "<a>; rel=\"next\", <b>; rel=\"last\""
        );
        let empty: Value =
            serde_json::from_str(&envelope(reply(204, &[], ""), false).unwrap()).unwrap();
        assert_eq!(empty, json!({"status":204,"headers":{},"body":null}));
    }

    #[test]
    fn classify_failures() {
        let message = r#"{"message":"detail"}"#;
        let exhausted = envelope(
            reply(
                403,
                &[
                    ("x-ratelimit-remaining", "0"),
                    ("x-ratelimit-reset", "1767225600"),
                ],
                message,
            ),
            false,
        )
        .unwrap_err();
        assert!(
            exhausted.contains("rate limit exhausted for `core`"),
            "{exhausted}"
        );
        assert!(exhausted.contains("2026-01-01T00:00:00Z"), "{exhausted}");
        let retry = envelope(reply(429, &[("retry-after", "30")], message), false).unwrap_err();
        assert!(retry.contains("retry after 30 seconds"), "{retry}");
        let secondary = envelope(
            reply(
                403,
                &[],
                r#"{"message":"You have exceeded a secondary rate limit"}"#,
            ),
            false,
        )
        .unwrap_err();
        assert!(secondary.contains("secondary rate limit"), "{secondary}");
        let denied = envelope(
            reply(
                403,
                &[("x-accepted-github-permissions", "issues=write")],
                message,
            ),
            false,
        )
        .unwrap_err();
        assert!(
            denied.contains("denied access") && denied.contains("issues=write"),
            "{denied}"
        );
        assert!(
            envelope(reply(401, &[], message), false)
                .unwrap_err()
                .contains("credential")
        );
        assert!(
            envelope(reply(404, &[], message), false)
                .unwrap_err()
                .contains("private")
        );
        assert!(envelope(reply(200, &[], "not-json"), false).is_err());
    }

    #[test]
    fn utc_formats_epochs() {
        assert_eq!(utc(0), "1970-01-01T00:00:00Z");
        assert_eq!(utc(951_782_400), "2000-02-29T00:00:00Z");
        assert_eq!(utc(1_767_225_599), "2025-12-31T23:59:59Z");
    }
}
