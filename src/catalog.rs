//! One table per node drives the operation choices, field visibility and routes.
use crate::{API, BASE, REPOSITORY, Value, json};
use wormation_plugin_sdk::forms::{self, Field, dependent_option, option};

pub struct Resource {
    pub id: &'static str,
    label: &'static str,
    aliases: &'static [&'static str],
    pub operations: &'static [Operation],
}

pub struct Operation {
    pub id: &'static str,
    label: &'static str,
    /// `CUSTOM` reads the method from the `method` field.
    pub method: &'static str,
    /// `:name` is one rendered segment, `*name` a rendered path.
    pub path: &'static str,
}

impl Operation {
    fn uses(&self, field: &str) -> bool {
        self.path
            .split('/')
            .any(|part| part.strip_prefix([':', '*']) == Some(field))
    }
    pub fn search(&self) -> bool {
        self.path.starts_with("search/")
    }
    fn custom(&self) -> bool {
        self.method == "CUSTOM"
    }
}

pub const METHODS: [&str; 5] = ["GET", "POST", "PATCH", "PUT", "DELETE"];

macro_rules! operations {
    ($($method:ident $id:ident $label:literal $path:literal;)*) => {
        &[$(Operation {
            id: stringify!($id), label: $label, method: stringify!($method), path: $path,
        }),*]
    };
}

// The first operation of the first resource is each node's default. Keep it a read.
const REPOSITORY_RESOURCES: &[Resource] = &[
    Resource {
        id: "issues",
        label: "Issues",
        aliases: &[],
        operations: operations! {
            GET issues "List issues" "repos/:owner/:repository/issues";
            GET getIssue "Get issue" "repos/:owner/:repository/issues/:number";
            POST createIssue "Create issue" "repos/:owner/:repository/issues";
            PATCH updateIssue "Update issue" "repos/:owner/:repository/issues/:number";
            GET listIssueComments "List comments" "repos/:owner/:repository/issues/:number/comments";
            POST createIssueComment "Add comment" "repos/:owner/:repository/issues/:number/comments";
            POST addLabels "Add labels" "repos/:owner/:repository/issues/:number/labels";
        },
    },
    Resource {
        id: "pulls",
        label: "Pull requests",
        aliases: &["PR"],
        operations: operations! {
            GET pullRequests "List pull requests" "repos/:owner/:repository/pulls";
            GET getPullRequest "Get pull request" "repos/:owner/:repository/pulls/:number";
            POST createPullRequest "Create pull request" "repos/:owner/:repository/pulls";
            GET listPullRequestFiles "List changed files" "repos/:owner/:repository/pulls/:number/files";
            GET listPullRequestReviews "List reviews" "repos/:owner/:repository/pulls/:number/reviews";
        },
    },
    Resource {
        id: "repository",
        label: "Repository",
        aliases: &["repo"],
        operations: operations! {
            GET getRepository "Get repository" "repos/:owner/:repository";
            GET listBranches "List branches" "repos/:owner/:repository/branches";
            GET getContents "Get file or directory" "repos/:owner/:repository/contents/*path";
        },
    },
    Resource {
        id: "releases",
        label: "Releases",
        aliases: &[],
        operations: operations! {
            GET listReleases "List releases" "repos/:owner/:repository/releases";
            GET getLatestRelease "Get latest release" "repos/:owner/:repository/releases/latest";
        },
    },
    Resource {
        id: "actions",
        label: "Actions",
        aliases: &["workflow", "CI"],
        operations: operations! {
            GET listWorkflowRuns "List workflow runs" "repos/:owner/:repository/actions/runs";
            POST dispatchWorkflow "Run workflow" "repos/:owner/:repository/actions/workflows/:workflow/dispatches";
        },
    },
];

const API_RESOURCES: &[Resource] = &[
    Resource {
        id: "account",
        label: "Account",
        aliases: &["user"],
        operations: operations! {
            GET getAuthenticatedUser "Get signed-in user" "user";
            GET getRateLimit "Get rate limit" "rate_limit";
        },
    },
    Resource {
        id: "search",
        label: "Search",
        aliases: &["find"],
        operations: operations! {
            GET searchIssues "Search issues and pull requests" "search/issues";
            GET searchRepositories "Search repositories" "search/repositories";
        },
    },
    Resource {
        id: "custom",
        label: "Custom request",
        aliases: &["REST", "HTTP"],
        operations: operations! {
            CUSTOM request "Send REST request" "*path";
        },
    },
];

pub fn resources(kind: &str) -> Option<&'static [Resource]> {
    match kind {
        REPOSITORY => Some(REPOSITORY_RESOURCES),
        API => Some(API_RESOURCES),
        _ => None,
    }
}

fn aliased(mut choice: Value, aliases: &[&str]) -> Value {
    if !aliases.is_empty() {
        choice["aliases"] = json!(aliases);
    }
    choice
}

pub fn schema(kind: &str) -> Result<Value, String> {
    let resources = resources(kind).ok_or("unknown GitHub node")?;
    let ids = |test: &dyn Fn(&Operation) -> bool| -> Vec<&str> {
        resources
            .iter()
            .flat_map(|r| r.operations)
            .filter(|o| test(o))
            .map(|o| o.id)
            .collect()
    };
    let mut fields = vec![
        Field::resource(
            resources
                .iter()
                .map(|r| aliased(option(r.id, r.label), r.aliases))
                .collect(),
        )
        .searchable()
        .required(true)
        .default_value(resources[0].id),
        Field::operation(
            resources
                .iter()
                .flat_map(|r| {
                    r.operations
                        .iter()
                        .map(|o| dependent_option(o.id, o.label, &[r.id], r.aliases))
                })
                .collect(),
        )
        .depends_on("resource")
        .searchable()
        .required(true)
        .default_value(resources[0].operations[0].id),
    ];
    if kind == REPOSITORY {
        fields.extend([
            Field::text("baseUrl", "API base URL")
                .default_value(BASE)
                .runtime_expression(false),
            Field::identifier("owner", "Owner").templates(),
            Field::identifier("repository", "Repository").templates(),
            Field::identifier("number", "Issue or pull request number")
                .templates()
                .default_value("{{ $json.number }}")
                .when("operation", &ids(&|o| o.uses("number"))),
            Field::text("path", "File or directory path")
                .templates()
                .default_value("")
                .description("Leave empty for the repository root.")
                .placeholder("docs/README.md")
                .when("operation", &ids(&|o| o.uses("path"))),
            Field::identifier("workflow", "Workflow file or ID")
                .templates()
                .default_value("ci.yml")
                .when("operation", &ids(&|o| o.uses("workflow"))),
        ]);
    } else {
        fields.extend([
            Field::identifier("search", "Search query")
                .templates()
                .default_value("")
                .placeholder("repo:octocat/Hello-World is:open")
                .when("operation", &ids(&Operation::search)),
            Field::select("method", "Method", METHODS.map(|m| option(m, m)).into())
                .default_value("GET")
                .runtime_expression(false)
                .when("operation", &ids(&Operation::custom)),
            Field::identifier("path", "Path below https://api.github.com")
                .templates()
                .default_value("/user/repos")
                .when("operation", &ids(&|o| o.uses("path"))),
        ]);
    }
    fields.push(Field::query_parameters("query").templates());
    let mut body = Field::payload("body")
        .templates()
        .default_value(if kind == REPOSITORY { "{}" } else { "" })
        .when("operation", &ids(&|o| o.method != "GET"));
    if kind == API {
        body = body.label("JSON payload (ignored for GET)");
    }
    fields.push(body);
    let mut fields: Vec<Value> = fields.into_iter().map(Field::render).collect();
    if kind == API {
        let mut confirm = Field::switch("confirm", "Confirm DELETE request")
            .default_value(false)
            .runtime_expression(false)
            .description("Applies to every input item. Changing the method clears it.")
            .when("operation", &ids(&Operation::custom))
            .when("method", &["DELETE"])
            .render();
        confirm["confirmationFor"] = json!("method");
        fields.push(confirm);
    }
    let mut raw = Field::switch("useRawData", "Raw data (full response)")
        .default_value(false)
        .runtime_expression(false)
        .description(if kind == REPOSITORY {
            "Return one item per request with status, headers, body and rateLimit when available. Leave unchecked to split top-level lists into items. Enable for decoded UTF-8 file text."
        } else {
            "Return one item per request with status, headers, body and rateLimit when available. Leave unchecked to split top-level lists into items."
        })
        .render();
    raw["widget"] = json!("checkbox");
    fields.push(raw);
    forms::schema(json!({"httpBodyMiB":10,"fields":fields}))
}
