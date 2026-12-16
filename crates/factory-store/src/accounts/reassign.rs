//! Confirm against the current project policy and persist before offering Resume.
//! The run remains held so an unrelated review or checkout cannot be bypassed.
use factory_types::{AgentProviderId, ProviderLabel};
use factory_workflows::{RunStepStatus, run_accounts::RunAccount};

use super::policy_problem;
use crate::{
    host::{chart_registry, module_host_slot},
    inbox::{inbox, setup::close_notifications},
    project_settings::project_settings,
    runs::{
        hold::{HeldRun, held_runs},
        registry::runner_registry,
        view::run_views,
    },
    state::core,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AccountChangeOffer {
    pub label: String,
    pub description: String,
    pub blocked: Option<String>,
    run_id: String,
    provider: AgentProviderId,
    previous: Option<String>,
    replacement: RunAccount,
    change_count: usize,
}

fn offers(run: &HeldRun) -> Vec<AccountChangeOffer> {
    let Some(accounts) = &run.saved.view.accounts else {
        return Vec::new();
    };
    core().with(|core| {
        project_settings().with(|state| {
            let Some(settings) = state.project_settings.get(&run.saved.project_name) else {
                return Vec::new();
            };
            offers_for(core, settings, run, accounts)
        })
    })
}

fn offers_for(
    core: &crate::state::Core,
    settings: &factory_config::ProjectSettings,
    run: &HeldRun,
    accounts: &factory_workflows::run_accounts::RunAccounts,
) -> Vec<AccountChangeOffer> {
    let providers: std::collections::BTreeSet<_> =
        accounts.agents.iter().map(|s| &s.provider).collect();
    let mut result = Vec::new();
    for provider in providers {
        let old = accounts.selected(provider);
        let id = old.map_or("", |a| a.id.as_str());
        let applicable: Vec<_> = run
            .record
            .ahead
            .iter()
            .filter(|s| &s.agent.provider == provider)
            .collect();
        let models: Vec<_> = if applicable.is_empty() {
            accounts
                .agents
                .iter()
                .filter(|s| &s.provider == provider)
                .collect()
        } else {
            applicable.iter().map(|step| &step.agent).collect()
        };
        let problem = |id: &str| {
            policy_problem(
                &core.preferences,
                Some(settings),
                provider,
                id,
                accounts.automatic,
            )
            .or_else(|| {
                models.iter().find_map(|agent| {
                    core.account_lock(provider, id, agent.model.as_deref(), true)
                        .map(|lock| lock.explained_cause())
                })
            })
        };
        if problem(id).is_none() {
            continue;
        }
        let old_name = old.map_or("Unavailable", |a| &a.name);
        let remaining = if applicable.is_empty() {
            format!("all remaining {} steps", provider.label())
        } else {
            let titles = applicable
                .iter()
                .map(|s| s.title.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            format!("{titles} and any later {} steps", provider.label())
        };
        for account in core.preferences.agent_accounts().into_iter().filter(|a| {
            &a.provider == provider && a.id != id && settings.account_allowed(provider, &a.id)
        }) {
            let label = format!("Use {} · {}…", provider.label(), account.display_name);
            let mut description = format!(
                "Run #{} will use {} · {} instead of {} for {remaining}, including subagents.\n\nThis starts fresh sessions. Any pending conversation with this provider will restart its step without copying the private conversation or its replies. Finished work and other providers stay unchanged. Review the run before resuming.",
                run.saved.run_number,
                provider.label(),
                account.display_name,
                old_name
            );
            for agent in accounts
                .agents
                .iter()
                .filter(|a| &a.provider == provider && !models.contains(a))
            {
                if let Some(model) = &agent.model
                    && let Some(lock) = core.account_lock(provider, &account.id, Some(model), true)
                {
                    description.push_str(&format!(
                        "\n\nA later step using {model} may need attention. {}",
                        lock.explained_cause()
                    ));
                }
            }
            result.push(AccountChangeOffer {
                label,
                description,
                blocked: problem(&account.id),
                run_id: run.saved.id.clone(),
                provider: provider.clone(),
                previous: old.map(|a| a.id.clone()),
                replacement: RunAccount {
                    id: account.id.clone(),
                    name: account.display_name.clone(),
                },
                change_count: accounts.changes.len(),
            });
        }
    }
    result
}

pub fn account_change_offers(id: &str) -> Vec<AccountChangeOffer> {
    held_runs().with(|held| held.runs.get(id).map(offers).unwrap_or_default())
}

pub fn confirm_account_change(offer: &AccountChangeOffer) -> Result<(), String> {
    if crate::pause::blocked() {
        return Err(crate::pause::BLOCKED.into());
    }
    let id = &offer.run_id;
    let mut run = held_runs()
        .with_untracked(|held| held.runs.get(id).cloned())
        .ok_or("The run is no longer held.")?;
    if offer.blocked.is_some() || !offers(&run).contains(offer) {
        return Err("The account or its approval changed. Check the run and choose again.".into());
    }
    if runner_registry()
        .lock()
        .map_err(|_| "Run state unavailable")?
        .active_runs
        .contains_key(id)
    {
        return Err("Wait for the run to finish pausing.".into());
    }
    let registry = chart_registry(&module_host_slot())?;
    let database = core()
        .with_untracked(|c| c.db.clone())
        .ok_or("Run storage unavailable")?;
    let mut closed = Vec::new();
    {
        let db = database.lock().map_err(|_| "Run storage unavailable")?;
        let journal = db
            .workflow_journal(run.saved.project_id, id)
            .map_err(|e| e.to_string())?
            .ok_or("Missing run checkpoint")?;
        if journal.checkpoint().host().accounts != run.saved.view.accounts {
            return Err("The run's accounts changed. Reopen it before continuing.".into());
        }
        let next =
            journal.changing_account(&registry, &offer.provider, offer.replacement.clone())?;
        for (row, _, _) in journal.checkpoint().host().questions() {
            if !next.checkpoint().host().conversations.contains_key(&row) {
                closed.push(row);
                if let Some(step) = run.saved.view.steps.get_mut(row) {
                    step.status = RunStepStatus::Queued;
                    step.next_callout = None;
                }
            }
        }
        run.saved.view.accounts = next.checkpoint().host().accounts.clone();
        db.save_held_account_change(&run.saved, &run.record, &next)
            .map_err(|e| e.to_string())?;
    }
    if !closed.is_empty() {
        inbox().update(|inbox| {
            let ids = closed
                .into_iter()
                .flat_map(|row| inbox.close_questions(id, Some(row)))
                .collect();
            close_notifications(ids);
        });
    }
    let key = (
        run.saved.project_name.clone(),
        run.saved.workflow_name.clone(),
    );
    run_views()
        .update(|views| views.replace_shown_run(&key, run.saved.run_number, &run.saved.view));
    held_runs().update(|held| {
        held.runs.insert(id.clone(), run);
    });
    Ok(())
}

/// The provider default may have changed since the hold was filed.
pub fn held_account_action(run_id: &str, provider: &AgentProviderId, retry: bool) {
    let account = held_runs()
        .with_untracked(|held| {
            held.runs
                .get(run_id)?
                .saved
                .view
                .accounts
                .as_ref()?
                .selected(provider)
                .map(|a| a.id.clone())
        })
        .unwrap_or_else(|| provider.as_str().to_owned());
    if retry {
        crate::agent_pages::settle_kept_account_sign_out(&account);
    } else {
        crate::preferences::open_providers_preferences();
        crate::preferences::select_provider(account);
    }
}
