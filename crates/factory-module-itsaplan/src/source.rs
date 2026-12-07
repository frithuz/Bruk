//! The It's a Plan issue source: one project's issues, with its settings under Project Settings ›
//! Issues & intake.

use std::sync::Arc;

use factory_module_api::{
    CancelToken, IssueSourceId, ModuleContext, ModuleError,
    issues::{
        IssueFilterClause, IssueList, IssueProject, IssueSourceDescriptor, IssueSourceProvider,
    },
    services::LogLevel,
    settings::{Field, FieldKind, FieldProblem, SettingsMap, SettingsSchema, SettingsSection},
};

use crate::{
    AGENT_WORKING_LABEL, DEFAULT_COMPLETED_DAYS, LOG_TARGET, MAX_COMPLETED_DAYS, SOURCE_ID,
    api::{self, ApiError, Client, Pause, capitalized, sentence},
    check,
    config::{self, Resolved, check_project_ref},
    pane::API_KEY_HELP,
    settings,
};

/// Where the pane is, as a project's page names it.
const PANE: &str = "Settings › Modules › It's a Plan";

/// It's a Plan: one project's issues.
pub struct ItsAPlanIssues {
    pause: Arc<Pause>,
}

impl ItsAPlanIssues {
    pub fn new() -> Self {
        Self::with_pause(Arc::new(api::wait_out))
    }

    pub(crate) fn with_pause(pause: Arc<Pause>) -> Self {
        Self { pause }
    }

    /// *Test & Sync*'s checks before it lists: that the server is It's a Plan and accepts the key,
    /// that the key can read and change the project's work items, and whether it can create the
    /// working label there. Every error, and what the checks found that will limit what Bruk can
    /// do, says where the server and key came from.
    fn check_connection(
        &self,
        ctx: &ModuleContext,
        project: &IssueProject,
        cancel: &CancelToken,
    ) -> Result<Checked, ModuleError> {
        let resolved = config::resolve(ctx, project)?;
        let client = Client::new(ctx, &resolved.server, &resolved.key, self.pause.as_ref())
            .for_project(&resolved.project);
        let sources = resolved.sources();
        let fail = |err: ModuleError| {
            if !err.is_cancelled() {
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

        check::account(&client, cancel).map_err(from_api)?;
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
        let mut notes = Vec::new();
        if !access.can_create_labels && !access.has_working_label {
            notes.push(format!(
                "This API key can't create labels in {}, so the {AGENT_WORKING_LABEL} label works only once the project has it.",
                access.project
            ));
        }
        log_check(
            ctx,
            &resolved,
            LogLevel::Info,
            "passed",
            &format!(
                "server_from={} key_from={} completed_days={} completed_days_from={} notes={}",
                resolved.server_from.name(),
                resolved.key_from.name(),
                resolved.completed_days,
                resolved
                    .completed_days_from
                    .map_or("default", |from| from.name()),
                notes.len()
            ),
        );
        Ok(Checked { notes, sources })
    }
}

impl Default for ItsAPlanIssues {
    fn default() -> Self {
        Self::new()
    }
}

/// What *Test & Sync*'s checks found that doesn't stop it.
struct Checked {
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

impl IssueSourceProvider for ItsAPlanIssues {
    fn descriptor(&self) -> IssueSourceDescriptor {
        IssueSourceDescriptor::new(IssueSourceId::from_static(SOURCE_ID), "It's a Plan", "IP")
            .with_description("Issues from one It's a Plan project")
    }

    /// The project, and the server, key and completed window the pane's would otherwise give,
    /// none with a default: Bruk fills a project's values in from the defaults, which would hide
    /// the pane's. Each says what leaving it blank gives, from what the pane has saved now.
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

        Ok(SettingsSchema::new().with_section(
            SettingsSection::new("project", "It's a Plan")
                .with_item(project)
                .with_item(server)
                .with_item(api_key)
                .with_item(completed_days),
        ))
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
        let checked = self.check_connection(ctx, project, cancel)?;
        match self.list_issues(ctx, project, filters, cancel) {
            Ok(list) => Ok(list),
            Err(err) if checked.notes.is_empty() || err.is_cancelled() => Err(err),
            // Until listing works, its error is how Test & Sync ends, so it carries what the
            // checks found too.
            Err(err) => Err(ModuleError::other(format!(
                "{} {} {}",
                checked.notes.join(" "),
                checked.sources,
                sentence(&capitalized(&err.to_string()))
            ))),
        }
    }

    fn list_issues(
        &self,
        _ctx: &ModuleContext,
        _project: &IssueProject,
        _filters: &[IssueFilterClause],
        _cancel: &CancelToken,
    ) -> Result<IssueList, ModuleError> {
        Err(ModuleError::unsupported("syncing issues from It's a Plan"))
    }

    fn comment_on_issue(
        &self,
        _ctx: &ModuleContext,
        _project: &IssueProject,
        _issue: u32,
        _body: &str,
        _cancel: &CancelToken,
    ) -> Result<(), ModuleError> {
        Err(ModuleError::unsupported("commenting on It's a Plan issues"))
    }

    fn update_labels(
        &self,
        _ctx: &ModuleContext,
        _project: &IssueProject,
        _issue: u32,
        _add: &[String],
        _remove: &[String],
        _cancel: &CancelToken,
    ) -> Result<(), ModuleError> {
        Err(ModuleError::unsupported(
            "changing It's a Plan issues' labels",
        ))
    }
}
