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

    /// A nickname may have been reused since the run started. Make a
    /// different login with that same nickname distinguishable without
    /// putting its local identifier on screen.
    fn label(&self, provider: &AgentProviderId, account: &RunAccount) -> String {
        let mut same_name = Vec::new();
        for candidate in self.original.get(provider).into_iter().chain(
            self.changes
                .iter()
                .filter(|c| &c.provider == provider)
                .map(|c| &c.replacement),
        ) {
            if candidate.name.to_lowercase() == account.name.to_lowercase()
                && !same_name.contains(&candidate.id.as_str())
            {
                same_name.push(candidate.id.as_str());
            }
        }
        let name = format!("{} · {}", provider.label(), account.name);
        match same_name.iter().position(|id| *id == account.id) {
            Some(n) if same_name.len() > 1 => format!("{name} ({})", n + 1),
            _ => name,
        }
    }

    fn configured(&self) -> String {
        self.agents
            .iter()
            .map(|step| &step.provider)
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .map(|p| {
                self.original
                    .get(p)
                    .map_or_else(|| format!("{} · Unknown", p.label()), |a| self.label(p, a))
            })
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// Kept locally in the Runs list so paging never loads transcripts.
    pub fn summary(&self) -> Option<String> {
        if self.agents.is_empty() {
            return None;
        }
        if self.dispatches.is_empty() {
            return Some(format!("Configured · {}", self.configured()));
        }
        let mut seen = std::collections::BTreeSet::new();
        let used = self
            .dispatches
            .iter()
            .filter(|d| seen.insert((&d.provider, &d.account.id)))
            .map(|d| self.label(&d.provider, &d.account))
            .collect::<Vec<_>>()
            .join(", ");
        Some(format!("Used · {used}"))
    }

    pub fn history(&self) -> Option<String> {
        let summary = self.summary()?;
        let mut lines = vec![format!("Configured · {}", self.configured())];
        let mut prior = self.original.clone();
        for change in &self.changes {
            let provider = &change.provider;
            let before = prior.get(provider).map_or_else(
                || format!("{} · Unknown", provider.label()),
                |a| self.label(provider, a),
            );
            let when = change
                .after_dispatches
                .checked_sub(1)
                .and_then(|i| self.dispatches.get(i))
                .map_or_else(
                    || "Before the first dispatch".to_owned(),
                    |d| {
                        format!(
                            "After dispatch {} (step {})",
                            change.after_dispatches,
                            d.row + 1
                        )
                    },
                );
            lines.push(format!(
                "{when} · {before} → {}",
                self.label(provider, &change.replacement)
            ));
            prior.insert(provider.clone(), change.replacement.clone());
        }
        lines.push(if self.dispatches.is_empty() {
            "Used · None yet".to_owned()
        } else {
            summary
        });
        Some(lines.join("\n"))
    }

    /// A question and answer may dispatch the same attempt twice.
    pub fn step_history(&self, row: usize) -> Option<String> {
        let mut seen = std::collections::BTreeSet::new();
        let attempts = self
            .dispatches
            .iter()
            .filter(|d| d.row == row && seen.insert((&d.attempt, &d.account.id)))
            .map(|d| self.label(&d.provider, &d.account))
            .collect::<Vec<_>>();
        (!attempts.is_empty()).then(|| attempts.join(" → "))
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
        let codex = AgentProviderId::from_static("codex");
        restored.agents.push(StepAgent {
            provider: codex.clone(),
            model: None,
        });
        restored.original.insert(
            codex.clone(),
            RunAccount {
                id: "codex".into(),
                name: "Work".into(),
            },
        );
        let history = restored.history().unwrap();
        assert!(history.contains("Configured · Claude · Personal, Codex · Work"));
        assert!(history.contains("After dispatch 1 (step 4) · Claude · Personal → Claude · Work"));
        assert!(history.ends_with("Used · Claude · Personal, Claude · Work"));
        assert_eq!(restored.step_history(2), None);
        assert!(!history.contains(&work.id));
        restored.dispatched(4, "third", &codex).unwrap();
        restored
            .reassign(
                provider.clone(),
                RunAccount {
                    id: "claude:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".into(),
                    name: "Work".into(),
                },
            )
            .unwrap();
        restored.dispatched(3, "fourth", &provider).unwrap();
        assert_eq!(
            restored.step_history(3).as_deref(),
            Some("Claude · Personal → Claude · Work (1) → Claude · Work (2)")
        );
        assert_eq!(restored.step_history(4).as_deref(), Some("Codex · Work"));
    }
}
