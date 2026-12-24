//! Form fields that fill the JSON payload. One table drives visibility and
//! requests, so a value left over from another operation is never sent.
use crate::{Value, json, text};
use base64::{Engine, engine::general_purpose::STANDARD};
use wormation_plugin_sdk::forms::{Field, option};

enum Kind {
    Text,
    Long,
    /// Comma-separated text, or an expression that returns an array.
    List,
    Json,
    Flag,
    Choice(&'static [(&'static str, &'static str)]),
    /// Plain text that GitHub expects as base64.
    Base64,
    /// A short name that GitHub expects as a full Git reference.
    Reference(&'static str),
}
use Kind::*;

struct Parameter {
    name: &'static str,
    label: &'static str,
    key: &'static str,
    kind: Kind,
    operations: &'static [&'static str],
}

macro_rules! parameters {
    ($($name:ident $label:literal $key:literal $kind:expr, [$($op:ident)*];)*) => {
        &[$(Parameter {
            name: stringify!($name), label: $label, key: $key, kind: $kind,
            operations: &[$(stringify!($op)),*],
        }),*]
    };
}

const PARAMETERS: &[Parameter] = parameters! {
    newBranch "New branch" "ref" Reference("refs/heads/"), [createBranch];
    newTag "New tag" "ref" Reference("refs/tags/"), [createTag];
    sha "Commit SHA" "sha" Text, [createBranch createTag moveBranch];
    tagName "Tag" "tag_name" Text, [createRelease updateRelease generateReleaseNotes];
    name "Name" "name" Text,
        [createRelease updateRelease createLabel createVariable createRepository createOrganizationRepository];
    title "Title" "title" Text,
        [createIssue updateIssue createPullRequest updatePullRequest createMilestone updateMilestone createProjectDraft];
    head "Head branch" "head" Text, [createPullRequest mergeBranch];
    base "Base branch" "base" Text, [createPullRequest updatePullRequest mergeBranch];
    content "Text (Markdown)" "body" Long,
        [createIssue updateIssue createIssueComment updateIssueComment createPullRequest updatePullRequest
         createReview submitReview createReviewComment replyReviewComment updateReviewComment
         createCommitComment createRelease updateRelease createProjectDraft];
    labels "Labels (comma-separated)" "labels" List, [createIssue updateIssue addLabels setLabels];
    assignees "Assignees (comma-separated)" "assignees" List,
        [createIssue updateIssue addAssignees removeAssignees];
    reviewers "Reviewers (comma-separated)" "reviewers" List, [requestReviewers removeReviewers];
    teamReviewers "Team reviewers (comma-separated slugs)" "team_reviewers" List,
        [requestReviewers removeReviewers];
    state "State" "state" Choice(&[("open", "Open"), ("closed", "Closed")]),
        [updateIssue updatePullRequest updateMilestone];
    stateReason "Reason" "state_reason"
        Choice(&[("completed", "Completed"), ("not_planned", "Not planned"), ("reopened", "Reopened")]),
        [updateIssue];
    event "Review" "event"
        Choice(&[("APPROVE", "Approve"), ("REQUEST_CHANGES", "Request changes"), ("COMMENT", "Comment")]),
        [createReview submitReview];
    dismissal "Reason" "message" Text, [dismissReview];
    mergeMethod "Merge method" "merge_method"
        Choice(&[("merge", "Merge commit"), ("squash", "Squash"), ("rebase", "Rebase")]),
        [mergePullRequest];
    headSha "Expected head SHA" "sha" Text, [mergePullRequest];
    commitMessage "Commit message" "message" Text, [writeFile deleteFile createCommit];
    fileText "File text" "content" Base64, [writeFile];
    fileSha "Current file SHA (required to replace or delete)" "sha" Text, [writeFile deleteFile];
    targetBranch "Branch" "branch" Text, [writeFile deleteFile syncFork];
    targetRef "Branch or tag" "ref" Text, [dispatchWorkflow createDeployment];
    workflowInputs "Workflow inputs (JSON object)" "inputs" Json, [dispatchWorkflow];
    runDetails "Return the new run" "return_run_details" Flag, [dispatchWorkflow];
    environment "Environment" "environment" Text, [createDeployment];
    color "Color (hex without #)" "color" Text, [createLabel updateLabel];
    description "Description" "description" Text,
        [createLabel updateLabel createMilestone updateMilestone createRepository createOrganizationRepository
         updateRepository createGist updateGist];
    value "Value" "value" Text, [createVariable updateVariable];
    draft "Draft" "draft" Flag, [createPullRequest createRelease updateRelease];
    prerelease "Pre-release" "prerelease" Flag, [createRelease updateRelease];
    generateNotes "Generate release notes" "generate_release_notes" Flag, [createRelease];
    private "Private" "private" Flag, [createRepository createOrganizationRepository];
};

const YES_NO: &[(&str, &str)] = &[("true", "Yes"), ("false", "No")];

/// The fields of the given operations.
pub fn fields(operations: &[&str]) -> Vec<Field> {
    PARAMETERS
        .iter()
        .filter_map(|p| {
            let mut used = p.operations.to_vec();
            used.retain(|id| operations.contains(id));
            (!used.is_empty()).then_some((p, used))
        })
        .map(|(p, used)| {
            let choices = |values: &[(&str, &str)]| {
                let mut options = vec![option("", "Not set")];
                options.extend(values.iter().map(|(value, label)| option(value, label)));
                Field::select(p.name, p.label, options)
                    .default_value("")
                    .runtime_expression(false)
            };
            match p.kind {
                Flag => choices(YES_NO),
                Choice(values) => choices(values),
                Long | Base64 => Field::multiline(p.name, p.label).templates(),
                Json => Field::code(p.name, p.label).templates(),
                Text | List | Reference(_) => Field::text(p.name, p.label).templates(),
            }
            .when("operation", &used)
        })
        .collect()
}

/// Merge filled fields into the payload. Empty results are left out, so use
/// the JSON payload to clear a value.
pub fn apply(
    operation: &str,
    config: &Value,
    mut payload: Option<Value>,
    render: impl Fn(&str) -> Result<Value, String>,
) -> Result<Option<Value>, String> {
    for p in PARAMETERS
        .iter()
        .filter(|p| p.operations.contains(&operation))
    {
        if config[p.name].is_null() || config[p.name] == "" {
            continue;
        }
        let value = match p.kind {
            Flag => match config[p.name].as_str() {
                Some("true") => json!(true),
                Some("false") => json!(false),
                _ => return Err(format!("select a supported `{}`", p.name)),
            },
            Choice(values) => values
                .iter()
                .find(|(value, _)| config[p.name] == *value)
                .map(|(value, _)| json!(value))
                .ok_or_else(|| format!("select a supported `{}`", p.name))?,
            _ => {
                let value = render(p.name)?;
                if value.is_null() || value == "" {
                    continue;
                }
                convert(p, value)?
            }
        };
        payload
            .get_or_insert_with(|| json!({}))
            .as_object_mut()
            .ok_or("Form fields require a JSON object as payload")?
            .insert(p.key.into(), value);
    }
    Ok(payload)
}

fn convert(p: &Parameter, value: Value) -> Result<Value, String> {
    Ok(match p.kind {
        List => match value {
            Value::Array(_) => value,
            other => text(&other)
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .collect(),
        },
        Json => {
            let value = match value {
                Value::String(s) => serde_json::from_str(&s)
                    .map_err(|_| format!("`{}` is not valid JSON", p.name))?,
                other => other,
            };
            if !value.is_object() {
                return Err(format!("`{}` must be a JSON object", p.name));
            }
            value
        }
        Base64 => STANDARD.encode(text(&value)).into(),
        Reference(prefix) => {
            let name = text(&value);
            format!("{prefix}{}", name.trim().trim_start_matches(prefix)).into()
        }
        _ => text(&value).into(),
    })
}

#[cfg(test)]
pub fn operations() -> impl Iterator<Item = &'static str> {
    PARAMETERS.iter().flat_map(|p| p.operations).copied()
}
