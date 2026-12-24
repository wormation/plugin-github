//! One table per node drives the operation choices, field visibility and routes.
use crate::{API, REPOSITORY, Value, json};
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
    /// Sends the JSON payload and form fields.
    pub payload: bool,
    pub list: List,
}

/// How a read returns its results, and so whether pages can be combined.
#[derive(Clone, Copy, PartialEq)]
pub enum List {
    No,
    /// A top-level array.
    Plain,
    /// One array inside an object, such as `items` next to `total_count`.
    Wrapped,
}

impl Operation {
    fn uses(&self, field: &str) -> bool {
        self.inputs().any(|name| name == field)
    }
    pub fn inputs(&self) -> impl Iterator<Item = &'static str> {
        self.path
            .split('/')
            .filter_map(|part| part.strip_prefix([':', '*']))
    }
    /// Only the repository root is a valid empty path.
    pub fn optional(&self, input: &str) -> bool {
        self.id == "getContents" && input == "path"
    }
    pub fn search(&self) -> bool {
        self.path.starts_with("search/")
    }
    pub fn custom(&self) -> bool {
        self.method == "CUSTOM"
    }
    pub fn graphql(&self) -> bool {
        self.id == "graphql"
    }
    pub fn diff(&self) -> bool {
        matches!(self.id, "getPullRequestDiff" | "getCommitDiff")
    }
    /// Returns a file whose base64 content can be decoded.
    pub fn contents(&self) -> bool {
        matches!(self.id, "getContents" | "getFileText" | "getReadme")
    }
    pub fn paged(&self) -> bool {
        self.list != List::No || self.custom()
    }
    /// Permanent deletions need a confirmation. Removing a label or an
    /// assignee can be undone and does not.
    pub fn deletes(&self) -> bool {
        self.method == "DELETE" && self.id.starts_with("delete")
    }
}

pub const METHODS: [&str; 5] = ["GET", "POST", "PATCH", "PUT", "DELETE"];

// GET returns one result, LIST a top-level array, WRAP an array in an object.
// POST, PATCH, PUT and UNSET (DELETE) send a payload. RUN (POST), SET (PUT),
// MARK (PATCH) and DELETE never do.
macro_rules! operations {
    ($($verb:ident $id:ident $label:literal $path:literal;)*) => {
        &[$(operations!(@one $verb $id $label $path)),*]
    };
    (@one GET $($op:tt)*) => { operations!(@op "GET" false No $($op)*) };
    (@one LIST $($op:tt)*) => { operations!(@op "GET" false Plain $($op)*) };
    (@one WRAP $($op:tt)*) => { operations!(@op "GET" false Wrapped $($op)*) };
    (@one POST $($op:tt)*) => { operations!(@op "POST" true No $($op)*) };
    (@one PATCH $($op:tt)*) => { operations!(@op "PATCH" true No $($op)*) };
    (@one PUT $($op:tt)*) => { operations!(@op "PUT" true No $($op)*) };
    (@one UNSET $($op:tt)*) => { operations!(@op "DELETE" true No $($op)*) };
    (@one RUN $($op:tt)*) => { operations!(@op "POST" false No $($op)*) };
    (@one SET $($op:tt)*) => { operations!(@op "PUT" false No $($op)*) };
    (@one MARK $($op:tt)*) => { operations!(@op "PATCH" false No $($op)*) };
    (@one DELETE $($op:tt)*) => { operations!(@op "DELETE" false No $($op)*) };
    (@one CUSTOM $($op:tt)*) => { operations!(@op "CUSTOM" true No $($op)*) };
    (@op $method:literal $payload:literal $list:ident $id:ident $label:literal $path:literal) => {
        Operation {
            id: stringify!($id), label: $label, method: $method, path: $path,
            payload: $payload, list: List::$list,
        }
    };
}

// The first operation of the first resource is each node's default. Keep it a read.
const REPOSITORY_RESOURCES: &[Resource] = &[
    Resource {
        id: "issues",
        label: "Issues",
        aliases: &[],
        operations: operations! {
            LIST issues "List issues" "repos/:owner/:repository/issues";
            GET getIssue "Get issue" "repos/:owner/:repository/issues/:number";
            POST createIssue "Create issue" "repos/:owner/:repository/issues";
            PATCH updateIssue "Update issue" "repos/:owner/:repository/issues/:number";
            LIST listIssueComments "List comments" "repos/:owner/:repository/issues/:number/comments";
            POST createIssueComment "Add comment" "repos/:owner/:repository/issues/:number/comments";
            PATCH updateIssueComment "Update comment" "repos/:owner/:repository/issues/comments/:commentId";
            DELETE deleteIssueComment "Delete comment" "repos/:owner/:repository/issues/comments/:commentId";
            POST addLabels "Add labels" "repos/:owner/:repository/issues/:number/labels";
            PUT setLabels "Replace labels" "repos/:owner/:repository/issues/:number/labels";
            DELETE removeLabel "Remove label" "repos/:owner/:repository/issues/:number/labels/:label";
            POST addAssignees "Add assignees" "repos/:owner/:repository/issues/:number/assignees";
            UNSET removeAssignees "Remove assignees" "repos/:owner/:repository/issues/:number/assignees";
            PUT lockIssue "Lock conversation" "repos/:owner/:repository/issues/:number/lock";
            DELETE unlockIssue "Unlock conversation" "repos/:owner/:repository/issues/:number/lock";
            LIST listSubIssues "List sub-issues" "repos/:owner/:repository/issues/:number/sub_issues";
            POST addSubIssue "Add sub-issue" "repos/:owner/:repository/issues/:number/sub_issues";
            UNSET removeSubIssue "Remove sub-issue" "repos/:owner/:repository/issues/:number/sub_issue";
            LIST listBlockedBy "List blocking issues" "repos/:owner/:repository/issues/:number/dependencies/blocked_by";
            POST addBlockedBy "Add blocking issue" "repos/:owner/:repository/issues/:number/dependencies/blocked_by";
            LIST listTimeline "List timeline" "repos/:owner/:repository/issues/:number/timeline";
            POST addIssueReaction "Add reaction" "repos/:owner/:repository/issues/:number/reactions";
        },
    },
    Resource {
        id: "pulls",
        label: "Pull requests",
        aliases: &["PR"],
        operations: operations! {
            LIST pullRequests "List pull requests" "repos/:owner/:repository/pulls";
            GET getPullRequest "Get pull request" "repos/:owner/:repository/pulls/:number";
            GET getPullRequestDiff "Get diff as text" "repos/:owner/:repository/pulls/:number";
            POST createPullRequest "Create pull request" "repos/:owner/:repository/pulls";
            PATCH updatePullRequest "Update pull request" "repos/:owner/:repository/pulls/:number";
            PUT mergePullRequest "Merge pull request" "repos/:owner/:repository/pulls/:number/merge";
            PUT updatePullRequestBranch "Update branch from base" "repos/:owner/:repository/pulls/:number/update-branch";
            LIST listPullRequestFiles "List changed files" "repos/:owner/:repository/pulls/:number/files";
            LIST listPullRequestCommits "List commits" "repos/:owner/:repository/pulls/:number/commits";
            LIST listPullRequestReviews "List reviews" "repos/:owner/:repository/pulls/:number/reviews";
            POST createReview "Create review" "repos/:owner/:repository/pulls/:number/reviews";
            POST submitReview "Submit pending review" "repos/:owner/:repository/pulls/:number/reviews/:reviewId/events";
            PUT dismissReview "Dismiss review" "repos/:owner/:repository/pulls/:number/reviews/:reviewId/dismissals";
            POST requestReviewers "Request reviewers" "repos/:owner/:repository/pulls/:number/requested_reviewers";
            UNSET removeReviewers "Remove requested reviewers" "repos/:owner/:repository/pulls/:number/requested_reviewers";
            LIST listReviewComments "List review comments" "repos/:owner/:repository/pulls/:number/comments";
            POST createReviewComment "Add review comment" "repos/:owner/:repository/pulls/:number/comments";
            POST replyReviewComment "Reply to review comment" "repos/:owner/:repository/pulls/:number/comments/:commentId/replies";
            PATCH updateReviewComment "Update review comment" "repos/:owner/:repository/pulls/comments/:commentId";
            DELETE deleteReviewComment "Delete review comment" "repos/:owner/:repository/pulls/comments/:commentId";
        },
    },
    Resource {
        id: "repository",
        label: "Repository",
        aliases: &["repo"],
        operations: operations! {
            GET getRepository "Get repository" "repos/:owner/:repository";
            PATCH updateRepository "Update repository" "repos/:owner/:repository";
            LIST listBranches "List branches" "repos/:owner/:repository/branches";
            GET getContents "Get file or directory" "repos/:owner/:repository/contents/*path";
            GET getFileText "Get file as text" "repos/:owner/:repository/contents/*path";
            GET getReadme "Get README" "repos/:owner/:repository/readme";
            PUT writeFile "Create or update file" "repos/:owner/:repository/contents/*path";
            UNSET deleteFile "Delete file" "repos/:owner/:repository/contents/*path";
            LIST listContributors "List contributors" "repos/:owner/:repository/contributors";
            GET listLanguages "Get languages" "repos/:owner/:repository/languages";
            GET getTopics "Get topics" "repos/:owner/:repository/topics";
            PUT replaceTopics "Replace topics" "repos/:owner/:repository/topics";
            LIST listForks "List forks" "repos/:owner/:repository/forks";
            POST createFork "Create fork" "repos/:owner/:repository/forks";
            POST syncFork "Sync fork with upstream" "repos/:owner/:repository/merge-upstream";
            POST dispatchRepository "Send repository dispatch event" "repos/:owner/:repository/dispatches";
            LIST listCollaborators "List collaborators" "repos/:owner/:repository/collaborators";
            GET getPermission "Get collaborator permission" "repos/:owner/:repository/collaborators/:username/permission";
            PUT addCollaborator "Add collaborator" "repos/:owner/:repository/collaborators/:username";
            DELETE removeCollaborator "Remove collaborator" "repos/:owner/:repository/collaborators/:username";
        },
    },
    Resource {
        id: "commits",
        label: "Branches, commits and tags",
        aliases: &["git"],
        operations: operations! {
            GET getBranch "Get branch" "repos/:owner/:repository/branches/:branch";
            POST createBranch "Create branch" "repos/:owner/:repository/git/refs";
            PATCH moveBranch "Move branch to commit" "repos/:owner/:repository/git/refs/heads/*branch";
            POST renameBranch "Rename branch" "repos/:owner/:repository/branches/:branch/rename";
            DELETE deleteBranch "Delete branch" "repos/:owner/:repository/git/refs/heads/*branch";
            POST mergeBranch "Merge branch" "repos/:owner/:repository/merges";
            LIST listCommits "List commits" "repos/:owner/:repository/commits";
            GET getCommit "Get commit" "repos/:owner/:repository/commits/:ref";
            GET getCommitDiff "Get commit diff as text" "repos/:owner/:repository/commits/:ref";
            GET compareCommits "Compare commits" "repos/:owner/:repository/compare/:basehead";
            LIST listCommitPulls "List pull requests of commit" "repos/:owner/:repository/commits/:ref/pulls";
            POST createCommitComment "Comment on commit" "repos/:owner/:repository/commits/:ref/comments";
            GET getCombinedStatus "Get combined status" "repos/:owner/:repository/commits/:ref/status";
            POST createCommitStatus "Set commit status" "repos/:owner/:repository/statuses/:ref";
            WRAP listCheckRuns "List check runs" "repos/:owner/:repository/commits/:ref/check-runs";
            LIST listTags "List tags" "repos/:owner/:repository/tags";
            POST createTag "Create tag" "repos/:owner/:repository/git/refs";
            DELETE deleteTag "Delete tag" "repos/:owner/:repository/git/refs/tags/*tag";
            GET getTree "Get tree" "repos/:owner/:repository/git/trees/:ref";
            POST createTree "Create tree" "repos/:owner/:repository/git/trees";
            POST createCommit "Create commit from tree" "repos/:owner/:repository/git/commits";
        },
    },
    Resource {
        id: "planning",
        label: "Labels and milestones",
        aliases: &[],
        operations: operations! {
            LIST listLabels "List labels" "repos/:owner/:repository/labels";
            POST createLabel "Create label" "repos/:owner/:repository/labels";
            PATCH updateLabel "Update label" "repos/:owner/:repository/labels/:label";
            DELETE deleteLabel "Delete label" "repos/:owner/:repository/labels/:label";
            LIST listMilestones "List milestones" "repos/:owner/:repository/milestones";
            GET getMilestone "Get milestone" "repos/:owner/:repository/milestones/:milestoneNumber";
            POST createMilestone "Create milestone" "repos/:owner/:repository/milestones";
            PATCH updateMilestone "Update milestone" "repos/:owner/:repository/milestones/:milestoneNumber";
            DELETE deleteMilestone "Delete milestone" "repos/:owner/:repository/milestones/:milestoneNumber";
            LIST listAssignees "List possible assignees" "repos/:owner/:repository/assignees";
        },
    },
    Resource {
        id: "releases",
        label: "Releases",
        aliases: &[],
        operations: operations! {
            LIST listReleases "List releases" "repos/:owner/:repository/releases";
            GET getLatestRelease "Get latest release" "repos/:owner/:repository/releases/latest";
            GET getReleaseByTag "Get release by tag" "repos/:owner/:repository/releases/tags/:tag";
            GET getRelease "Get release" "repos/:owner/:repository/releases/:releaseId";
            POST createRelease "Create release" "repos/:owner/:repository/releases";
            PATCH updateRelease "Update release" "repos/:owner/:repository/releases/:releaseId";
            DELETE deleteRelease "Delete release" "repos/:owner/:repository/releases/:releaseId";
            POST generateReleaseNotes "Generate release notes" "repos/:owner/:repository/releases/generate-notes";
            LIST listReleaseAssets "List assets" "repos/:owner/:repository/releases/:releaseId/assets";
            DELETE deleteReleaseAsset "Delete asset" "repos/:owner/:repository/releases/assets/:assetId";
        },
    },
    Resource {
        id: "actions",
        label: "Actions",
        aliases: &["workflow", "CI"],
        operations: operations! {
            WRAP listWorkflowRuns "List workflow runs" "repos/:owner/:repository/actions/runs";
            GET getWorkflowRun "Get workflow run" "repos/:owner/:repository/actions/runs/:runId";
            POST dispatchWorkflow "Run workflow" "repos/:owner/:repository/actions/workflows/:workflow/dispatches";
            POST rerunWorkflow "Re-run all jobs" "repos/:owner/:repository/actions/runs/:runId/rerun";
            POST rerunFailedJobs "Re-run failed jobs" "repos/:owner/:repository/actions/runs/:runId/rerun-failed-jobs";
            RUN cancelWorkflowRun "Cancel run" "repos/:owner/:repository/actions/runs/:runId/cancel";
            DELETE deleteWorkflowRun "Delete run" "repos/:owner/:repository/actions/runs/:runId";
            WRAP listRunJobs "List jobs of run" "repos/:owner/:repository/actions/runs/:runId/jobs";
            GET getJob "Get job" "repos/:owner/:repository/actions/jobs/:jobId";
            WRAP listRunArtifacts "List artifacts of run" "repos/:owner/:repository/actions/runs/:runId/artifacts";
            DELETE deleteArtifact "Delete artifact" "repos/:owner/:repository/actions/artifacts/:artifactId";
            WRAP listWorkflows "List workflows" "repos/:owner/:repository/actions/workflows";
            WRAP listRunsOfWorkflow "List runs of workflow" "repos/:owner/:repository/actions/workflows/:workflow/runs";
            SET enableWorkflow "Enable workflow" "repos/:owner/:repository/actions/workflows/:workflow/enable";
            SET disableWorkflow "Disable workflow" "repos/:owner/:repository/actions/workflows/:workflow/disable";
            GET listPendingDeployments "List pending approvals" "repos/:owner/:repository/actions/runs/:runId/pending_deployments";
            POST reviewDeployments "Approve or reject deployments" "repos/:owner/:repository/actions/runs/:runId/pending_deployments";
            WRAP listVariables "List variables" "repos/:owner/:repository/actions/variables";
            POST createVariable "Create variable" "repos/:owner/:repository/actions/variables";
            PATCH updateVariable "Update variable" "repos/:owner/:repository/actions/variables/:variable";
            DELETE deleteVariable "Delete variable" "repos/:owner/:repository/actions/variables/:variable";
        },
    },
    Resource {
        id: "deployments",
        label: "Deployments",
        aliases: &["environment"],
        operations: operations! {
            LIST listDeployments "List deployments" "repos/:owner/:repository/deployments";
            POST createDeployment "Create deployment" "repos/:owner/:repository/deployments";
            LIST listDeploymentStatuses "List statuses" "repos/:owner/:repository/deployments/:deploymentId/statuses";
            POST createDeploymentStatus "Set status" "repos/:owner/:repository/deployments/:deploymentId/statuses";
            WRAP listEnvironments "List environments" "repos/:owner/:repository/environments";
        },
    },
    Resource {
        id: "security",
        label: "Security alerts",
        aliases: &["Dependabot", "CodeQL"],
        operations: operations! {
            LIST listDependabotAlerts "List Dependabot alerts" "repos/:owner/:repository/dependabot/alerts";
            GET getDependabotAlert "Get Dependabot alert" "repos/:owner/:repository/dependabot/alerts/:alertNumber";
            PATCH updateDependabotAlert "Update Dependabot alert" "repos/:owner/:repository/dependabot/alerts/:alertNumber";
            LIST listCodeAlerts "List code scanning alerts" "repos/:owner/:repository/code-scanning/alerts";
            GET getCodeAlert "Get code scanning alert" "repos/:owner/:repository/code-scanning/alerts/:alertNumber";
            PATCH updateCodeAlert "Update code scanning alert" "repos/:owner/:repository/code-scanning/alerts/:alertNumber";
            LIST listSecretAlerts "List secret scanning alerts" "repos/:owner/:repository/secret-scanning/alerts";
            GET getSecretAlert "Get secret scanning alert" "repos/:owner/:repository/secret-scanning/alerts/:alertNumber";
            PATCH updateSecretAlert "Update secret scanning alert" "repos/:owner/:repository/secret-scanning/alerts/:alertNumber";
        },
    },
    Resource {
        id: "webhooks",
        label: "Webhooks",
        aliases: &["hook"],
        operations: operations! {
            LIST listWebhooks "List webhooks" "repos/:owner/:repository/hooks";
            POST createWebhook "Create webhook" "repos/:owner/:repository/hooks";
            PATCH updateWebhook "Update webhook" "repos/:owner/:repository/hooks/:hookId";
            DELETE deleteWebhook "Delete webhook" "repos/:owner/:repository/hooks/:hookId";
            RUN pingWebhook "Ping webhook" "repos/:owner/:repository/hooks/:hookId/pings";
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
            LIST listMyRepositories "List my repositories" "user/repos";
            POST createRepository "Create repository" "user/repos";
            LIST listMyIssues "List issues assigned to me" "issues";
            LIST listNotifications "List notifications" "notifications";
            MARK markThreadRead "Mark notification as read" "notifications/threads/:threadId";
            DELETE markThreadDone "Mark notification as done" "notifications/threads/:threadId";
            LIST listStarred "List starred repositories" "user/starred";
            LIST listMyTeams "List my teams" "user/teams";
        },
    },
    Resource {
        id: "search",
        label: "Search",
        aliases: &["find"],
        operations: operations! {
            WRAP searchIssues "Search issues and pull requests" "search/issues";
            WRAP searchRepositories "Search repositories" "search/repositories";
            WRAP searchCode "Search code" "search/code";
            WRAP searchCommits "Search commits" "search/commits";
            WRAP searchUsers "Search users and organizations" "search/users";
            WRAP searchTopics "Search topics" "search/topics";
        },
    },
    Resource {
        id: "organizations",
        label: "Organizations and teams",
        aliases: &["org"],
        operations: operations! {
            GET getOrganization "Get organization" "orgs/:organization";
            LIST listOrganizationRepositories "List repositories" "orgs/:organization/repos";
            POST createOrganizationRepository "Create repository" "orgs/:organization/repos";
            LIST listMembers "List members" "orgs/:organization/members";
            GET getMembership "Get membership" "orgs/:organization/memberships/:username";
            PUT setMembership "Invite member or set role" "orgs/:organization/memberships/:username";
            LIST listTeams "List teams" "orgs/:organization/teams";
            GET getTeam "Get team" "orgs/:organization/teams/:team";
            LIST listTeamMembers "List team members" "orgs/:organization/teams/:team/members";
            PUT addTeamMember "Add team member or set role" "orgs/:organization/teams/:team/memberships/:username";
            DELETE removeTeamMember "Remove team member" "orgs/:organization/teams/:team/memberships/:username";
            LIST listTeamRepositories "List team repositories" "orgs/:organization/teams/:team/repos";
        },
    },
    Resource {
        id: "projects",
        label: "Organization projects",
        aliases: &["board"],
        operations: operations! {
            LIST listProjects "List projects" "orgs/:organization/projectsV2";
            GET getProject "Get project" "orgs/:organization/projectsV2/:projectNumber";
            LIST listProjectFields "List fields" "orgs/:organization/projectsV2/:projectNumber/fields";
            LIST listProjectItems "List items" "orgs/:organization/projectsV2/:projectNumber/items";
            GET getProjectItem "Get item" "orgs/:organization/projectsV2/:projectNumber/items/:itemId";
            POST addProjectItem "Add issue or pull request" "orgs/:organization/projectsV2/:projectNumber/items";
            POST createProjectDraft "Create draft item" "orgs/:organization/projectsV2/:projectNumber/drafts";
            PATCH updateProjectItem "Update item fields" "orgs/:organization/projectsV2/:projectNumber/items/:itemId";
        },
    },
    Resource {
        id: "users",
        label: "Users",
        aliases: &[],
        operations: operations! {
            GET getUser "Get user" "users/:username";
            LIST listUserRepositories "List repositories" "users/:username/repos";
        },
    },
    Resource {
        id: "gists",
        label: "Gists",
        aliases: &["snippet"],
        operations: operations! {
            LIST listGists "List my gists" "gists";
            GET getGist "Get gist" "gists/:gistId";
            POST createGist "Create gist" "gists";
            PATCH updateGist "Update gist" "gists/:gistId";
        },
    },
    Resource {
        id: "graphql",
        label: "GraphQL",
        aliases: &["Discussions"],
        operations: operations! {
            RUN graphql "Send GraphQL request" "graphql";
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

/// Path inputs in form order: name, label, example.
const REPOSITORY_INPUTS: &[(&str, &str, &str)] = &[
    ("commentId", "Comment ID", ""),
    ("reviewId", "Review ID", ""),
    ("label", "Label name", "bug"),
    ("milestoneNumber", "Milestone number", ""),
    ("username", "Username", "octocat"),
    ("branch", "Branch", "main"),
    ("ref", "Commit SHA, branch or tag", "main"),
    ("basehead", "Base...head", "main...feature"),
    ("tag", "Tag", "v1.0.0"),
    ("releaseId", "Release ID", ""),
    ("assetId", "Asset ID", ""),
    ("runId", "Workflow run ID", ""),
    ("jobId", "Job ID", ""),
    ("artifactId", "Artifact ID", ""),
    ("variable", "Variable name", "STAGE"),
    ("deploymentId", "Deployment ID", ""),
    ("alertNumber", "Alert number", ""),
    ("hookId", "Webhook ID", ""),
];

const API_INPUTS: &[(&str, &str, &str)] = &[
    ("organization", "Organization", "octo-org"),
    ("team", "Team slug", "maintainers"),
    ("username", "Username", "octocat"),
    ("projectNumber", "Project number", ""),
    ("itemId", "Project item ID", ""),
    ("threadId", "Notification thread ID", ""),
    ("gistId", "Gist ID", ""),
];

/// Inputs that only accept digits.
pub fn numeric(input: &str) -> bool {
    matches!(input, "number" | "releaseId" | "alertNumber")
        || input.ends_with("Number")
        || (input.ends_with("Id") && input != "gistId")
}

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

/// The form as built by `schema`. Building it in the guest would exceed the
/// host's fuel limit for descriptors.
pub fn form(kind: &str) -> &'static str {
    match kind {
        REPOSITORY => include_str!("forms/repository.json"),
        _ => include_str!("forms/api.json"),
    }
}

#[cfg_attr(not(test), allow(dead_code))]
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
            Field::identifier("owner", "Owner").templates(),
            Field::identifier("repository", "Repository").templates(),
            Field::identifier("number", "Issue or pull request number")
                .templates()
                .default_value("{{ $json.number }}")
                .when("operation", &ids(&|o| o.uses("number"))),
            Field::text("path", "File or directory path")
                .templates()
                .default_value("")
                .description(
                    "Only Get file or directory accepts an empty path, for the repository root.",
                )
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
            Field::identifier("path", "API path")
                .templates()
                .default_value("/user/repos")
                .when("operation", &ids(&|o| o.uses("path"))),
        ]);
    }
    let inputs = if kind == REPOSITORY {
        REPOSITORY_INPUTS
    } else {
        API_INPUTS
    };
    for (name, label, example) in inputs {
        let mut field = Field::identifier(name, label)
            .templates()
            .when("operation", &ids(&|o| o.uses(name)));
        if !example.is_empty() {
            field = field.placeholder(example);
        }
        fields.push(field);
    }
    fields.extend(crate::parameters::fields(&ids(&|_| true)));
    if kind == API {
        fields.extend([
            Field::code("document", "GraphQL query or mutation")
                .required(true)
                .templates()
                .placeholder("query($login: String!) { user(login: $login) { id } }")
                .when("operation", &ids(&Operation::graphql)),
            Field::code("variables", "GraphQL variables (JSON object)")
                .templates()
                .default_value("{}")
                .when("operation", &ids(&Operation::graphql)),
        ]);
    }
    fields.push(Field::query_parameters("query").templates());
    let mut body = Field::payload("body")
        .templates()
        .default_value(if kind == REPOSITORY { "{}" } else { "" })
        .when("operation", &ids(&|o| o.payload));
    if kind == API {
        body = body.label("JSON payload (ignored for GET)");
    } else {
        body = body.description("Form fields above override the same keys.");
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
    if kind == REPOSITORY {
        let mut confirm = Field::switch("confirm", "Confirm permanent deletion")
            .default_value(false)
            .runtime_expression(false)
            .description("Applies to every input item. Changing the operation clears it.")
            .when("operation", &ids(&Operation::deletes))
            .render();
        confirm["confirmationFor"] = json!("operation");
        fields.push(confirm);
    }
    fields.push(
        Field::text("pages", "Maximum pages (1–100)")
            .default_value("1")
            .runtime_expression(false)
            .description(
                "Above 1, combines pages and requests 100 results each unless you set per_page.",
            )
            .when("operation", &ids(&Operation::paged))
            .render(),
    );
    fields.push(
        Field::switch("splitItems", "One item per result")
            .default_value(false)
            .runtime_expression(false)
            .description("Split the list inside the response, such as items or workflow_runs. Ignored for raw data.")
            .when("operation", &ids(&|o| o.list == List::Wrapped))
            .render(),
    );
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
    forms::schema(json!({"httpBodyMiB":10,"pagedReads":true,"pageLimit":100,"fields":fields}))
}
