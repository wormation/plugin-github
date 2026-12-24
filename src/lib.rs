use base64::Engine;
use serde::de::{Deserializer, IgnoredAny, SeqAccess, Visitor};
use serde_json::{Map, Value, json};
use std::cell::Cell;
use url::Url;
use wormation_plugin_sdk::guest_v3::{self as api, *};

mod catalog;
mod parameters;
use catalog::{List, Operation};

const REPOSITORY: &str = "github.repository";
const API: &str = "github.api";
const BASE: &str = "https://api.github.com";
const LIMIT: u32 = 10 * 1024 * 1024;
const MAX_ITEMS: usize = 100_000;
const MAX_BYTES: usize = 16 * 1024 * 1024;
/// The host's limit for one execution.
const MAX_REQUESTS: u32 = 1024;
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

struct Route {
    base: Url,
    method: &'static str,
    parts: Vec<Part>,
    operation: &'static Operation,
    /// Combine up to this many pages. One leaves the request unchanged.
    pages: u32,
    /// Emit the entries of a wrapped list.
    split: bool,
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
        config_schema: catalog::form(kind).into(),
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
        execute_window(
            &kind,
            ctx,
            |field, source| {
                serde_json::from_str(&host::render(field, source)?)
                    .map_err(|_| format!("Invalid {field}"))
            },
            |req, _| host::http_fetch(req),
        )
    }
}
api::export_v3!(GitHub with_types_in api);

fn execute_window(
    kind: &str,
    ctx: Context,
    render: impl Fn(&str, &Source) -> Result<Value, String>,
    mut send: impl FnMut(&host::HttpRequest, &Source) -> Result<host::HttpResponse, String>,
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
    let raw = flag(&config, "useRawData").map_err(NodeError::Config)?;
    if route.pages > 1 && route.pages.saturating_mul(batch.total) > MAX_REQUESTS {
        return Err(NodeError::Config(format!(
            "{} pages for {} input items exceed {MAX_REQUESTS} requests; lower `pages` or split the input",
            route.pages, batch.total
        )));
    }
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
            let result = request(&route, &config, |field| render(field, &source))
                .map_err(ResponseError::Item)
                .and_then(|req| fetch(&route, req, raw, budget.items, |req| send(req, &source)));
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

fn flag(config: &Value, key: &str) -> Result<bool, String> {
    match config.get(key) {
        None => Ok(false),
        Some(Value::Bool(value)) => Ok(*value),
        Some(_) => Err(format!("{key} must be a boolean")),
    }
}

/// The API root of the selected credential. Only Enterprise types expose their
/// address; every other credential belongs to github.com.
fn base(credential: &Value, graphql: bool) -> Result<Url, String> {
    let kind = credential["type"].as_str().unwrap_or_default();
    if !kind.starts_with("enterprise_") {
        return Ok(Url::parse(BASE).unwrap());
    }
    let mut url = credential["origin"]
        .as_str()
        .and_then(|origin| Url::parse(origin).ok())
        .ok_or("The GitHub Enterprise credential has no valid URL")?;
    let host = url.host_str().unwrap_or_default();
    if matches!(host, "github.com" | "www.github.com" | "api.github.com") {
        return Err("Use a GitHub access token credential for github.com".into());
    }
    let cloud = host.ends_with(".ghe.com");
    match kind {
        "enterprise_cloud" if cloud && host.starts_with("api.") => {}
        "enterprise_cloud" => {
            return Err("Set the credential URL to https://api.SUBDOMAIN.ghe.com".into());
        }
        _ if cloud => {
            return Err("Use a GitHub Enterprise Cloud credential for ghe.com".into());
        }
        // GraphQL lives next to the versioned REST root.
        _ => url.set_path(if graphql { "/api" } else { "/api/v3" }),
    }
    Ok(url)
}

fn validate(kind: &str, config: &Value) -> Result<Route, String> {
    // Nodes saved before 3.1.0 may still hold the only address they accepted.
    if config["baseUrl"]
        .as_str()
        .is_some_and(|url| !matches!(url.trim_end_matches('/'), "" | BASE))
    {
        return Err("Remove `baseUrl` and select a GitHub Enterprise credential".into());
    }
    let credential = &config["credential"];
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
        if operation.deletes() && config["confirm"] != true {
            return Err(format!("enable `confirm` to run `{}`", operation.id));
        }
        operation.method
    };
    let pages = if operation.paged() && method == "GET" {
        fixed(config, "pages", "1")?
            .trim()
            .parse()
            .ok()
            .filter(|n| (1..=100).contains(n))
            .ok_or("`pages` must be a number from 1 to 100")?
    } else {
        1
    };
    let route = Route {
        base: base(credential, operation.graphql())?,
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
        operation,
        pages,
        split: operation.list == List::Wrapped && flag(config, "splitItems")?,
    };
    let mut required: Vec<&str> = operation
        .inputs()
        .filter(|name| !operation.optional(name))
        .collect();
    if operation.search() {
        required.push("search");
    }
    if operation.graphql() {
        required.push("document");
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

/// Names such as the label `C#` may contain any printable character. The URL
/// encodes them. Owners and custom paths reject text that looks like a URL.
fn segment(value: &str, name: bool) -> Result<&str, String> {
    if matches!(value, "" | "." | "..") {
        return Err("API path segments cannot be empty or dot segments".into());
    }
    if value
        .chars()
        .any(|c| c.is_control() || c == '\\' || (!name && matches!(c, '?' | '#')))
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
    let mut url = route.base.clone();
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
                    if catalog::numeric(name)
                        && (value.is_empty()
                            || value.len() > 20
                            || !value.bytes().all(|b| b.is_ascii_digit()))
                    {
                        return Err(if *name == "number" {
                            "`number` must be a positive issue or pull request number".into()
                        } else {
                            format!("`{name}` must be a positive number")
                        });
                    }
                    path.push(segment(value, !matches!(*name, "owner" | "repository"))?);
                }
                Path(name) => {
                    let value = text(&render(name)?);
                    let value = value.trim();
                    let custom = route.operation.custom();
                    let relative = if custom {
                        if value.contains("://")
                            || !value.starts_with('/')
                            || value.starts_with("//")
                        {
                            return Err(
                                "Enter a path relative to the GitHub API, such as /user/repos"
                                    .into(),
                            );
                        }
                        &value[1..]
                    } else {
                        value.trim_start_matches('/')
                    };
                    if relative.is_empty() {
                        if !route.operation.optional(name) {
                            return Err(format!("fill in `{name}`"));
                        }
                        continue;
                    }
                    for piece in relative.split('/') {
                        path.push(segment(piece, !custom)?);
                    }
                }
            }
        }
    }
    if route.operation.search() {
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
    if route.pages > 1 && !url.query_pairs().any(|(name, _)| name == "per_page") {
        url.query_pairs_mut().append_pair("per_page", "100");
    }
    let accept = if route.operation.diff() {
        "application/vnd.github.diff"
    } else {
        "application/vnd.github+json"
    };
    let mut req = host::HttpRequest {
        url: url.into(),
        method: route.method.into(),
        headers: vec![
            ("accept".into(), accept.into()),
            ("x-github-api-version".into(), "2022-11-28".into()),
            ("user-agent".into(), USER_AGENT.into()),
        ],
        body: None,
        timeout_ms: 30000,
        max_response_bytes: LIMIT,
    };
    let body = if route.operation.graphql() {
        Some(graphql(config, render)?)
    } else if route.method == "GET" || !route.operation.payload {
        None
    } else {
        let payload = if config["body"].is_string() {
            let raw = text(&render("body")?);
            if raw.trim().is_empty() {
                None
            } else {
                Some(serde_json::from_str(&raw).map_err(|_| "body is not valid JSON")?)
            }
        } else if route.method == "POST" {
            Some(json!({}))
        } else {
            None
        };
        parameters::apply(route.operation.id, config, payload, render)?
    };
    let body = body.map(|value| value.to_string().into_bytes());
    if body.is_some() {
        req.headers
            .push(("content-type".into(), "application/json".into()));
    }
    req.body = body;
    Ok(req)
}

fn graphql(
    config: &Value,
    render: impl Fn(&str) -> Result<Value, String>,
) -> Result<Value, String> {
    let document = text(&render("document")?);
    if document.trim().is_empty() {
        return Err("fill in `document`".into());
    }
    let mut payload = json!({"query": document});
    if !config["variables"].is_null() {
        let variables = match render("variables")? {
            Value::String(raw) if raw.trim().is_empty() => Value::Null,
            Value::String(raw) => {
                serde_json::from_str(&raw).map_err(|_| "`variables` is not valid JSON")?
            }
            other => other,
        };
        if !variables.is_null() && !variables.is_object() {
            return Err("`variables` must be a JSON object".into());
        }
        payload["variables"] = variables;
    }
    Ok(payload)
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

/// The fields GitHub rejected, which its message alone does not name.
fn validation(raw: &[u8]) -> String {
    let body: Value = serde_json::from_slice(raw).unwrap_or_default();
    let errors: Vec<String> = match &body["errors"] {
        Value::Array(errors) => errors
            .iter()
            .take(10)
            .map(|error| {
                let part = |key: &str| error[key].as_str().unwrap_or_default();
                let reason = match part("message") {
                    "" => part("code"),
                    message => message,
                };
                match (part("field"), reason) {
                    ("", "") => text(error),
                    ("", reason) => reason.into(),
                    (field, reason) => format!("{field}: {reason}"),
                }
            })
            .collect(),
        Value::String(error) => vec![error.clone()],
        _ => vec![],
    };
    if errors.is_empty() {
        return String::new();
    }
    format!(" ({})", errors.join("; "))
        .chars()
        .take(500)
        .collect()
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
    let detail = detail + &validation(raw);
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
        301 | 307 | 308 => format!(
            "GitHub moved this resource (status {status}); check whether the repository or owner was renamed: {detail}"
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

struct Reply {
    status: u16,
    headers: Map<String, Value>,
    body: Vec<u8>,
}

/// Join repeated headers and turn an error status into a failure.
fn accept(reply: host::HttpResponse) -> Result<Reply, ResponseError> {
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
    Ok(Reply {
        status: reply.status,
        headers,
        body: reply.body,
    })
}

/// `remaining` bounds a list whose entries become items.
fn parse(body: &[u8], remaining: Option<usize>) -> Result<Value, ResponseError> {
    let invalid = |_| ResponseError::Item("response is not valid JSON".into());
    if let Some(remaining) = remaining
        && body.trim_ascii_start().starts_with(b"[")
    {
        let mut list = BodyList {
            remaining,
            overflow: false,
        };
        let mut parser = serde_json::Deserializer::from_slice(body);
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
    if body.is_empty() {
        Ok(Value::Null)
    } else {
        serde_json::from_slice(body).map_err(invalid)
    }
}

/// The list itself, or the list inside an object. Issue searches can return
/// `lexical_fallback_reason` as a second list next to `items`.
fn entries(body: &mut Value) -> Option<&mut Vec<Value>> {
    match body {
        Value::Array(values) => Some(values),
        Value::Object(fields) => {
            let items = fields.get("items").is_some_and(Value::is_array);
            let mut lists = fields
                .iter_mut()
                .filter(|(key, value)| value.is_array() && (!items || *key == "items"));
            let list = lists.next().and_then(|(_, value)| value.as_array_mut());
            if lists.next().is_some() { None } else { list }
        }
        _ => None,
    }
}

/// The `rel="next"` query applied to the original URL. GitHub may link to
/// `/repositories/<id>`, so the reply never chooses the origin or path.
fn next_page(url: &str, headers: &Map<String, Value>) -> Result<Option<String>, String> {
    let link = headers
        .get("link")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let Some(end) = link.find(r#">; rel="next""#) else {
        return Ok(None);
    };
    let start = link[..end].rfind('<').map_or(0, |i| i + 1);
    let next = Url::parse(&link[start..end]).map_err(|_| "GitHub sent an invalid next page")?;
    let mut target = Url::parse(url).map_err(|_| "Invalid URL")?;
    if next.query().is_none() || next.query() == target.query() {
        return Err("GitHub pagination did not advance".into());
    }
    target.set_query(next.query());
    Ok(Some(target.into()))
}

fn fetch(
    route: &Route,
    mut req: host::HttpRequest,
    raw: bool,
    remaining: usize,
    mut send: impl FnMut(&host::HttpRequest) -> Result<host::HttpResponse, String>,
) -> Result<Value, ResponseError> {
    let limit = (!raw).then_some(remaining);
    let mut reply = accept(send(&req).map_err(ResponseError::Item)?)?;
    if route.operation.diff() {
        let diff = String::from_utf8_lossy(&reply.body).into_owned();
        return Ok(if raw {
            envelope(reply.status, reply.headers, diff.into())
        } else {
            json!({"diff": diff})
        });
    }
    let mut body = parse(&reply.body, limit)?;
    let mut fetched = 1;
    let mut more = false;
    if route.pages > 1
        && let Some(list) = entries(&mut body)
    {
        let mut bytes = reply.body.len();
        let mut next = next_page(&req.url, &reply.headers).map_err(ResponseError::Item)?;
        while let Some(url) = next.take_if(|_| fetched < route.pages) {
            req.url = url;
            let page = accept(send(&req).map_err(ResponseError::Item)?)?;
            bytes += page.body.len();
            if bytes > LIMIT as usize {
                return Err(ResponseError::Item(
                    "Combined GitHub pages exceed 10 MiB; lower `pages`".into(),
                ));
            }
            let mut values = parse(&page.body, limit)?;
            let values = entries(&mut values)
                .ok_or_else(|| ResponseError::Item("Expected another GitHub list page".into()))?;
            list.append(values);
            fetched += 1;
            next = next_page(&req.url, &page.headers).map_err(ResponseError::Item)?;
        }
        more = next.is_some();
        // A combined list counts towards the limit only when it becomes items.
        if limit.is_some_and(|limit| list.len() > limit) && (route.split || body.is_array()) {
            return Err(ResponseError::TooMany);
        }
    }
    reply.body.clear();
    if route.operation.graphql() {
        let errors = json!({"errors": body["errors"]}).to_string();
        let errors = validation(errors.as_bytes());
        if !errors.is_empty() {
            return Err(ResponseError::Item(format!(
                "GitHub GraphQL request failed:{errors}"
            )));
        }
    }
    let decoded = if route.operation.contents() {
        decode(&body)
    } else {
        None
    };
    if route.operation.id == "getFileText" && decoded.is_none() {
        return Err(ResponseError::Item(
            "`path` is not a UTF-8 text file of at most 1 MB".into(),
        ));
    }
    if raw {
        let mut item = envelope(reply.status, reply.headers, body);
        if route.pages > 1 {
            item["pagesFetched"] = fetched.into();
            item["hasMore"] = more.into();
        }
        if let Some(text) = decoded {
            item["text"] = text.into();
        }
        return Ok(item);
    }
    if route.operation.id == "getFileText" {
        body["text"] = decoded.into();
    }
    if route.operation.graphql() {
        return Ok(body["data"].take());
    }
    if route.split {
        return match entries(&mut body) {
            Some(list) => Ok(Value::Array(std::mem::take(list))),
            None => Err(ResponseError::Item("Expected a GitHub list".into())),
        };
    }
    Ok(body)
}

fn envelope(status: u16, headers: Map<String, Value>, body: Value) -> Value {
    let limit = rate_limit(&headers);
    let mut item = json!({"status": status});
    item["headers"] = Value::Object(headers);
    item["body"] = body;
    if let Some(limit) = limit {
        item["rateLimit"] = limit;
    }
    item
}

fn decode(body: &Value) -> Option<String> {
    if body["encoding"] != "base64" {
        return None;
    }
    let encoded: String = body["content"]
        .as_str()
        .unwrap_or_default()
        .chars()
        .filter(|c| !c.is_ascii_whitespace())
        .collect();
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .ok()?;
    String::from_utf8(bytes).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Send every request to `send`. Fields render to their saved value.
    fn run(
        kind: &str,
        ctx: Context,
        send: impl FnMut(&host::HttpRequest, &Source) -> Result<host::HttpResponse, String>,
    ) -> Result<NodeResult, NodeError> {
        let config: Value = serde_json::from_str(&ctx.config).unwrap();
        execute_window(kind, ctx, |field, _| Ok(config[field].clone()), send)
    }

    fn envelope(reply: host::HttpResponse, contents: bool) -> Result<String, String> {
        let config = if contents {
            json!({"owner":"o","repository":"r","resource":"repository","operation":"getContents"})
        } else {
            json!({"owner":"o","repository":"r"})
        };
        let route = validate(REPOSITORY, &config)?;
        let req = request(&route, &config, |key| Ok(config[key].clone()))?;
        let mut reply = Some(reply);
        match fetch(&route, req, true, MAX_ITEMS, |_| Ok(reply.take().unwrap())) {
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
                let result = run(&descriptor.kind, window(config, 0, 1, false), |_, _| {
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
                let result = run(API, window(config, 0, 1, false), |_, _| {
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
        let result = run(API, window(json!({}), 0, 1, false), |_, _| {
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
            let result = run(
                REPOSITORY,
                window(config.clone(), offset, count, false),
                |_, source| {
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
        let result = run(REPOSITORY, window(config, 0, 2, false), |_, source| {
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
                let result = run(API, window(config, 0, 5, collect), |_, source| {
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
        let first = run(API, window(json!({}), 0, 15, false), |_, source| {
            Ok(reply(
                200,
                &[],
                if source.index == 0 { &body } else { "[]" },
            ))
        })
        .unwrap();
        assert!(matches!(first, NodeResult::Output(rows) if rows.len() == MAX_ITEMS));
        let send = |_: &host::HttpRequest, _: &Source| Ok(reply(200, &[], " [1]"));
        let overflow = run(API, window(json!({}), 15, 1, true), send);
        assert!(matches!(overflow, Err(NodeError::Execution(msg)) if msg.contains("100,000")));
        assert_eq!(
            outputs(run(API, window(json!({}), 0, 1, false), send).unwrap()),
            [(0, json!({"value":1}))]
        );
    }

    #[test]
    fn serialized_bytes_include_brackets_commas_and_utf8_across_windows() {
        // Two objects and two commas leave four bytes plus the outer [].
        let object = format!(r#"{{"x":"{}"}}"#, "é".repeat((MAX_BYTES - 8 - 16) / 4));
        let first = run(API, window(json!({}), 0, 15, false), |_, source| {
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
        let overflow = run(API, window(json!({}), 15, 1, true), |_, _| {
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
            let old = old["fields"].as_array().unwrap();
            for released in old[0]["options"].as_array().unwrap() {
                assert!(options.iter().any(|o| o["value"] == released["value"]));
            }
            assert_eq!(fields[1]["default"], old[0]["default"]);
            // Released fields keep their order and settings. New operations may
            // show them too, and help text may change.
            let mut position = 1;
            for released in old[1..].iter().filter(|f| f["name"] != "baseUrl") {
                let index = fields.iter().position(|f| f["name"] == released["name"]);
                assert!(index.unwrap() > position, "{released}");
                position = index.unwrap();
                let mut released = released.clone();
                let mut field = fields[position].clone();
                for field in [&mut released, &mut field] {
                    let field = field.as_object_mut().unwrap();
                    field.remove("description");
                    field.remove("placeholder");
                    // The label of the custom path named only github.com.
                    if field["name"] == "path" {
                        field.remove("label");
                    }
                }
                let shown = |field: &mut Value| -> Vec<String> {
                    field["showIf"]["operation"]
                        .take()
                        .as_array()
                        .into_iter()
                        .flatten()
                        .map(|id| id.as_str().unwrap().into())
                        .collect()
                };
                if released.get("showIf").is_some() {
                    let now = shown(&mut field);
                    assert!(shown(&mut released).iter().all(|id| now.contains(id)));
                }
                assert_eq!(field, released);
            }
        }
    }

    #[test]
    fn shipped_forms_match_the_catalog() {
        for (kind, name) in [(REPOSITORY, "repository"), (API, "api")] {
            let form = catalog::schema(kind).unwrap().to_string();
            if std::env::var_os("UPDATE_FORMS").is_some() {
                let path = format!("{}/src/forms/{name}.json", env!("CARGO_MANIFEST_DIR"));
                std::fs::write(path, form).unwrap();
            } else {
                assert!(
                    catalog::form(kind) == form,
                    "run UPDATE_FORMS=1 cargo test --locked shipped_forms"
                );
            }
        }
    }

    #[test]
    fn catalog_and_form_agree() {
        let mut known = Vec::new();
        for kind in [REPOSITORY, API] {
            let schema = catalog::schema(kind).unwrap();
            let fields = schema["fields"].as_array().unwrap();
            let shown = |name: &str, id: &str| {
                fields.iter().any(|f| {
                    f["name"] == name
                        && f["showIf"]["operation"]
                            .as_array()
                            .is_none_or(|ids| ids.iter().any(|v| v == id))
                })
            };
            let mut ids = std::collections::HashSet::new();
            for resource in catalog::resources(kind).unwrap() {
                for o in resource.operations {
                    assert!(ids.insert(o.id), "{}", o.id);
                    known.push(o.id);
                    for input in o.inputs() {
                        assert!(shown(input, o.id), "{}: {input}", o.id);
                    }
                    assert_eq!(shown("body", o.id), o.payload, "{}", o.id);
                    assert_eq!(shown("pages", o.id), o.paged(), "{}", o.id);
                    assert_eq!(
                        shown("confirm", o.id),
                        o.deletes() || o.custom(),
                        "{}",
                        o.id
                    );
                    // Every operation builds a request below its own path.
                    let mut config = json!({"resource":resource.id,"operation":o.id,"confirm":true,
                        "owner":"octo","repository":"demo","search":"x","document":"{ viewer { id } }"});
                    for input in o.inputs().filter(|i| !matches!(*i, "owner" | "repository")) {
                        config[input] = if o.custom() { "/a" } else { "7" }.into();
                    }
                    let req = build(kind, config).unwrap();
                    let method = if o.custom() { "GET" } else { o.method };
                    assert_eq!(req.method, method, "{}", o.id);
                    assert!(req.url.starts_with(BASE), "{}", o.id);
                    if !o.payload && !o.graphql() {
                        assert!(req.body.is_none(), "{}", o.id);
                    }
                }
            }
        }
        for id in parameters::operations() {
            assert!(known.contains(&id), "{id}");
        }
    }

    #[test]
    fn form_fields_fill_the_payload() {
        let send = |settings: Value| -> Result<Value, String> {
            let mut config = json!({"owner":"o","repository":"r","number":7,"path":"a.txt"});
            config
                .as_object_mut()
                .unwrap()
                .extend(settings.as_object().unwrap().clone());
            build(REPOSITORY, config)
                .map(|req| serde_json::from_slice(&req.body.unwrap_or(b"null".into())).unwrap())
        };
        for (settings, expected) in [
            (
                json!({"operation":"createIssue","title":"New","content":"Text","labels":"bug, C#,","assignees":["a"],
                    "body":"{\"title\":\"Old\",\"milestone\":3}","state":"closed","head":"hidden"}),
                json!({"title":"New","body":"Text","labels":["bug","C#"],"assignees":["a"],"milestone":3}),
            ),
            (
                json!({"operation":"updateIssue","state":"closed","stateReason":"not_planned","title":""}),
                json!({"state":"closed","state_reason":"not_planned"}),
            ),
            (
                json!({"operation":"addLabels","body":"[\"bug\"]"}),
                json!(["bug"]),
            ),
            (
                json!({"resource":"pulls","operation":"createPullRequest","head":"f","base":"main","draft":"false"}),
                json!({"head":"f","base":"main","draft":false}),
            ),
            (
                json!({"resource":"pulls","operation":"mergePullRequest","mergeMethod":"squash"}),
                json!({"merge_method":"squash"}),
            ),
            (
                json!({"resource":"pulls","operation":"mergePullRequest"}),
                json!(null),
            ),
            (
                json!({"resource":"repository","operation":"writeFile","fileText":"Café\n","commitMessage":"Add"}),
                json!({"content":"Q2Fmw6kK","message":"Add"}),
            ),
            (
                json!({"resource":"commits","operation":"createBranch","newBranch":"fix/a","sha":"abc"}),
                json!({"ref":"refs/heads/fix/a","sha":"abc"}),
            ),
            (
                json!({"resource":"commits","operation":"createTag","newTag":"refs/tags/v1","sha":"abc"}),
                json!({"ref":"refs/tags/v1","sha":"abc"}),
            ),
            (
                json!({"resource":"actions","operation":"dispatchWorkflow","workflow":"ci.yml","targetRef":"main",
                    "workflowInputs":"{\"env\":\"test\"}","runDetails":"true"}),
                json!({"ref":"main","inputs":{"env":"test"},"return_run_details":true}),
            ),
        ] {
            assert_eq!(send(settings.clone()).unwrap(), expected, "{settings}");
        }
        for (settings, message) in [
            (json!({"operation":"updateIssue","state":"done"}), "state"),
            (
                json!({"operation":"addLabels","labels":"x","body":"[]"}),
                "JSON object",
            ),
            (
                json!({"resource":"actions","operation":"dispatchWorkflow","workflow":"1","workflowInputs":"[]"}),
                "workflowInputs",
            ),
        ] {
            let error = send(settings).unwrap_err();
            assert!(error.contains(message), "{error}");
        }
    }

    #[test]
    fn credentials_choose_the_api_address() {
        let url = |kind: &str, config: Value, credential: Value| {
            let mut config = config;
            config["credential"] = credential;
            build(kind, config).map(|req| req.url)
        };
        let server = json!({"type":"enterprise_server","origin":"https://git.example","fields":{}});
        let cloud =
            json!({"type":"enterprise_cloud","origin":"https://api.octo.ghe.com","fields":{}});
        let issues = json!({"owner":"o","repository":"r"});
        let graphql =
            json!({"resource":"graphql","operation":"graphql","document":"{ viewer { id } }"});
        for (credential, rest, query) in [
            (
                json!(null),
                "https://api.github.com",
                "https://api.github.com/graphql",
            ),
            (
                server,
                "https://git.example/api/v3",
                "https://git.example/api/graphql",
            ),
            (
                cloud,
                "https://api.octo.ghe.com",
                "https://api.octo.ghe.com/graphql",
            ),
        ] {
            assert_eq!(
                url(REPOSITORY, issues.clone(), credential.clone()).unwrap(),
                format!("{rest}/repos/o/r/issues")
            );
            assert_eq!(
                url(API, graphql.clone(), credential.clone()).unwrap(),
                query
            );
            assert_eq!(
                url(API, json!({}), credential).unwrap(),
                format!("{rest}/user")
            );
        }
        for (kind, origin, message) in [
            (
                "enterprise_server",
                "https://github.com",
                "GitHub access token",
            ),
            (
                "enterprise_server",
                "https://octo.ghe.com",
                "Enterprise Cloud",
            ),
            ("enterprise_cloud", "https://octo.ghe.com", "api.SUBDOMAIN"),
            ("enterprise_cloud", "https://git.example", "api.SUBDOMAIN"),
            ("enterprise_server", "", "valid URL"),
        ] {
            let error = url(API, json!({}), json!({"type":kind,"origin":origin})).unwrap_err();
            assert!(error.contains(message), "{error}");
        }
        // Saved nodes that kept the former default still run.
        for saved in ["", BASE, "https://api.github.com/"] {
            let config = json!({"owner":"o","repository":"r","baseUrl":saved});
            assert!(build(REPOSITORY, config).is_ok());
        }
        for kind in [REPOSITORY, API] {
            assert!(!catalog::form(kind).contains("baseUrl"));
        }
    }

    #[test]
    fn names_are_encoded_and_deletions_confirmed() {
        let mut config = json!({"owner":"o","repository":"r","number":7,"operation":"removeLabel","label":"C# / help?"});
        let req = build(REPOSITORY, config.clone()).unwrap();
        assert_eq!(
            req.url,
            "https://api.github.com/repos/o/r/issues/7/labels/C%23%20%2F%20help%3F"
        );
        assert_eq!((req.method.as_str(), req.body), ("DELETE", None));
        config = json!({"owner":"o","repository":"r","resource":"commits","operation":"deleteBranch","branch":"fix/#12"});
        let error = build(REPOSITORY, config.clone()).unwrap_err();
        assert!(error.contains("confirm"), "{error}");
        config["confirm"] = json!(true);
        assert_eq!(
            build(REPOSITORY, config.clone()).unwrap().url,
            "https://api.github.com/repos/o/r/git/refs/heads/fix/%2312"
        );
        for branch in ["", "/", "../tags/v1", "a//b"] {
            config["branch"] = json!(branch);
            assert!(build(REPOSITORY, config.clone()).is_err(), "{branch}");
        }
        for (operation, id) in [("deleteRelease", "latest"), ("deleteReleaseAsset", "")] {
            let config = json!({"owner":"o","repository":"r","resource":"releases","operation":operation,
                "releaseId":id,"assetId":id,"confirm":true});
            assert!(build(REPOSITORY, config).is_err());
        }
    }

    #[test]
    fn pages_follow_links_without_leaving_the_route() {
        let base = json!({"owner":"o","repository":"r","pages":"3"});
        let mut urls = Vec::new();
        let mut send = |req: &host::HttpRequest, _: &Source| {
            urls.push(req.url.clone());
            let page = urls.len();
            let link = format!(
                r#"<https://api.github.com/repositories/1/issues?per_page=100&after=a%2C{page}>; rel="next", <https://x>; rel="last""#
            );
            Ok(reply(
                200,
                &[("link", &link)],
                &json!([{"n": page}, {"n": page}]).to_string(),
            ))
        };
        let rows = outputs(run(REPOSITORY, window(base.clone(), 0, 1, false), &mut send).unwrap());
        assert_eq!(
            rows.iter().map(|(_, v)| v["n"].clone()).collect::<Vec<_>>(),
            [1, 1, 2, 2, 3, 3]
        );
        assert_eq!(
            urls,
            [
                "https://api.github.com/repos/o/r/issues?per_page=100",
                "https://api.github.com/repos/o/r/issues?per_page=100&after=a%2C1",
                "https://api.github.com/repos/o/r/issues?per_page=100&after=a%2C2",
            ]
        );

        // Full mode keeps one item and reports whether more pages exist.
        let mut config = base.clone();
        config["useRawData"] = json!(true);
        config["query"] = json!([{"name":"per_page","value":"2"}]);
        for (last, more) in [(2, false), (9, true)] {
            let mut calls = 0;
            let rows = outputs(
                run(REPOSITORY, window(config.clone(), 0, 1, false), |req, _| {
                    calls += 1;
                    assert!(req.url.contains("per_page=2") && !req.url.contains("100"));
                    let link = format!(
                        r#"<https://api.github.com/x?per_page=2&page={}>; rel="next""#,
                        calls + 1
                    );
                    let headers: &[_] = if calls < last {
                        &[("link", link.as_str())]
                    } else {
                        &[]
                    };
                    Ok(reply(200, headers, "[1]"))
                })
                .unwrap(),
            );
            let item = &rows[0].1;
            assert_eq!(rows.len(), 1);
            assert_eq!(item["hasMore"], more);
            assert_eq!(item["pagesFetched"], calls);
            assert_eq!(item["body"].as_array().unwrap().len(), calls);
        }

        // A later failure fails the input instead of returning part of a list.
        let mut calls = 0;
        let result = run(REPOSITORY, window(base.clone(), 0, 1, true), |_, _| {
            calls += 1;
            let link = r#"<https://api.github.com/x?page=2>; rel="next""#;
            Ok(if calls == 1 {
                reply(200, &[("link", link)], "[1]")
            } else {
                reply(500, &[], "{}")
            })
        })
        .unwrap();
        let NodeResult::Output(rows) = result else {
            panic!()
        };
        assert!(matches!(rows.as_slice(), [Outcome::Failure(_)]));

        for pages in [json!("0"), json!("101"), json!("x"), json!(3)] {
            let mut config = base.clone();
            config["pages"] = pages;
            assert!(build(REPOSITORY, config).is_err());
        }
        let mut config = base;
        config["pages"] = json!("100");
        let result = run(REPOSITORY, window(config, 0, 1, false), |_, _| panic!());
        assert!(matches!(result, Err(NodeError::Config(msg)) if msg.contains("1024")));
    }

    #[test]
    fn wrapped_lists_combine_and_split() {
        let mut config =
            json!({"resource":"search","operation":"searchIssues","search":"is:open","pages":"5"});
        let send = |req: &host::HttpRequest, _: &Source| {
            let first = !req.url.contains("page=2");
            let link = r#"<https://api.github.com/search/issues?q=is%3Aopen&page=2>; rel="next""#;
            let headers: &[_] = if first { &[("link", link)] } else { &[] };
            let body = json!({"total_count":2,"lexical_fallback_reason":[],"items":[{"id":if first {1} else {2}}]});
            Ok(reply(200, headers, &body.to_string()))
        };
        let rows = outputs(run(API, window(config.clone(), 0, 1, false), send).unwrap());
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].1["items"], json!([{"id":1},{"id":2}]));
        assert_eq!(rows[0].1["total_count"], 2);
        config["splitItems"] = json!(true);
        let rows = outputs(run(API, window(config.clone(), 0, 1, false), send).unwrap());
        assert_eq!(rows, [(0, json!({"id":1})), (0, json!({"id":2}))]);
        config["splitItems"] = json!("true");
        assert!(run(API, window(config, 0, 1, false), send).is_err());
    }

    #[test]
    fn text_results() {
        let run_one = |resource: &str, operation: &str, raw: bool, body: &str| {
            let config = json!({"owner":"o","repository":"r","number":1,"path":"a","ref":"main",
                "resource":resource,"operation":operation,"useRawData":raw});
            let mut accept = String::new();
            let result = run(REPOSITORY, window(config, 0, 1, false), |req, _| {
                accept = req.headers[0].1.clone();
                Ok(reply(200, &[], body))
            });
            let NodeResult::Output(mut rows) = result.unwrap() else {
                panic!()
            };
            let row = match rows.remove(0) {
                Outcome::Item(item) => Ok(serde_json::from_str::<Value>(&item.item).unwrap()),
                Outcome::Failure(error) => Err(error.message),
            };
            (row, accept)
        };
        let (item, accept) = run_one("pulls", "getPullRequestDiff", false, "diff --git");
        assert_eq!(item.unwrap(), json!({"diff":"diff --git"}));
        assert_eq!(accept, "application/vnd.github.diff");
        let (item, _) = run_one("commits", "getCommitDiff", true, "diff --git");
        assert_eq!(item.unwrap()["body"], "diff --git");
        let file = r#"{"path":"a","encoding":"base64","content":"Q2Fm\nw6kK"}"#;
        let (item, _) = run_one("repository", "getFileText", false, file);
        assert_eq!(item.unwrap()["text"], "Café\n");
        for body in ["[]", r#"{"encoding":"none","content":""}"#] {
            let (item, _) = run_one("repository", "getFileText", false, body);
            assert!(item.unwrap_err().contains("text file"));
        }
    }

    #[test]
    fn graphql_requests_and_errors() {
        let mut config = json!({"resource":"graphql","operation":"graphql","document":"query { viewer { login } }",
            "variables":"{\"n\":1}","body":"{\"ignored\":true}"});
        let req = build(API, config.clone()).unwrap();
        assert_eq!(
            (req.method.as_str(), req.url.as_str()),
            ("POST", "https://api.github.com/graphql")
        );
        assert_eq!(
            serde_json::from_slice::<Value>(&req.body.unwrap()).unwrap(),
            json!({"query":"query { viewer { login } }","variables":{"n":1}})
        );
        let result = run(API, window(config.clone(), 0, 1, false), |_, _| {
            Ok(reply(200, &[], r#"{"data":{"viewer":{"login":"o"}}}"#))
        });
        assert_eq!(
            outputs(result.unwrap()),
            [(0, json!({"viewer":{"login":"o"}}))]
        );
        let result = run(API, window(config.clone(), 0, 1, false), |_, _| {
            Ok(reply(
                200,
                &[],
                r#"{"data":null,"errors":[{"message":"No such field"}]}"#,
            ))
        });
        let NodeResult::Output(rows) = result.unwrap() else {
            panic!()
        };
        assert!(
            matches!(&rows[0], Outcome::Failure(error) if error.message.contains("No such field"))
        );
        config["variables"] = json!("[]");
        assert!(build(API, config).is_err());
    }

    #[test]
    fn failures_name_rejected_fields_and_moves() {
        let body = r#"{"message":"Validation Failed","errors":[{"resource":"Issue","field":"title","code":"missing_field"},{"code":"custom","message":"No commits between main and main"},"plain"]}"#;
        let error = envelope(reply(422, &[], body), false).unwrap_err();
        assert!(
            error.ends_with(
                "Validation Failed (title: missing_field; No commits between main and main; plain)"
            ),
            "{error}"
        );
        let moved =
            envelope(reply(301, &[], r#"{"message":"Moved Permanently"}"#), false).unwrap_err();
        assert!(moved.contains("renamed"), "{moved}");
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
            let result = run(kind, window(config, 0, 1, false), |_, _| {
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
        run(API, window(confirmed, 0, 3, false), |_, _| {
            calls += 1;
            Ok(reply(204, &[], ""))
        })
        .unwrap();
        assert_eq!(calls, 3);
    }
}
