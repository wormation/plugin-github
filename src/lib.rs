use base64::Engine;
use serde::de::{Deserializer, IgnoredAny, SeqAccess, Visitor};
use serde_json::{Map, Value, json};
use std::cell::Cell;
use url::Url;
use wormation_plugin_sdk::guest_v3::{self as api, *};

mod catalog;

const REPOSITORY: &str = "github.repository";
const API: &str = "github.api";
const BASE: &str = "https://api.github.com";
const LIMIT: u32 = 10 * 1024 * 1024;
const MAX_ITEMS: usize = 100_000;
const MAX_BYTES: usize = 16 * 1024 * 1024;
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

fn descriptor(kind: &str, name: &str, description: &str) -> Descriptor {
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
        config_schema: catalog::schema(kind)
            .expect("valid operation catalog")
            .to_string(),
    }
}

impl api::exports::wormation::node::node::Guest for GitHub {
    fn descriptors() -> Vec<Descriptor> {
        vec![
            descriptor(
                REPOSITORY,
                "GitHub",
                "Read and change repositories, issues, pull requests, releases and Actions workflows.",
            ),
            descriptor(
                API,
                "GitHub API",
                "Read the signed-in account and rate limit, search GitHub or call any REST endpoint.",
            ),
        ]
    }
    fn output_ports(_: String, _: String) -> Vec<String> {
        vec!["main".into()]
    }
    fn execute(kind: String, ctx: Context) -> Result<NodeResult, NodeError> {
        execute_window(&kind, ctx, |route, config, source| {
            let req = request(route, config, |field| {
                serde_json::from_str(&host::render(field, source)?)
                    .map_err(|_| format!("Invalid {field}"))
            })?;
            host::http_fetch(&req)
        })
    }
}
api::export_v3!(GitHub with_types_in api);

fn execute_window(
    kind: &str,
    ctx: Context,
    mut send: impl FnMut(&Route, &Value, &Source) -> Result<host::HttpResponse, String>,
) -> Result<NodeResult, NodeError> {
    if !matches!(kind, REPOSITORY | API) || ctx.resumed {
        return Err(NodeError::Config(
            "Expected a fresh GitHub invocation".into(),
        ));
    }
    let batch = ctx
        .batch
        .ok_or_else(|| NodeError::Config("Expected a batch window".into()))?;
    let config: Value = serde_json::from_str(&ctx.config)
        .map_err(|_| NodeError::Config("Invalid configuration".into()))?;
    let route = validate(kind, &config).map_err(NodeError::Config)?;
    let raw = match config.get("useRawData") {
        None => false,
        Some(Value::Bool(raw)) => *raw,
        Some(_) => return Err(NodeError::Config("useRawData must be a boolean".into())),
    };
    // The v3 host runs all windows of one execution on the same WASM instance.
    // Carry only counters between calls, never responses or credentials.
    thread_local! {
        static BUDGET: Cell<OutputBudget> = const { Cell::new(OutputBudget::NEW) };
    }
    let mut budget = if batch.offset == 0 {
        OutputBudget::NEW
    } else {
        BUDGET.get()
    };
    let mut rows = Vec::new();
    for port in ctx.inputs.iter().filter(|p| p.port == "main") {
        let items: Vec<IgnoredAny> = serde_json::from_str(&port.items)
            .map_err(|_| NodeError::Config("Invalid input".into()))?;
        for index in 0..items.len() {
            let source = Source {
                port: port.port.clone(),
                index: batch.offset + index as u32,
            };
            let result = send(&route, &config, &source)
                .map_err(ResponseError::Item)
                .and_then(|reply| response(reply, route.contents, raw, budget.items));
            match result {
                Ok(value) => budget.emit(value, source, &mut rows)?,
                Err(ResponseError::TooMany) => return Err(item_limit()),
                Err(ResponseError::Item(message)) => {
                    rows.push(Outcome::Failure(ItemError {
                        origin: source,
                        message,
                    }));
                    if !ctx.collect_item_errors {
                        return Ok(NodeResult::Output(rows));
                    }
                }
            }
        }
    }
    BUDGET.set(budget);
    Ok(NodeResult::Output(rows))
}

/// Read a literal selector. Only an absent key uses the default.
fn fixed<'a>(config: &'a Value, key: &str, default: &'a str) -> Result<&'a str, String> {
    match config.get(key) {
        None => Ok(default),
        Some(Value::String(value)) => Ok(value),
        Some(_) => Err(format!("select a fixed `{key}`")),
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
    let resources = catalog::resources(kind).ok_or("unknown GitHub node")?;
    let id = fixed(config, "resource", resources[0].id)?;
    let resource = resources
        .iter()
        .find(|r| r.id == id)
        .ok_or("select a supported GitHub `resource`")?;
    // Never fall back to another resource's first operation.
    let id = fixed(config, "operation", resources[0].operations[0].id)?;
    let operation = resource
        .operations
        .iter()
        .find(|o| o.id == id)
        .ok_or_else(|| {
            format!(
                "select an `operation` that belongs to resource `{}`",
                resource.id
            )
        })?;
    let method = if operation.method == "CUSTOM" {
        let method = fixed(config, "method", "GET")?;
        let method = catalog::METHODS
            .into_iter()
            .find(|m| *m == method)
            .ok_or("select a supported `method`")?;
        if method == "DELETE" && config["confirm"] != true {
            return Err("enable `confirm` to send a DELETE request".into());
        }
        method
    } else {
        operation.method
    };
    let route = Route {
        method,
        parts: operation
            .path
            .split('/')
            .map(|part| match part.split_at(1) {
                (":", name) => Field(name),
                ("*", name) => Path(name),
                _ => Lit(part),
            })
            .collect(),
        search: operation.search(),
        contents: operation.id == "getContents",
    };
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

#[derive(Clone, Copy)]
struct OutputBudget {
    items: usize,
    bytes: usize,
}

fn item_limit() -> NodeError {
    NodeError::Execution("GitHub output exceeds 100,000 items".into())
}

impl OutputBudget {
    const NEW: Self = Self {
        items: MAX_ITEMS,
        bytes: MAX_BYTES - 2, // enclosing []
    };

    fn emit(
        &mut self,
        value: Value,
        source: Source,
        rows: &mut Vec<Outcome>,
    ) -> Result<(), NodeError> {
        let values = match value {
            Value::Array(values) => values,
            Value::Null => vec![json!({})],
            other => vec![other],
        };
        if values.len() > self.items {
            return Err(item_limit());
        }
        for value in values {
            let item = if value.is_object() {
                value.to_string()
            } else {
                format!(r#"{{"value":{value}}}"#)
            };
            let comma = usize::from(self.items != MAX_ITEMS);
            self.bytes = self
                .bytes
                .checked_sub(item.len() + comma)
                .ok_or_else(|| NodeError::Execution("GitHub output exceeds 16 MiB".into()))?;
            self.items -= 1;
            rows.push(Outcome::Item(OutputItem {
                port: "main".into(),
                item,
                origin: Some(source.clone()),
            }));
        }
        Ok(())
    }
}

#[derive(Debug)]
enum ResponseError {
    Item(String),
    TooMany,
}

// Even a 10 MiB response can contain millions of primitives. Stop parsing a
// direct list at the remaining item limit before allocating any output rows.
struct BodyList {
    remaining: usize,
    overflow: bool,
}

impl<'de> Visitor<'de> for &mut BodyList {
    type Value = Value;
    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("a JSON array")
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Value, A::Error> {
        let mut values = Vec::new();
        while let Some(value) = seq.next_element()? {
            if values.len() == self.remaining {
                self.overflow = true;
                return Err(serde::de::Error::custom("too many items"));
            }
            values.push(value);
        }
        Ok(Value::Array(values))
    }
}

fn response(
    reply: host::HttpResponse,
    contents: bool,
    raw: bool,
    remaining: usize,
) -> Result<Value, ResponseError> {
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
        return Err(ResponseError::Item(failure(
            reply.status,
            &headers,
            &reply.body,
        )));
    }
    let invalid = |_| ResponseError::Item("response is not valid JSON".into());
    if !raw && reply.body.trim_ascii_start().starts_with(b"[") {
        let mut list = BodyList {
            remaining,
            overflow: false,
        };
        let mut parser = serde_json::Deserializer::from_slice(&reply.body);
        let values = parser.deserialize_seq(&mut list).map_err(|err| {
            if list.overflow {
                ResponseError::TooMany
            } else {
                invalid(err)
            }
        })?;
        parser.end().map_err(invalid)?;
        return Ok(values);
    }
    let body: Value = if reply.body.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&reply.body).map_err(invalid)?
    };
    if !raw {
        return Ok(body);
    }
    let limit = rate_limit(&headers);
    let mut item = json!({"status": reply.status});
    item["headers"] = Value::Object(headers);
    item["body"] = body;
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
    Ok(item)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn envelope(reply: host::HttpResponse, contents: bool) -> Result<String, String> {
        match response(reply, contents, true, MAX_ITEMS) {
            Ok(value) => Ok(value.to_string()),
            Err(ResponseError::Item(message)) => Err(message),
            Err(ResponseError::TooMany) => unreachable!(),
        }
    }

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

    fn window(config: Value, offset: u32, count: u32, collect: bool) -> Context {
        Context {
            run_id: "run".into(),
            node_id: "github".into(),
            config: config.to_string(),
            inputs: vec![PortItems {
                port: "main".into(),
                items: json!(vec![json!({}); count as usize]).to_string(),
            }],
            batch: Some(BatchWindow { offset, total: 16 }),
            resumed: false,
            collect_item_errors: collect,
        }
    }

    fn outputs(result: NodeResult) -> Vec<(u32, Value)> {
        let NodeResult::Output(rows) = result else {
            panic!("unexpected suspension")
        };
        rows.into_iter()
            .map(|row| {
                let Outcome::Item(item) = row else {
                    panic!("unexpected failure: {row:?}")
                };
                let source = item.origin.unwrap();
                assert_eq!(source.port, "main");
                assert_eq!(item.port, "main");
                (source.index, serde_json::from_str(&item.item).unwrap())
            })
            .collect()
    }

    #[test]
    fn static_output_setting_on_both_kinds() {
        use api::exports::wormation::node::node::Guest;
        for descriptor in GitHub::descriptors() {
            assert!(!descriptor.automatic_retry);
            let schema: Value = serde_json::from_str(&descriptor.config_schema).unwrap();
            let field = schema["fields"].as_array().unwrap().last().unwrap();
            assert_eq!(field["name"], "useRawData");
            assert_eq!(field["label"], "Raw data (full response)");
            assert_eq!(field["type"], "boolean");
            assert_eq!(field["widget"], "checkbox");
            assert_eq!(field["default"], false);
            assert_eq!(field["runtimeExpression"], false);
            for flag in [json!(null), json!("false"), json!(1), json!([]), json!({})] {
                let config = json!({"owner":"o","repository":"r","useRawData":flag});
                let result =
                    execute_window(&descriptor.kind, window(config, 0, 1, false), |_, _, _| {
                        panic!("sent request before validation")
                    });
                assert!(
                    matches!(result, Err(NodeError::Config(msg)) if msg.contains("useRawData"))
                );
            }
        }
    }

    #[test]
    fn direct_and_full_response_contract() {
        for (body, expected) in [
            (
                json!({"id":7,"body":"note","headers":[],"status":"open"}),
                json!([{"id":7,"body":"note","headers":[],"status":"open"}]),
            ),
            (
                json!({"items":[1,2],"next":"p"}),
                json!([{"items":[1,2],"next":"p"}]),
            ),
            (
                json!({"items":[{"number":42}],"total_count":1}),
                json!([{"items":[{"number":42}],"total_count":1}]),
            ),
            (
                json!([{"id":1},2,null,[3],2]),
                json!([{"id":1},{"value":2},{"value":null},{"value":[3]},{"value":2}]),
            ),
            (json!([]), json!([])),
            (json!(null), json!([{}])),
            (json!(false), json!([{"value":false}])),
            (json!("ok"), json!([{"value":"ok"}])),
            (json!(""), json!([{"value":""}])),
        ] {
            for raw in [None, Some(false), Some(true)] {
                let mut config =
                    json!({"resource":"custom","operation":"request","path":"/example"});
                if let Some(flag) = raw {
                    config["useRawData"] = flag.into();
                }
                let mut calls = 0;
                let result = execute_window(API, window(config, 0, 1, false), |_, _, _| {
                    calls += 1;
                    Ok(reply(200, &[], &body.to_string()))
                })
                .unwrap();
                assert_eq!(calls, 1);
                let rows = outputs(result);
                assert!(rows.iter().all(|(i, _)| *i == 0));
                let actual = Value::Array(rows.into_iter().map(|(_, item)| item).collect());
                if raw == Some(true) {
                    assert_eq!(actual, json!([{"status":200,"headers":{},"body":body}]));
                } else {
                    assert_eq!(actual, expected);
                }
            }
        }
        let result = execute_window(API, window(json!({}), 0, 1, false), |_, _, _| {
            Ok(reply(204, &[], ""))
        })
        .unwrap();
        assert_eq!(outputs(result), [(0, json!({}))]);
    }

    #[test]
    fn issue_order_and_origins_across_windows() {
        let config = json!({"owner":"octo","repository":"demo"});
        let issues = json!([{"number":42,"body":"note","state":"open"},{"number":43,"body":null,"state":"closed"}]);
        let mut calls = Vec::new();
        let mut rows = Vec::new();
        for (offset, count) in [(0, 15), (15, 1)] {
            let result = execute_window(
                REPOSITORY,
                window(config.clone(), offset, count, false),
                |_, _, source| {
                    calls.push(source.index);
                    let body = match source.index {
                        1 | 15 => issues.to_string(),
                        2 => r#"[{"number":44}]"#.into(),
                        _ => "[]".into(),
                    };
                    Ok(reply(200, &[("link", "next")], &body))
                },
            )
            .unwrap();
            rows.extend(outputs(result));
        }
        assert_eq!(calls, (0..16).collect::<Vec<_>>());
        assert_eq!(
            rows,
            [
                (1, issues[0].clone()),
                (1, issues[1].clone()),
                (2, json!({"number":44})),
                (15, issues[0].clone()),
                (15, issues[1].clone())
            ]
        );
    }

    #[test]
    fn contents_only_adds_decoded_text_in_full_mode() {
        let file = json!({"encoding":"base64","content":"Q2Fm\nw6kK"});
        let directory = json!([{"type":"file"},{"type":"dir"}]);
        let config =
            json!({"owner":"o","repository":"r","resource":"repository","operation":"getContents"});
        let result = execute_window(REPOSITORY, window(config, 0, 2, false), |_, _, source| {
            let body = if source.index == 0 { &file } else { &directory };
            Ok(reply(200, &[], &body.to_string()))
        })
        .unwrap();
        assert_eq!(
            outputs(result),
            [
                (0, file),
                (1, directory[0].clone()),
                (1, directory[1].clone())
            ]
        );
    }

    #[test]
    fn failures_keep_sources_and_stop_unless_collecting() {
        for raw in [true, false] {
            for collect in [true, false] {
                let config = json!({"resource":"custom","operation":"request","path":"/example","method":"POST","useRawData":raw});
                let mut calls = 0;
                let result = execute_window(API, window(config, 0, 5, collect), |_, _, source| {
                    calls += 1;
                    match source.index {
                        0 => Ok(reply(403, &[("x-ratelimit-remaining", "0")], "{}")),
                        1 => Ok(reply(200, &[], "[{}] garbage")),
                        2 => Err("lost reply".into()),
                        3 => Ok(reply(200, &[], "[{},]")),
                        _ => Ok(reply(201, &[], "{}")),
                    }
                })
                .unwrap();
                let NodeResult::Output(rows) = result else {
                    panic!()
                };
                assert_eq!(calls, if collect { 5 } else { 1 });
                assert_eq!(rows.len(), calls);
                for (i, msg) in [
                    "rate limit exhausted",
                    "valid JSON",
                    "lost reply",
                    "valid JSON",
                ]
                .iter()
                .enumerate()
                .take(calls)
                {
                    let Outcome::Failure(error) = &rows[i] else {
                        panic!()
                    };
                    assert_eq!(error.origin.port, "main");
                    assert_eq!(error.origin.index, i as u32);
                    assert!(error.message.contains(msg));
                }
                if collect {
                    assert!(
                        matches!(&rows[4], Outcome::Item(item) if item.origin.as_ref().unwrap().index == 4)
                    );
                }
            }
        }
    }

    #[test]
    fn item_limit_spans_windows_and_resets_on_new_execution() {
        let body = format!("[{}]", vec!["0"; MAX_ITEMS].join(","));
        let first = execute_window(API, window(json!({}), 0, 15, false), |_, _, source| {
            Ok(reply(
                200,
                &[],
                if source.index == 0 { &body } else { "[]" },
            ))
        })
        .unwrap();
        assert!(matches!(first, NodeResult::Output(rows) if rows.len() == MAX_ITEMS));
        let send = |_: &Route, _: &Value, _: &Source| Ok(reply(200, &[], " [1]"));
        let overflow = execute_window(API, window(json!({}), 15, 1, true), send);
        assert!(matches!(overflow, Err(NodeError::Execution(msg)) if msg.contains("100,000")));
        assert_eq!(
            outputs(execute_window(API, window(json!({}), 0, 1, false), send).unwrap()),
            [(0, json!({"value":1}))]
        );
    }

    #[test]
    fn serialized_bytes_include_brackets_commas_and_utf8_across_windows() {
        // Two objects and two commas leave four bytes plus the outer [].
        let object = format!(r#"{{"x":"{}"}}"#, "é".repeat((MAX_BYTES - 8 - 16) / 4));
        let first = execute_window(API, window(json!({}), 0, 15, false), |_, _, source| {
            Ok(reply(
                200,
                &[],
                match source.index {
                    0 | 1 => &object,
                    2 => "{}",
                    _ => "[]",
                },
            ))
        })
        .unwrap();
        assert_eq!(2 * object.len() + 6, MAX_BYTES - 2);
        drop(first);
        let overflow = execute_window(API, window(json!({}), 15, 1, true), |_, _, _| {
            Ok(reply(200, &[], "{}"))
        });
        assert!(matches!(overflow, Err(NodeError::Execution(msg)) if msg.contains("16 MiB")));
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
        for (resource, operation, method, path) in [
            ("repository", "getRepository", "GET", ""),
            ("repository", "listBranches", "GET", "/branches"),
            (
                "repository",
                "getContents",
                "GET",
                "/contents/docs/read%20me.md",
            ),
            ("releases", "listReleases", "GET", "/releases"),
            ("releases", "getLatestRelease", "GET", "/releases/latest"),
            ("issues", "issues", "GET", "/issues"),
            ("issues", "getIssue", "GET", "/issues/42"),
            ("issues", "createIssue", "POST", "/issues"),
            ("issues", "updateIssue", "PATCH", "/issues/42"),
            ("issues", "listIssueComments", "GET", "/issues/42/comments"),
            (
                "issues",
                "createIssueComment",
                "POST",
                "/issues/42/comments",
            ),
            ("issues", "addLabels", "POST", "/issues/42/labels"),
            ("pulls", "pullRequests", "GET", "/pulls"),
            ("pulls", "getPullRequest", "GET", "/pulls/42"),
            ("pulls", "createPullRequest", "POST", "/pulls"),
            ("pulls", "listPullRequestFiles", "GET", "/pulls/42/files"),
            (
                "pulls",
                "listPullRequestReviews",
                "GET",
                "/pulls/42/reviews",
            ),
            ("actions", "listWorkflowRuns", "GET", "/actions/runs"),
            (
                "actions",
                "dispatchWorkflow",
                "POST",
                "/actions/workflows/ci.yml/dispatches",
            ),
        ] {
            let mut config = base.clone();
            config["resource"] = json!(resource);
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
            json!({"owner":"o","repository":"r","resource":"repository","operation":"getContents","path":""}),
        );
        assert_eq!(
            root.unwrap().url,
            "https://api.github.com/repos/o/r/contents"
        );
        let number = build(
            REPOSITORY,
            json!({"owner":"o","repository":"r","resource":"issues","operation":"getIssue","number":7}),
        );
        assert_eq!(
            number.unwrap().url,
            "https://api.github.com/repos/o/r/issues/7"
        );
        let default = build(
            REPOSITORY,
            json!({"owner":"o","repository":"r","resource":"issues","operation":"createIssue"}),
        );
        assert_eq!(default.unwrap().body.unwrap(), b"{}");
    }

    #[test]
    fn api_routes_and_search() {
        let user = build(API, json!({})).unwrap();
        assert_eq!(user.url, "https://api.github.com/user");
        let limit = build(
            API,
            json!({"resource":"account","operation":"getRateLimit"}),
        )
        .unwrap();
        assert_eq!(limit.url, "https://api.github.com/rate_limit");
        let search = build(
            API,
            json!({"resource":"search","operation":"searchIssues","search":"repo:o/r is:open",
            "query":[{"name":"per_page","value":"5"}]}),
        )
        .unwrap();
        assert_eq!(
            search.url,
            "https://api.github.com/search/issues?q=repo%3Ao%2Fr+is%3Aopen&per_page=5"
        );
        assert!(
            build(
                API,
                json!({"resource":"search","operation":"searchRepositories","search":" "})
            )
            .is_err()
        );
        let custom = build(
            API,
            json!({"resource":"custom","operation":"request","method":"PUT",
            "path":"/user/starred/octo/demo","body":""}),
        )
        .unwrap();
        assert_eq!(custom.url, "https://api.github.com/user/starred/octo/demo");
        assert_eq!(custom.method, "PUT");
        assert!(custom.body.is_none());
        let get = build(
            API,
            json!({"resource":"custom","operation":"request","path":"/orgs/acme/repos","body":"{}"}),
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
            let config = json!({"owner":"o","repository":"r","resource":"issues","operation":"getIssue","number":number});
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
            let config = json!({"resource":"custom","operation":"request","path":path});
            assert!(build(API, config).is_err(), "{path}");
        }
        let traversal = json!({"owner":"o","repository":"r","resource":"repository","operation":"getContents","path":"a/../b"});
        assert!(build(REPOSITORY, traversal).is_err());
        assert!(
            build(
                API,
                json!({"resource":"custom","operation":"request","method":"TRACE","path":"/user"})
            )
            .is_err()
        );
        assert!(
            build(
                REPOSITORY,
                json!({"owner":"o","repository":"r","resource":"account","operation":"getRateLimit"})
            )
            .is_err()
        );
        let malformed = json!({"owner":"o","repository":"r","resource":"issues","operation":"createIssue","body":"{"});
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

    #[test]
    fn forms_keep_the_released_operations_and_fields() {
        for (kind, released) in [
            (
                REPOSITORY,
                include_str!("../tests/forms-2.0.0/repository.json"),
            ),
            (API, include_str!("../tests/forms-2.0.0/api.json")),
        ] {
            let old: Value = serde_json::from_str(released).unwrap();
            let new = catalog::schema(kind).unwrap();
            assert_eq!(new["httpBodyMiB"], old["httpBodyMiB"]);
            let fields = new["fields"].as_array().unwrap();
            assert_eq!(fields[0]["name"], "resource");
            assert_eq!(fields[1]["name"], "operation");
            assert_eq!(fields[1]["dependsOn"], "resource");
            for field in &fields[..2] {
                assert_eq!(field["searchable"], true);
                assert_eq!(field["required"], true);
                assert_eq!(field["runtimeExpression"], false);
            }
            let options = fields[1]["options"].as_array().unwrap();
            assert!(
                options
                    .iter()
                    .all(|o| o["parents"].as_array().unwrap().len() == 1)
            );
            let ids = |options: &Value| {
                let mut ids: Vec<String> = options
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|o| o["value"].as_str().unwrap().into())
                    .collect();
                ids.sort();
                ids
            };
            let old = old["fields"].as_array().unwrap();
            assert_eq!(ids(&fields[1]["options"]), ids(&old[0]["options"]));
            assert_eq!(fields[1]["default"], old[0]["default"]);
            // Only help text and the DELETE confirmation may differ.
            let settings = |fields: &[Value]| -> Vec<Value> {
                fields
                    .iter()
                    .filter(|f| f["name"] != "confirm")
                    .cloned()
                    .map(|mut f| {
                        let field = f.as_object_mut().unwrap();
                        field.remove("description");
                        field.remove("placeholder");
                        f
                    })
                    .collect()
            };
            assert_eq!(settings(&fields[2..]), settings(&old[1..]));
        }
    }

    #[test]
    fn selectors_fail_before_any_request() {
        let target = json!({"owner":"o","repository":"r","number":"1","path":"/user"});
        for (kind, settings, message) in [
            (REPOSITORY, json!({"resource":"gists"}), "resource"),
            (REPOSITORY, json!({"resource":null}), "resource"),
            (REPOSITORY, json!({"resource":["issues"]}), "resource"),
            (REPOSITORY, json!({"operation":null}), "operation"),
            (
                REPOSITORY,
                json!({"operation":"getPullRequest"}),
                "operation",
            ),
            (REPOSITORY, json!({"resource":"pulls"}), "operation"),
            (
                REPOSITORY,
                json!({"resource":"pulls","operation":"createIssue"}),
                "operation",
            ),
            (API, json!({"resource":"issues"}), "resource"),
            (API, json!({"operation":"request"}), "operation"),
            (
                API,
                json!({"resource":"custom","operation":"request","method":null}),
                "method",
            ),
            (
                API,
                json!({"resource":"custom","operation":"request","method":"DELETE"}),
                "confirm",
            ),
            (
                API,
                json!({"resource":"custom","operation":"request","method":"DELETE","confirm":"true"}),
                "confirm",
            ),
        ] {
            let mut config = target.clone();
            config
                .as_object_mut()
                .unwrap()
                .extend(settings.as_object().unwrap().clone());
            let result = execute_window(kind, window(config, 0, 1, false), |_, _, _| {
                panic!("sent request before validation")
            });
            assert!(
                matches!(&result, Err(NodeError::Config(msg)) if msg.contains(message)),
                "{settings}: {result:?}"
            );
        }
        // Settings left over from a custom DELETE do not affect other operations.
        let hidden = build(API, json!({"method":"DELETE","confirm":false})).unwrap();
        assert_eq!(hidden.method, "GET");
        let confirmed = json!({"resource":"custom","operation":"request","method":"DELETE",
            "confirm":true,"path":"/user/starred/octo/demo"});
        assert_eq!(build(API, confirmed.clone()).unwrap().method, "DELETE");
        let mut calls = 0;
        execute_window(API, window(confirmed, 0, 3, false), |_, _, _| {
            calls += 1;
            Ok(reply(204, &[], ""))
        })
        .unwrap();
        assert_eq!(calls, 3);
    }
}
