//! Local launch choices. These never enter the chart's data, template inputs or trace.
use std::collections::BTreeMap;

use factory_types::{AgentProviderId, ProviderLabel};
use serde::{Deserialize, Serialize};

use crate::run_hold::StepAgent;

/// A nickname is a historical label only. Never resolve an id by name.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunAccount {
    pub id: String,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountChange {
    pub provider: AgentProviderId,
    pub replacement: RunAccount,
    /// Index into the dispatch log, independent of row reuse on retry.
    pub after_dispatches: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountDispatch {
    pub row: usize,
    pub attempt: String,
    pub provider: AgentProviderId,
    pub account: RunAccount,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunAccounts {
    pub automatic: bool,
    pub default_provider: AgentProviderId,
    pub model_override: Option<String>,
    /// Bind agent references too. They can be edited between a hold and a restart.
    pub agent_defaults: BTreeMap<String, StepAgent>,
    /// Includes conditional steps in frozen composites, even after the originals change.
    pub agents: Vec<StepAgent>,
    pub original: BTreeMap<AgentProviderId, RunAccount>,
    pub changes: Vec<AccountChange>,
    pub dispatches: Vec<AccountDispatch>,
}

impl RunAccounts {
    pub fn selected(&self, provider: &AgentProviderId) -> Option<&RunAccount> {
        self.changes
            .iter()
            .rev()
            .find(|c| &c.provider == provider)
            .map(|c| &c.replacement)
            .or_else(|| self.original.get(provider))
    }

    pub fn choices(&self) -> BTreeMap<AgentProviderId, String> {
        self.agents
            .iter()
            .filter_map(|step| {
                self.selected(&step.provider)
                    .map(|account| (step.provider.clone(), account.id.clone()))
            })
            .collect()
    }

    pub fn reassign(
        &mut self,
        provider: AgentProviderId,
        replacement: RunAccount,
    ) -> Result<(), String> {
        if !self.agents.iter().any(|step| step.provider == provider)
            || self
                .selected(&provider)
                .is_some_and(|old| old.id == replacement.id)
        {
            return Err("Choose a different account for a provider used by this run.".into());
        }
        self.changes.push(AccountChange {
            provider,
            replacement,
            after_dispatches: self.dispatches.len(),
        });
        Ok(())
    }

    pub fn dispatched(
        &mut self,
        row: usize,
        attempt: &str,
        provider: &AgentProviderId,
    ) -> Result<(), String> {
        let account = self
            .selected(provider)
            .ok_or_else(|| {
                format!(
                    "Choose an account for {} before continuing.",
                    provider.label()
                )
            })?
            .clone();
        self.dispatches.push(AccountDispatch {
            row,
            attempt: attempt.to_owned(),
            provider: provider.clone(),
            account,
        });
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn retry_keeps_both_accounts_in_order_across_a_restart() {
        let provider = factory_types::default_provider();
        let personal = RunAccount {
            id: "claude".into(),
            name: "Personal".into(),
        };
        let work = RunAccount {
            id: "claude:00000000000000000000000000000001".into(),
            name: "Work".into(),
        };
        let mut accounts = RunAccounts {
            automatic: true,
            default_provider: provider.clone(),
            model_override: None,
            agent_defaults: BTreeMap::new(),
            agents: vec![StepAgent {
                provider: provider.clone(),
                model: None,
            }],
            original: [(provider.clone(), personal.clone())].into(),
            changes: vec![],
            dispatches: vec![],
        };
        accounts
            .agent_defaults
            .insert("reviewer".into(), accounts.agents[0].clone());
        accounts.dispatched(3, "first", &provider).unwrap();
        accounts.reassign(provider.clone(), work.clone()).unwrap();
        let mut restored: RunAccounts =
            serde_json::from_str(&serde_json::to_string(&accounts).unwrap()).unwrap();
        let mut catalog = crate::BrukCatalog::builtin_only();
        catalog.bind_run_agents(&restored);
        let reviewer = catalog.resolve_agent("reviewer").unwrap();
        assert_eq!(reviewer.provider, Some(provider.clone()));
        assert_eq!(reviewer.model, None);
        restored.dispatched(3, "second", &provider).unwrap();
        assert_eq!(restored.original[&provider], personal);
        assert_eq!(restored.changes[0].after_dispatches, 1);
        assert_eq!(restored.dispatches[0].account, personal);
        assert_eq!(restored.dispatches[1].account, work);
    }
}
