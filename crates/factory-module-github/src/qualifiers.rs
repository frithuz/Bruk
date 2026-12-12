//! The filter qualifiers GitHub's issue search has, and the search query they make.

use factory_module_api::issues::{
    IssueFilterClause, IssueFilterQualifier, QualifierValue, WorkKind, standard,
};

/// GitHub's own qualifiers, which only its search can check.
const INVOLVES: &str = "involves";
const COMMENTER: &str = "commenter";
const ISSUE_TYPE: &str = "issue_type";
const LINKED: &str = "linked";
const PROJECT: &str = "project";

const BASE: &str = "base";
const HEAD: &str = "head";
const DRAFT: &str = "draft";
const REVIEW: &str = "review";
const REVIEW_REQUESTED: &str = "review-requested";

/// The qualifiers the intake editors offer for this kind of work, in order.
pub fn filter_qualifiers(kind: WorkKind) -> Vec<IssueFilterQualifier> {
    let q = |id: &str, label: &str, field: &str, placeholder: &str| {
        IssueFilterQualifier::new(id, label, field).with_placeholder(placeholder)
    };
    let mut qualifiers = vec![
        q(standard::LABEL, "Has label", "Issue label", "e.g. security"),
        q(
            standard::ASSIGNEE,
            "Assigned to",
            "GitHub assignee",
            "e.g. @octocat or @me",
        ),
        q(
            standard::AUTHOR,
            "Author",
            "Author username",
            "e.g. @dependabot[bot]",
        ),
        q(
            standard::MILESTONE,
            "Milestone",
            "Milestone title",
            "e.g. v2.0",
        ),
        q(
            standard::MENTIONS,
            "Mentions",
            "Mentioned username",
            "e.g. @octocat",
        ),
        q(INVOLVES, "Involves", "Involved username", "e.g. @octocat")
            .with_value(QualifierValue::Person)
            .with_summary("involves {value}")
            .with_negated_summary("does not involve {value}"),
        q(
            COMMENTER,
            "Commenter",
            "Commenter username",
            "e.g. @octocat",
        )
        .with_value(QualifierValue::Person)
        .with_summary("commented by {value}")
        .with_negated_summary("not commented by {value}"),
    ];
    match kind {
        WorkKind::Issue => qualifiers.push(
            q(ISSUE_TYPE, "Issue type", "Issue type", "e.g. Bug")
                .with_summary("type {value}")
                .with_negated_summary("not type {value}"),
        ),
        WorkKind::PullRequest => qualifiers.extend([
            q(BASE, "Base branch", "Target branch", "e.g. main")
                .with_summary("base {value}")
                .with_negated_summary("base is not {value}"),
            q(HEAD, "Head branch", "Source branch", "e.g. docs/readme")
                .with_summary("head {value}")
                .with_negated_summary("head is not {value}"),
            q(DRAFT, "Draft", "Draft status", "true or false")
                .with_summary("draft {value}")
                .with_negated_summary("draft is not {value}"),
            q(
                REVIEW,
                "Review",
                "Review status",
                "none, required, approved, changes_requested",
            )
            .with_summary("review {value}")
            .with_negated_summary("review is not {value}"),
            q(
                REVIEW_REQUESTED,
                "Review requested",
                "Reviewer username",
                "e.g. @octocat or @me",
            )
            .with_value(QualifierValue::Person)
            .with_summary("review requested from {value}")
            .with_negated_summary("no review requested from {value}"),
        ]),
    }
    qualifiers.extend([
        q(
            standard::MISSING,
            "Missing (no:)",
            "Missing field",
            "assignee, label, milestone, project",
        )
        .with_supports_negation(false),
        q(
            standard::IN_TITLE,
            "Title contains",
            "Title text",
            "e.g. timeout",
        ),
        q(
            standard::IN_BODY,
            "Body contains",
            "Body text",
            "e.g. stack trace",
        ),
        q(
            standard::TEXT,
            "Text contains",
            "Search text",
            "e.g. rate limit",
        ),
        q(
            standard::COMMENTS,
            "Comments",
            "Comment count",
            "e.g. >2, 0, 1..5",
        ),
        q(
            standard::CREATED,
            "Created date",
            "Created filter",
            "e.g. >=2026-01-01",
        ),
        q(
            standard::UPDATED,
            "Updated date",
            "Updated filter",
            "e.g. >2026-11-01",
        ),
        q(
            LINKED,
            "Linked",
            "Linked resource",
            match kind {
                WorkKind::Issue => "e.g. pr",
                WorkKind::PullRequest => "e.g. issue",
            },
        )
        .with_summary("linked {value}")
        .with_negated_summary("not linked {value}"),
        q(PROJECT, "Project", "Project slug", "e.g. acme/1")
            .with_summary("in project {value}")
            .with_negated_summary("not in project {value}"),
        q(
            standard::QUERY,
            "GitHub search query",
            "GitHub search expression",
            "e.g. -label:wontfix reactions:>3",
        )
        .with_supports_negation(false),
    ]);
    qualifiers
}

/// The GitHub issue search query `clauses` make (`label:agent-ready -label:wontfix`), without the
/// repository, kind and open state. Empty when there are none.
pub fn search_query(clauses: &[IssueFilterClause]) -> String {
    clauses
        .iter()
        .map(query_token)
        .filter(|token| !token.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// One clause in GitHub's search syntax. Empty for an empty clause or a qualifier GitHub doesn't
/// have.
fn query_token(clause: &IssueFilterClause) -> String {
    let val = clause.value.trim();
    if val.is_empty() {
        return String::new();
    }
    let negatable = !matches!(
        clause.qualifier.as_str(),
        standard::MISSING | standard::QUERY
    );
    let neg = if clause.negated && negatable { "-" } else { "" };
    match clause.qualifier.as_str() {
        standard::LABEL
        | standard::ASSIGNEE
        | standard::AUTHOR
        | standard::MILESTONE
        | standard::MENTIONS
        | INVOLVES
        | COMMENTER
        | LINKED
        | BASE
        | HEAD
        | DRAFT
        | REVIEW
        | REVIEW_REQUESTED
        | PROJECT => format!("{neg}{}:{}", clause.qualifier, quote(val)),
        ISSUE_TYPE => format!("{neg}type:{}", quote(val)),
        standard::MISSING => format!("no:{}", quote(val)),
        standard::IN_TITLE => format!("{neg}{} in:title", quote(val)),
        standard::IN_BODY => format!("{neg}{} in:body", quote(val)),
        standard::TEXT => format!("{neg}{}", quote(val)),
        standard::COMMENTS | standard::CREATED | standard::UPDATED => {
            format!("{neg}{}:{val}", clause.qualifier)
        }
        standard::QUERY => val.to_owned(),
        _ => String::new(),
    }
}

fn quote(value: &str) -> String {
    if value.chars().any(char::is_whitespace) {
        format!("\"{}\"", value.replace('"', "\\\""))
    } else {
        value.to_owned()
    }
}
