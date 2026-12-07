//! The It's a Plan issue source: one project's issues, with its settings under Project Settings ›
//! Issues & intake.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex, PoisonError},
};

use factory_module_api::{
    CancelToken, IssueSourceId, ModuleContext, ModuleError,
    issues::{
        IssueFilterClause, IssueFilterQualifier, IssueList, IssueProject, IssueSourceDescriptor,
        IssueSourceProvider, effective_clauses,
    },
    services::LogLevel,
    settings::{
        Field, FieldCondition, FieldKind, FieldProblem, SettingsMap, SettingsSchema,
        SettingsSection,
    },
};
use serde_json::json;

use crate::{
    AGENT_WORKING_LABEL, DEFAULT_COMPLETED_DAYS, LOG_TARGET, MAX_COMPLETED_DAYS, SOURCE_ID,
    api::{self, ApiError, Client, Pause, sentence},
    changes::{Changes, Comment, LabelChange},
    check::{self, Account, ProjectAccess},
    config::{self, Resolved, check_project_ref},
    filters,
    pane::API_KEY_HELP,
    settings,
    sync::{DetailsCache, Sync},
    time::{self, Clock},
    trust::{self, Trust, Trusted},
};

/// Where the pane is, as a project's page names it.
const PANE: &str = "Settings › Modules › It's a Plan";

/// What the source calls the authors it trusts, as Bruk's switch and Unmatched name them.
const TRUSTED_AUTHORS: &str = "trusted authors";

/// What Bruk says under its switch: where people choose who counts.
const TRUSTED_AUTHORS_NOTE: &str = "Who counts is chosen under Trusted authors above. Issues from anyone else wait in Unmatched, where you can still queue them yourself.";

/// The issue details read so far, per server and project.
type DetailsCaches = HashMap<(String, String), DetailsCache>;

/// It's a Plan: one project's issues.
pub struct ItsAPlanIssues {
    pause: Arc<Pause>,
    clock: Arc<Clock>,
    /// The details read of each project's issues, by server and project, so a sync reads only
    /// those of issues that are new or changed. Kept in memory only.
    details: Mutex<DetailsCaches>,
}

impl ItsAPlanIssues {
    pub fn new() -> Self {
        Self::with_parts(Arc::new(api::wait_out), Arc::new(time::now))
    }

    /// The source, waiting out rate limits with `pause` and telling the time with `clock` (tests
    /// pass their own).
    pub(crate) fn with_parts(pause: Arc<Pause>, clock: Arc<Clock>) -> Self {
        Self {
            pause,
            clock,
            details: Mutex::default(),
        }
    }

    /// What every sync does before it lists: reads the project, and checks that the key can read
    /// and change its work items. Test & Sync (`testing`) first asks who the key acts as, which
    /// says whether the server is It's a Plan and accepts the key, and also notes whether the key
    /// can create the working label and, while the project trusts members of some roles only,
    /// checks that it can read the project's members. Every error says where the server and key
    /// came from.
    fn open(
        &self,
        ctx: &ModuleContext,
        project: &IssueProject,
        testing: bool,
        cancel: &CancelToken,
    ) -> Result<Opened, ModuleError> {
        let resolved = config::resolve(ctx, project)?;
        let client = Client::new(ctx, &resolved.server, &resolved.key, self.pause.as_ref())
            .for_project(&resolved.project);
        let sources = resolved.sources();
        let fail = |err: ModuleError| {
            if testing && !err.is_cancelled() {
                log_check(
                    ctx,
                    &resolved,
                    LogLevel::Warn,
                    "failed",
                    &format!("err={err}"),
                );
            }
            explained(err, &sources)
        };
        let from_api = |err: ApiError| fail(err.into_module_error());

        let account = if testing {
            Some(check::account(&client, cancel).map_err(from_api)?)
        } else {
            None
        };
        let access = check::project_access(&client, &resolved.project, cancel).map_err(from_api)?;
        if !access.can_read {
            return Err(fail(ModuleError::invalid_input(format!(
                "This API key can't read work items in {}.",
                access.project
            ))));
        }
        // Working on an issue means changing it (its label, comments and status), so a key that
        // can only read the project's work items can't take work from it.
        if !access.can_edit {
            return Err(fail(ModuleError::invalid_input(format!(
                "This API key can read issues in {} but can't change them. Bruk works only on issues it can comment on, label and move, so use a key whose owner can edit the project's work items.",
                access.project
            ))));
        }
        // Filtering trusted authors by role reads the project's members, which a sync would be
        // refused: say so now rather than at the list.
        let trust = Trust::from_settings(&project.settings);
        if testing && trust.needs_roles() && !access.can_read_members {
            return Err(fail(ModuleError::invalid_input(trust::members_forbidden(
                &access.project,
            ))));
        }
        let mut notes = Vec::new();
        if !access.can_create_labels && !access.has_working_label {
            notes.push(format!(
                "This API key can't create labels in {}, so the {AGENT_WORKING_LABEL} label works only once the project has it.",
                access.project
            ));
        }
        if testing {
            log_check(
                ctx,
                &resolved,
                LogLevel::Info,
                "passed",
                &format!(
                    "server_from={} key_from={} completed_days={} completed_days_from={} trust={} notes={}",
                    resolved.server_from.name(),
                    resolved.key_from.name(),
                    resolved.completed_days,
                    resolved
                        .completed_days_from
                        .map_or("default", |from| from.name()),
                    trust.describe(),
                    notes.len()
                ),
            );
        }
        Ok(Opened {
            resolved,
            access,
            account,
            trust,
            notes,
            sources,
        })
    }

    /// Lists the project `opened` read: its open issues and those completed in the window that
    /// pass `filters`, reading only the details of issues new or changed since the last sync.
    fn sync(
        &self,
        ctx: &ModuleContext,
        opened: &Opened,
        filters: &[IssueFilterClause],
        cancel: &CancelToken,
    ) -> Result<IssueList, ModuleError> {
        let resolved = &opened.resolved;
        let project = opened.access.project.as_str();
        let client = Client::new(ctx, &resolved.server, &resolved.key, self.pause.as_ref())
            .for_project(project);
        let fail = |err: ApiError| explained(err.into_module_error(), &opened.sources);
        let clauses = effective_clauses(filters);
        let me = if filters::uses_me(&clauses) {
            match &opened.account {
                Some(account) => account.id.clone(),
                None => check::account(&client, cancel).map_err(fail)?.id,
            }
        } else {
            None
        };
        let trusted =
            Trusted::read(opened.trust.clone(), &client, project, cancel).map_err(fail)?;

        // Taken out while the sync runs, so syncs of other projects don't wait on it.
        let key = (resolved.server.base().to_owned(), project.to_owned());
        let mut cache = self.caches().remove(&key).unwrap_or_default();
        let synced = Sync {
            client: &client,
            project,
            setup: &opened.access.setup,
            clauses: &clauses,
            me: me.as_deref(),
            trusted: &trusted,
            completed_days: resolved.completed_days,
            now: (self.clock)(),
            cancel,
        }
        .run(&mut cache);
        self.caches().insert(key, cache);
        let synced = synced.map_err(fail)?;
        Ok(IssueList::new(project, synced.issues)
            .with_server_filtered(true)
            .with_complete(synced.complete))
    }

    /// Makes `change` to the project's issues, with the server and key it resolves to.
    fn change(
        &self,
        ctx: &ModuleContext,
        project: &IssueProject,
        cancel: &CancelToken,
        change: impl FnOnce(&Changes) -> Result<(), ModuleError>,
    ) -> Result<(), ModuleError> {
        let resolved = config::resolve(ctx, project)?;
        let client = Client::new(ctx, &resolved.server, &resolved.key, self.pause.as_ref())
            .for_project(&resolved.project);
        let sources = resolved.sources();
        change(&Changes {
            client: &client,
            project: &resolved.project,
            sources: &sources,
            cancel,
        })
    }

    fn caches(&self) -> std::sync::MutexGuard<'_, DetailsCaches> {
        self.details.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Default for ItsAPlanIssues {
    fn default() -> Self {
        Self::new()
    }
}

/// A project a sync can list, as [`ItsAPlanIssues::open`] read it.
struct Opened {
    resolved: Resolved,
    access: ProjectAccess,
    /// Who the key acts as, when Test & Sync asked.
    account: Option<Account>,
    /// Whose issues the project trusts, as its page chose.
    trust: Trust,
    /// What the key can't do that limits what Bruk can do, one sentence each.
    notes: Vec<String>,
    /// Where the server and key came from ([`Resolved::sources`]).
    sources: String,
}

/// Logs how the checks went (`itsaplan.check.passed`, `itsaplan.check.failed`), for the server's
/// host and the project.
fn log_check(
    ctx: &ModuleContext,
    resolved: &Resolved,
    level: LogLevel,
    outcome: &str,
    details: &str,
) {
    ctx.log().log(
        level,
        LOG_TARGET,
        &format!(
            "itsaplan.check.{outcome} host={} project={} {details}",
            resolved.server.host(),
            resolved.project
        ),
    );
}

/// `err` after `notes`, what Test & Sync's checks found, keeping its kind.
fn with_notes(err: ModuleError, notes: &[String]) -> ModuleError {
    if notes.is_empty() {
        return err;
    }
    let notes = notes.join(" ");
    match err {
        ModuleError::InvalidInput { message } => {
            ModuleError::invalid_input(format!("{notes} {message}"))
        }
        ModuleError::Other { message } => ModuleError::other(format!("{notes} {message}")),
        other => other,
    }
}

/// `err` followed by `sources`, for an error people can act on.
fn explained(err: ModuleError, sources: &str) -> ModuleError {
    match err {
        ModuleError::InvalidInput { message } => {
            ModuleError::invalid_input(format!("{} {sources}", sentence(&message)))
        }
        ModuleError::Other { message } => {
            ModuleError::other(format!("{} {sources}", sentence(&message)))
        }
        other => other,
    }
}

/// `days` for people (`"7 days"`).
fn days(days: u64) -> String {
    match days {
        0 => "0 days, so none".to_owned(),
        1 => "1 day".to_owned(),
        _ => format!("{days} days"),
    }
}

/// The Trusted authors section of a project's page: whose issues count as trusted, for Bruk's
/// switch below it.
fn trusted_authors_section() -> SettingsSection {
    let members = Field::new(settings::TRUST_MEMBERS, "Project members", FieldKind::Bool)
        .with_description("People It's a Plan lists among the project's members.")
        .with_default(json!(true));
    let roles = Field::new(settings::TRUST_ROLES, "Only these roles", FieldKind::StringList)
        .with_description(
            "Trusts only members with one of these roles, one per line: owner, member, or a custom role's name. Empty trusts every member. Reading their roles takes an API key whose owner has members_manage.read in the project.",
        )
        .with_visible_when(FieldCondition::equals(settings::TRUST_MEMBERS, true));
    let agents = Field::new(settings::TRUST_AGENTS, "AI agents", FieldKind::Bool)
        .with_description("Issues one of the project's AI agents created.")
        .with_default(json!(false));
    let synced = Field::new(
        settings::TRUST_SYNCED,
        "Issues synced from a repository",
        FieldKind::Bool,
    )
    .with_description(
        "Issues It's a Plan synced from GitHub, GitLab, Gitea, Forgejo or Bitbucket, whoever opened them there.",
    )
    .with_default(json!(false));
    SettingsSection::new("trusted_authors", "Trusted authors")
        .with_description(
            "Whose issues count as trusted, for Only queue issues from trusted authors below. An issue is trusted when any choice that's on covers it.",
        )
        .with_item(members)
        .with_item(roles)
        .with_item(agents)
        .with_item(synced)
}

impl IssueSourceProvider for ItsAPlanIssues {
    fn descriptor(&self) -> IssueSourceDescriptor {
        IssueSourceDescriptor::new(IssueSourceId::from_static(SOURCE_ID), "It's a Plan", "IP")
            .with_description("Issues from one It's a Plan project")
            .with_trusted_authors(TRUSTED_AUTHORS)
            .with_trusted_authors_description(TRUSTED_AUTHORS_NOTE)
    }

    fn filter_qualifiers(&self) -> Vec<IssueFilterQualifier> {
        filters::filter_qualifiers()
    }

    /// The project, and the server, key and completed window the pane's would otherwise give,
    /// none with a default: Bruk fills a project's values in from the defaults, which would hide
    /// the pane's. Each says what leaving it blank gives, from what the pane has saved now. Then
    /// whose issues are trusted, which only a project sets, so those have their defaults.
    fn settings_schema(
        &self,
        ctx: &ModuleContext,
        _project: &IssueProject,
    ) -> Result<SettingsSchema, ModuleError> {
        let pane = config::pane_values(ctx).unwrap_or_default();
        let project = Field::new(
            settings::PROJECT,
            "Project",
            FieldKind::Text {
                placeholder: Some("team.KEY".to_owned()),
                multiline: false,
            },
        )
        .with_description(
            "The It's a Plan project whose issues become work, by its ref: acme.MKT, or <team id>.MKT while the team has no slug. Its key alone (MKT) works while only one of the key owner's teams has a project with that key.",
        )
        .with_required(true);

        let pane_server = config::text(&pane, settings::SERVER);
        let server = Field::new(
            settings::SERVER,
            "Server",
            FieldKind::Text {
                placeholder: Some(pane_server.unwrap_or("https://plan.example.com").to_owned()),
                multiline: false,
            },
        )
        .with_description(match pane_server {
            Some(server) => format!("Blank uses {server}, from {PANE}."),
            None => format!(
                "The address of your It's a Plan. One is needed, here or under {PANE}, which has none yet."
            ),
        });

        let pane_key = config::text(&pane, settings::API_KEY).is_some();
        let api_key = Field::new(
            settings::API_KEY,
            "API key",
            FieldKind::SecretPicker {
                placeholder: Some(
                    if pane_key {
                        "Blank uses the key from Settings › Modules"
                    } else {
                        "Choose an It's a Plan key"
                    }
                    .to_owned(),
                ),
            },
        )
        .with_description(if pane_key {
            format!("Blank uses the key picked under {PANE}. {API_KEY_HELP}")
        } else {
            format!(
                "One is needed, here or under {PANE}, which has none picked yet. {API_KEY_HELP}"
            )
        });

        let pane_days = config::completed_days(&pane)
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(u64::from(DEFAULT_COMPLETED_DAYS));
        let completed_days = Field::new(
            settings::COMPLETED_DAYS,
            "Show completed issues for",
            FieldKind::integer(Some(0), Some(i64::from(MAX_COMPLETED_DAYS))),
        )
        .with_description(format!(
            "How many days an issue completed in It's a Plan stays in the Work Queue, shown as done, where 0 shows none. Blank uses {}, from {PANE}.",
            days(pane_days)
        ));

        Ok(SettingsSchema::new()
            .with_section(
                SettingsSection::new("project", "It's a Plan")
                    .with_item(project)
                    .with_item(server)
                    .with_item(api_key)
                    .with_item(completed_days),
            )
            .with_section(trusted_authors_section()))
    }

    fn validate_settings(
        &self,
        _ctx: &ModuleContext,
        project: &IssueProject,
    ) -> Result<Vec<FieldProblem>, ModuleError> {
        let values: &SettingsMap = &project.settings;
        let mut problems = Vec::new();
        if let Some(raw) = config::text(values, settings::PROJECT)
            && let Err(problem) = check_project_ref(raw)
        {
            problems.push(FieldProblem::new(settings::PROJECT, problem));
        }
        problems.extend(
            config::check_shared(values)
                .into_iter()
                .map(|(field, problem)| FieldProblem::new(field, problem)),
        );
        Ok(problems)
    }

    fn test_and_sync(
        &self,
        ctx: &ModuleContext,
        project: &IssueProject,
        filters: &[IssueFilterClause],
        cancel: &CancelToken,
    ) -> Result<IssueList, ModuleError> {
        // The project read by the checks is the one the sync lists from.
        let opened = self.open(ctx, project, true, cancel)?;
        self.sync(ctx, &opened, filters, cancel)
            .map_err(|err| with_notes(err, &opened.notes))
    }

    fn list_issues(
        &self,
        ctx: &ModuleContext,
        project: &IssueProject,
        filters: &[IssueFilterClause],
        cancel: &CancelToken,
    ) -> Result<IssueList, ModuleError> {
        let opened = self.open(ctx, project, false, cancel)?;
        self.sync(ctx, &opened, filters, cancel)
    }

    /// Posts `body` with every `@handle` in it broken, so it mentions no one, and cut to what It's a
    /// Plan takes (`Comment::new`).
    fn comment_on_issue(
        &self,
        ctx: &ModuleContext,
        project: &IssueProject,
        issue: u32,
        body: &str,
        cancel: &CancelToken,
    ) -> Result<(), ModuleError> {
        let comment = Comment::new(body)?;
        self.change(ctx, project, cancel, |changes| {
            changes.comment(issue, &comment)
        })
    }

    fn update_labels(
        &self,
        ctx: &ModuleContext,
        project: &IssueProject,
        issue: u32,
        add: &[String],
        remove: &[String],
        cancel: &CancelToken,
    ) -> Result<(), ModuleError> {
        let Some(change) = LabelChange::new(add, remove) else {
            return Ok(());
        };
        self.change(ctx, project, cancel, |changes| {
            changes.update_labels(issue, &change)
        })
    }

    /// Moves the issue to a column by state type (`started`), by name (`In Review`), or by GitHub's
    /// `open`, `closed` and `not_planned` (`Target::find`).
    fn set_status(
        &self,
        ctx: &ModuleContext,
        project: &IssueProject,
        issue: u32,
        status: &str,
        cancel: &CancelToken,
    ) -> Result<(), ModuleError> {
        self.change(ctx, project, cancel, |changes| {
            changes.set_status(issue, status)
        })
    }
}
