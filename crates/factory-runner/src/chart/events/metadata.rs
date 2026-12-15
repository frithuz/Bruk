//! The frozen chart closure and the request's launch catalog are the
//! sources of truth. Do not render prompts or run preflight for telemetry.
use super::*;
use factory_workflows::{
    events::{ConfiguredModel, MAX_ITEMS, Module, Repository, Revision, RunMetadata, Settings},
    registry::{Kind, sites},
    run_hold::preflight_agent,
};
use sha2::{Digest, Sha256};
use std::io::Read;

impl Logs {
    pub(in crate::chart) fn freeze(
        &self,
        frozen: &Frozen,
        request: &WorkflowRunRequest,
    ) -> Option<Box<WorkflowLogs>> {
        let t = &self.policy.telemetry;
        let occurred_ns = t.now_ns();
        let captures = |prefix| t.workflow_captures(&self.policy.routes, true, prefix);
        let snapshot = if captures("") {
            let mut snapshot = frozen.launch_metadata(|definition| {
                if definition == &frozen.workflow {
                    return Some(self.workflow_id.clone());
                }
                let id = &definition.canonical_id;
                Some(
                    self.composites
                        .get(id)
                        .and_then(|s| s.workflow_id.clone())
                        .unwrap_or_else(|| t.opaque("composite", id)),
                )
            });
            snapshot.runtime_version = Some(factory_workflow_runtime::checkpoint::RUNTIME.into());
            snapshot.bruk_build = Some(
                if cfg!(debug_assertions) {
                    "debug"
                } else {
                    "release"
                }
                .into(),
            );
            if ["agents.", "skills.", "models.", "settings.", "modules."]
                .into_iter()
                .any(captures)
            {
                self.configuration(&mut snapshot, frozen, request);
            }
            if captures("system.") || captures("conditions.") {
                let policy = self.policy.clone();
                machine::launch(&mut snapshot, t.now_ns(), move |path| {
                    policy
                        .telemetry
                        .workflow_captures(&policy.routes, true, path)
                });
            }
            // A PR's actual commit isn't known until the later fetch. Do not
            // confuse the current checkout or a provider listing with that tip.
            if captures("repository.") && request.pull_request.is_none() {
                let diff = !request.use_isolated_worktrees
                    && (captures("repository.dirty") || captures("repository.snapshot_sha256"));
                snapshot.repository = repository(&request.project_root, diff);
            }
            snapshot.partial |= snapshot
                .repository
                .as_ref()
                .is_none_or(|r| r.dirty.is_none());
            snapshot
        } else {
            RunMetadata {
                partial: true,
                ..Default::default()
            }
        };
        let mut record = Record {
            schema_version: log::SCHEMA_VERSION,
            run_id: self.run_id.clone(),
            event_id: t.opaque("workflow.metadata.v1", &self.run_id),
            occurred_ns,
            observed_ns: t.now_ns(),
            trace: self.root.clone(),
            data: Data::Metadata(Box::new(snapshot)),
        };
        t.capture_workflow_metadata(&self.policy.routes, &mut record)?;
        // A legal combination of individually bounded lists can still
        // exceed the wire limit. Drop whole entries, never partial hashes.
        while serde_json::to_vec(&record).ok()?.len() > log::MAX_BYTES {
            let Data::Metadata(snapshot) = &mut record.data else {
                return None;
            };
            snapshot.partial = true;
            if snapshot.modules.pop().is_none()
                && snapshot.models.pop().is_none()
                && snapshot.skills.pop().is_none()
                && snapshot.agents.pop().is_none()
                && snapshot.composites.pop().is_none()
            {
                return None;
            }
        }
        record.validate().ok()?;
        Some(Box::new(WorkflowLogs {
            routes: self.policy.routes.clone(),
            metadata: record,
            buffered: BTreeMap::new(),
        }))
    }

    fn configuration(
        &self,
        snapshot: &mut RunMetadata,
        frozen: &Frozen,
        request: &WorkflowRunRequest,
    ) {
        let t = &self.policy.telemetry;
        let catalog = &request.catalog;
        let mut agents = BTreeMap::new();
        let mut skills = BTreeMap::new();
        for (composite, definition) in std::iter::once((None, &frozen.workflow)).chain(
            frozen
                .composites
                .iter()
                .map(|(id, d)| (Some(id.as_str()), d)),
        ) {
            let Ok(doc) = definition.document() else {
                snapshot.partial = true;
                continue;
            };
            if composite.is_none() {
                let meta = doc.metadata();
                snapshot.settings = Some(Settings {
                    max_parallel_steps: meta
                        .max_parallel_steps
                        .or_else(|| request.parallel_steps.max(1).try_into().ok()),
                    max_concurrent_subagents: Some(
                        request.subagents.limit_for(meta.max_concurrent_subagents),
                    ),
                    step_timeout_seconds: request
                        .step_timeout
                        .and_then(|s| u32::try_from(s.as_secs()).ok())
                        .filter(|n| *n > 0),
                    isolated_worktree: Some(
                        request.use_isolated_worktrees || request.pull_request.is_some(),
                    ),
                });
            }
            for site in sites(doc.machine())
                .into_iter()
                .filter(|s| s.kind == Kind::Invoke)
            {
                let src = site.value["src"].as_str().unwrap_or_default();
                if !matches!(src, "bruk.agent" | "module/bruk.openrouter/model_call") {
                    continue;
                }
                let id = site.value["id"].as_str().unwrap_or_default();
                let path = site.state.child(id).to_string();
                let step_id = self.step_id(composite, &path);
                // Only the built-in model handler has a known model port.
                // Never interpret an arbitrary module input as configuration,
                // resolve an expression or inspect its prompt.
                if src == "module/bruk.openrouter/model_call" {
                    let model = site.value["input"]["model"]
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty() && !s.contains("{{"))
                        .map(str::to_owned);
                    snapshot.partial |= model.is_none();
                    let (provider, model) = t.workflow_model(Some("bruk.openrouter".into()), model);
                    push(
                        &mut snapshot.models,
                        ConfiguredModel {
                            step_id: Some(step_id),
                            provider,
                            model,
                        },
                        &mut snapshot.partial,
                    );
                    continue;
                }
                let Some(step) = preflight_agent(id, "", site.value["input"].clone()) else {
                    snapshot.partial = true;
                    continue;
                };
                if let Some(config) = agent_defaults(request).agent_of(&step) {
                    let (provider, model) =
                        t.workflow_model(Some(config.provider.as_str().into()), config.model);
                    push(
                        &mut snapshot.models,
                        ConfiguredModel {
                            step_id: Some(step_id),
                            provider,
                            model,
                        },
                        &mut snapshot.partial,
                    );
                } else {
                    snapshot.partial = true;
                }
                let mut references = step.skills;
                if let Some(name) = step.agent
                    && let Ok(lead) = catalog.resolve_agent(name.trim())
                {
                    let mut include = |agent: &factory_workflows::ResolvedAgent| {
                        references.extend(agent.skills.iter().cloned());
                        agents
                            .entry(agent.canonical_id.clone())
                            .or_insert_with(|| log::agent_sha256(catalog, agent));
                    };
                    include(&lead);
                    for id in &lead.subagents {
                        match catalog.resolve_agent(id) {
                            Ok(agent) => include(&agent),
                            Err(_) => snapshot.partial = true,
                        }
                    }
                }
                for reference in references {
                    if let Some(skill) = catalog.resolve_skill(&reference) {
                        skills
                            .entry(skill.canonical_id())
                            .or_insert_with(|| log::skill_sha256(skill));
                    } else {
                        snapshot.partial = true;
                    }
                }
            }
        }
        for (kind, entries, target) in [
            ("agent", agents, &mut snapshot.agents),
            ("skill", skills, &mut snapshot.skills),
        ] {
            for (name, sha256) in entries {
                snapshot.partial |= sha256.is_none();
                push(
                    target,
                    Revision {
                        id: Some(t.opaque(kind, &name)),
                        sha256,
                    },
                    &mut snapshot.partial,
                );
            }
        }
        for (id, version) in request.agent_modules.module_versions() {
            let module = Module {
                id: Some(id),
                version: Some(version),
            };
            if (RunMetadata {
                modules: vec![module.clone()],
                ..Default::default()
            })
            .validate()
            .is_ok()
            {
                push(&mut snapshot.modules, module, &mut snapshot.partial);
            } else {
                snapshot.partial = true;
            }
        }
    }
}

fn push<T>(items: &mut Vec<T>, item: T, partial: &mut bool) {
    if items.len() < MAX_ITEMS {
        items.push(item);
    } else {
        *partial = true;
    }
}

// Use a disposable index. Never stage in the project, run a hook, copy a
// diff into the journal, or fall back to hashing a prefix after a timeout.
fn repository(dir: &Path, inspect_changes: bool) -> Option<Repository> {
    let start = Instant::now();
    let git = |args: &[&str], index: Option<&Path>, limit: u64| -> Option<Vec<u8>> {
        let remaining = Duration::from_millis(600).checked_sub(start.elapsed())?;
        let mut child = crate::git::diff_git_command(
            dir,
            &[
                "-c",
                "core.hooksPath=/dev/null",
                "-c",
                "core.fsmonitor=false",
            ],
            index,
        )
        .args(args)
        .timeout(remaining)
        .grace(Duration::from_millis(20))
        .spawn_piped()
        .ok()?;
        drop(child.stdin.take());
        drop(child.stderr.take());
        let mut bytes = vec![];
        child
            .stdout
            .take()?
            .take(limit + 1)
            .read_to_end(&mut bytes)
            .ok()?;
        if bytes.len() as u64 > limit {
            child.terminate();
            return None;
        }
        (child.wait().ok()?.success() && !child.timed_out()).then_some(bytes)
    };
    let head = String::from_utf8(git(&["rev-parse", "--verify", "HEAD"], None, 80)?).ok()?;
    let head = head.trim();
    if ![40, 64]
        .iter()
        .any(|&n| factory_modules::telemetry::valid_id(head, n))
    {
        return None;
    }
    let changes = || {
        let temp = tempfile::tempdir().ok()?;
        let index = temp.path().join("index");
        git(&["read-tree", head], Some(&index), 128)?;
        git(
            &["add", "--intent-to-add", "--all", "--", ":/"],
            Some(&index),
            128,
        )?;
        git(
            &[
                "diff",
                "--full-index",
                "--no-ext-diff",
                "--no-textconv",
                "--no-color",
                head,
                "--",
            ],
            Some(&index),
            4 * 1024 * 1024,
        )
    };
    // A fresh worktree starts at HEAD. Its checkout has not happened yet,
    // and uncommitted changes in the parent cannot describe its contents.
    let diff = if inspect_changes { changes() } else { None };
    Some(Repository {
        base_commit: Some(head.into()),
        dirty: diff.as_ref().map(|bytes| !bytes.is_empty()),
        snapshot_sha256: diff
            .filter(|bytes| !bytes.is_empty())
            .map(|bytes| format!("{:x}", Sha256::digest(bytes))),
    })
}
