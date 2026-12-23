//! One account per provider for the entire run. An explicit reference survives removal:
//! only the absence of a preference permits inheritance.
mod reassign;
pub use reassign::{
    AccountChangeOffer, account_change_offers, confirm_account_change, held_account_action,
};
use std::collections::BTreeMap;

use factory_config::{AppPreferences, ProjectSettings};
use factory_types::{AgentProviderId, ProviderLabel, default_provider};
use factory_workflows::{
    BrukCatalog, StepAgentDefaults, WorkflowDef, agent_steps, definite_agent_steps_from_start,
};

use crate::agent_pages::{AgentModuleReach, agent_module_reach};
use crate::chats::access::{ChatLock, FrozenChat};
use crate::state::{Core, core};
use crate::workflows_overview::workflows;

pub type AccountChoices = BTreeMap<AgentProviderId, String>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AccountRow {
    pub provider: AgentProviderId,
    pub conditional: bool,
    pub id: Option<String>,
    pub name: String,
    pub source: &'static str,
    pub problem: Option<String>,
    pub warning: Option<String>,
    /// Approved alternatives, including ones that need sign-in.
    pub options: Vec<(String, String)>,
}

pub(crate) fn selection(
    prefs: &AppPreferences,
    settings: Option<&ProjectSettings>,
    provider: &AgentProviderId,
    manual: Option<&str>,
    intake: Option<&str>,
) -> (Option<String>, &'static str) {
    let project = settings.and_then(|s| s.account_defaults.get(provider));
    for (id, source) in [
        (manual, "Manual"),
        (intake, "Intake"),
        (project.map(String::as_str), "Project"),
        (prefs.default_agent_account_id(provider), "Provider"),
    ] {
        if let Some(id) = id {
            return (Some(id.to_owned()), source);
        }
    }
    (None, "Provider")
}

/// Every blocking account and what repairs it, so people can fix them in one pass.
pub(crate) fn problems(rows: &[AccountRow]) -> Option<String> {
    let problems: Vec<_> = rows
        .iter()
        .filter_map(|row| row.problem.as_deref())
        .collect();
    (!problems.is_empty()).then(|| problems.join(" "))
}

/// Reasons that block the choice itself, including on an optional path. Live checks
/// for a particular step's model or sign-in can wait until the branch is taken.
/// Automatic work needs a sign-in a check confirmed, whoever manages the login.
pub(crate) fn policy_problem(
    prefs: &AppPreferences,
    settings: Option<&ProjectSettings>,
    provider: &AgentProviderId,
    id: &str,
    automatic: bool,
) -> Option<String> {
    let Some(account) = prefs.agent_account(id).filter(|a| &a.provider == provider) else {
        return Some(format!(
            "{} account unavailable. Choose an account in Settings › Providers or change the selection.",
            provider.label()
        ));
    };
    let name = format!("{} · {}", provider.label(), account.display_name);
    if settings.is_some_and(|s| !s.account_allowed(provider, id)) {
        return Some(format!(
            "{name} isn't approved. Review Project Settings › Providers."
        ));
    }
    if automatic && prefs.agent_modules.sign_in_unconfirmed(id) {
        return Some(format!(
            "Bruk hasn't confirmed that {name} is signed in. Choose Check Again in Settings › Providers. If the sign-in stays unknown, send a chat message with this account and check again."
        ));
    }
    None
}

impl Core {
    pub(crate) fn workflow_accounts(
        &self,
        settings: Option<&ProjectSettings>,
        catalog: &BrukCatalog,
        workflow: &WorkflowDef,
        manual: &AccountChoices,
        intake: Option<&AccountChoices>,
        automatic: bool,
    ) -> Vec<AccountRow> {
        let default = settings.map_or_else(default_provider, |s| s.default_provider.clone());
        let defaults = StepAgentDefaults {
            catalog,
            default_provider: &default,
            model_override: settings.map(|s| s.model_override.as_str()),
        };
        let required = definite_agent_steps_from_start(workflow, defaults);
        let mut rows = BTreeMap::new();
        for step in agent_steps(workflow, defaults) {
            let provider = &step.agent.provider;
            let mandatory = required.iter().any(|s| s.agent == step.agent);
            let row = rows.entry(provider.clone()).or_insert_with(|| {
                let (id, source) = selection(
                    &self.preferences,
                    settings,
                    provider,
                    manual.get(provider).map(String::as_str),
                    intake.and_then(|m| m.get(provider)).map(String::as_str),
                );
                let selected = id
                    .as_deref()
                    .and_then(|id| self.preferences.agent_account(id))
                    .filter(|a| &a.provider == provider);
                let options = self
                    .preferences
                    .agent_accounts()
                    .into_iter()
                    .filter(|a| {
                        &a.provider == provider
                            && settings.is_none_or(|s| s.account_allowed(provider, &a.id))
                    })
                    .map(|a| (a.id.clone(), a.display_name.clone()))
                    .collect();
                let problem = id.as_deref().and_then(|id| {
                    policy_problem(&self.preferences, settings, provider, id, automatic)
                });
                AccountRow {
                    provider: provider.clone(),
                    conditional: true,
                    name: selected.map_or_else(
                        || {
                            if id.is_some() {
                                "Unavailable".into()
                            } else {
                                "Not configured".into()
                            }
                        },
                        |a| a.display_name.clone(),
                    ),
                    id,
                    source,
                    problem,
                    warning: None,
                    options,
                }
            });
            row.conditional &= !mandatory;
            if row.problem.is_some() {
                continue;
            }
            if automatic && matches!(agent_module_reach(provider), AgentModuleReach::Unknown) {
                row.problem = Some(format!(
                    "Waiting for {} to start and check its login.",
                    provider.label()
                ));
                continue;
            }
            let mut blocking = mandatory || automatic;
            let cause = match row.id.as_deref() {
                None => Some(format!("Add {} in Settings › Providers.", provider.label())),
                Some(id) => self
                    .account_lock(provider, id, step.agent.model.as_deref(), true)
                    .map(|lock| {
                        if matches!(
                            lock,
                            ChatLock::Frozen(
                                FrozenChat::ModelGone { .. } | FrozenChat::ModelUnverified { .. }
                            )
                        ) {
                            blocking = mandatory;
                        }
                        let fix = if automatic && !lock.is_frozen() {
                            " Repair it in Settings › Providers."
                        } else {
                            ""
                        };
                        format!(
                            "{} · {} — {}.{fix}",
                            provider.label(),
                            row.name,
                            lock.explained_cause()
                        )
                    }),
            };
            if blocking {
                row.problem = cause;
            } else if row.warning.is_none() {
                row.warning = cause;
            }
        }
        rows.into_values().collect()
    }
}

/// Used by the editor with the unsaved project and intake, and by manual start review.
pub fn workflow_accounts(
    settings: &ProjectSettings,
    workflow_id_or_name: &str,
    manual: &AccountChoices,
    intake: Option<&AccountChoices>,
    automatic: bool,
) -> Vec<AccountRow> {
    core()
        .with(|core| {
            workflows().with(|workflows| {
                let catalog = workflows.catalogs.get(&settings.project_name)?;
                let workflow = catalog.resolve_workflow_by_id_or_name(workflow_id_or_name)?;
                Some(core.workflow_accounts(
                    Some(settings),
                    catalog,
                    workflow,
                    manual,
                    intake,
                    automatic,
                ))
            })
        })
        .unwrap_or_default()
}

/// References are intentionally retained on removal. A later account with the same
/// nickname must never acquire a project, a conversation or unfinished work.
pub fn account_usage(id: &str) -> Vec<String> {
    use crate::{
        chats::chats,
        project_settings::project_settings,
        runs::{hold::held_runs, registry::runner_registry},
    };
    let mut usage = Vec::new();
    core().with(|core| {
        if let Some(account) = core.preferences.agent_account(id)
            && core.preferences.default_agent_account_id(&account.provider) == Some(id)
        {
            usage.push(format!("{} default", account.provider.label()));
        }
        if let Ok(reg) = runner_registry().lock() {
            for run in reg
                .active_runs
                .values()
                .filter(|r| r.record.started_in(core.db.as_ref()))
            {
                if run
                    .access
                    .accounts()
                    .is_some_and(|a| a.choices().values().any(|v| v == id))
                {
                    usage.push(format!(
                        "{} · Run #{}",
                        run.record.project_name, run.record.run_number
                    ));
                }
            }
        }
    });
    project_settings().with(|state| {
        for (name, project) in &state.project_settings {
            if project.account_defaults.values().any(|v| v == id) {
                usage.push(format!("{name} · Project default"));
            }
            if project.approved_accounts.values().any(|v| v.contains(id)) {
                usage.push(format!("{name} · Approved accounts"));
            }
            for intake in project
                .intakes
                .iter()
                .filter(|i| i.accounts.values().any(|v| v == id))
            {
                usage.push(format!("{name} · Intake {}", intake.name));
            }
        }
    });
    held_runs().with(|held| {
        for run in held
            .runs
            .values()
            .chain(held.failed.values())
            .map(|r| &r.saved)
            .chain(held.interrupted.values().map(|r| &r.saved))
        {
            if run
                .view
                .accounts
                .as_ref()
                .is_some_and(|a| a.choices().values().any(|v| v == id))
            {
                usage.push(format!("{} · Run #{}", run.project_name, run.run_number));
            }
        }
    });
    chats().with(|chats| {
        for chat in chats.chat_sessions.values() {
            if chat.pinned_account() == id {
                usage.push(format!("{} · Chat {}", chat.project_name, chat.title));
            }
        }
    });
    usage
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn automatic_work_needs_a_confirmed_sign_in_whoever_manages_the_login() {
        use factory_config::AgentModuleCheck;
        let provider = default_provider();
        let mut prefs = AppPreferences::empty();
        let personal = prefs
            .add_named_agent_account(&provider, "Personal")
            .unwrap();
        let work = prefs.add_named_agent_account(&provider, "Work").unwrap();
        let ready = AgentModuleCheck::Ready {
            version: "1".into(),
            account: None,
            plan: None,
        };
        prefs.agent_modules.record_check(&personal, ready.clone());
        for ownership in ["managed", "linked", "shared", "unknown"] {
            let mut saved = serde_json::to_value(&prefs).unwrap();
            saved["agents"][1]["login_ownership"] = ownership.into();
            let mut prefs: AppPreferences = serde_json::from_value(saved).unwrap();
            let problem = |prefs: &AppPreferences, automatic| {
                policy_problem(prefs, None, &provider, &work, automatic)
            };
            // Another account being ready never stands in for the selected one.
            assert!(policy_problem(&prefs, None, &provider, &personal, true).is_none());
            assert!(problem(&prefs, true).unwrap().contains("Work"));
            for unconfirmed in [
                AgentModuleCheck::SignInUnknown {
                    version: "1".into(),
                },
                AgentModuleCheck::CheckFailed {
                    message: "offline".into(),
                },
            ] {
                prefs.agent_modules.record_check(&work, unconfirmed);
                assert!(problem(&prefs, true).unwrap().contains("hasn't confirmed"));
                assert!(problem(&prefs, false).is_none());
            }
            prefs.agent_modules.record_check(&work, ready.clone());
            assert!(problem(&prefs, true).is_none(), "{ownership}");
            assert!(
                policy_problem(
                    &prefs,
                    None,
                    &AgentProviderId::from_static("codex"),
                    &work,
                    false
                )
                .is_some()
            );
        }
    }

    #[test]
    fn inheritance_stops_at_the_first_reference_even_after_removal() {
        let provider = default_provider();
        let mut prefs = AppPreferences::empty();
        let home = prefs
            .add_named_agent_account(&provider, "Personal")
            .unwrap();
        let work = prefs.add_named_agent_account(&provider, "Work").unwrap();
        let mut settings = ProjectSettings::empty("Test", "/test", "main");
        let choose = |prefs: &AppPreferences, settings: &ProjectSettings, manual, intake| {
            selection(prefs, Some(settings), &provider, manual, intake)
        };
        assert_eq!(
            choose(&prefs, &settings, None, None),
            (Some(home.clone()), "Provider")
        );
        settings
            .account_defaults
            .insert(provider.clone(), work.clone());
        assert_eq!(
            choose(&prefs, &settings, None, None),
            (Some(work.clone()), "Project")
        );
        assert_eq!(
            choose(&prefs, &settings, None, Some(&home)),
            (Some(home.clone()), "Intake")
        );
        assert_eq!(
            choose(&prefs, &settings, Some(&work), Some(&home)),
            (Some(work.clone()), "Manual")
        );
        settings
            .approved_accounts
            .insert(provider.clone(), [home.clone()].into());
        assert!(
            policy_problem(&prefs, Some(&settings), &provider, &work, false)
                .unwrap()
                .contains("approved")
        );
        assert!(policy_problem(&prefs, Some(&settings), &provider, &home, false).is_none());
        assert!(policy_problem(&prefs, Some(&settings), &provider, &home, true).is_some());
        prefs.remove_agent_account_by_id(&work).unwrap();
        prefs.add_named_agent_account(&provider, "Work").unwrap();
        assert_eq!(
            choose(&prefs, &settings, None, None),
            (Some(work.clone()), "Project")
        );
        assert!(
            policy_problem(&prefs, Some(&settings), &provider, &work, false)
                .unwrap()
                .contains("unavailable")
        );
    }
}
