//! Watch by path rather than holding descriptors to directories that a
//! checkout may replace. Only changed projects pay for a catalog read.

use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::mpsc::{self, RecvTimeoutError},
    time::Duration,
};

use factory_workflows::definitions::DefinitionStamp;
use nsh_core::prelude::*;

use super::{Refresh, core, project_settings, read_catalogs, workflows};
use crate::agent_editor::{self, AgentKey};
use crate::jobs::{ThreadChannelTx, thread_channel};

const INTERVAL: Duration = Duration::from_millis(400);

/// A project's definitions, or the files an agent open for editing includes: the draft can name
/// files that no loaded definition does.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Subject {
    Project(String),
    Draft(AgentKey),
}

#[derive(Clone, PartialEq, Eq)]
struct Watch {
    root: PathBuf,
    /// The project files to follow besides the definitions themselves.
    included: Vec<String>,
    loaded: DefinitionStamp,
}

impl Watch {
    fn stamp(&self, subject: &Subject) -> DefinitionStamp {
        let definitions = match subject {
            Subject::Project(_) => DefinitionStamp::read(&self.root),
            Subject::Draft(_) => DefinitionStamp::default(),
        };
        definitions.including(&self.root, self.included.iter().map(String::as_str))
    }
}

type Watches = BTreeMap<Subject, Watch>;

fn watched_projects() -> Watches {
    core().with(|core| {
        if core.demo_mode || core.using_sample_projects {
            return Watches::new();
        }
        project_settings().with(|settings| {
            workflows().with(|w| {
                let reloads = |name: &String| {
                    settings
                        .project_settings
                        .get(name)
                        .is_some_and(|settings| settings.auto_reload_workflows)
                };
                let draft = agent_editor::watched_files()
                    .filter(|(key, _)| reloads(&key.project))
                    .and_then(|(key, files)| {
                        let watch = Watch {
                            root: core.project_root_by_name(&key.project)?,
                            included: files.paths,
                            loaded: files.read,
                        };
                        Some((Subject::Draft(key), watch))
                    });
                core.factory
                    .projects()
                    .iter()
                    .filter_map(|project| {
                        let name = &project.name;
                        if !reloads(name) {
                            return None;
                        }
                        let catalog = w.catalogs.get(name)?;
                        Some((
                            Subject::Project(name.clone()),
                            Watch {
                                root: project.root_path.clone(),
                                included: catalog
                                    .included_files
                                    .paths()
                                    .map(str::to_owned)
                                    .collect(),
                                loaded: catalog.definition_stamp,
                            },
                        ))
                    })
                    .chain(draft)
                    .collect()
            })
        })
    })
}

/// Run one scanner for the surface. Dropping its effect disconnects the
/// channel and ends the thread. With no watches, it sleeps until one is added.
pub fn watch_project_definitions() {
    let projects = computed(watched_projects);
    let (send, updates) = mpsc::channel();
    let (changed, changes) = thread_channel("project definition changes");
    if let Err(error) = std::thread::Builder::new()
        .name("bruk-definitions".into())
        .spawn(move || scan(updates, changed))
    {
        log::warn!("Could not watch project definitions: {error}");
        return;
    }
    effect(move || {
        let _ = send.send(projects.get());
    });
    Owner::detached().run(|| {
        spawn(async move {
            while let Some((batch, _landing)) = changes.next_batch().await {
                let current = projects.get();
                let mut projects = Vec::new();
                for (subject, watch) in batch {
                    // A disable, removal, save or manual reload can beat the notification.
                    if current.get(&subject) != Some(&watch) {
                        continue;
                    }
                    match subject {
                        Subject::Project(name) => projects.push((name, watch.root)),
                        Subject::Draft(key) => agent_editor::count_again(&key, Duration::ZERO),
                    }
                }
                read_catalogs(projects, Refresh::Files);
            }
        });
    });
}

fn scan(updates: mpsc::Receiver<Watches>, changed: ThreadChannelTx<(Subject, Watch)>) {
    let mut watches = Watches::new();
    let mut pending = BTreeMap::new();
    while !changed.is_closed() {
        let update = if watches.is_empty() {
            updates.recv().map_err(|_| RecvTimeoutError::Disconnected)
        } else {
            updates.recv_timeout(INTERVAL)
        };
        match update {
            Ok(next) => {
                pending.retain(|name, _| watches.get(name) == next.get(name));
                watches = next;
            }
            Err(RecvTimeoutError::Disconnected) => break,
            Err(RecvTimeoutError::Timeout) => {
                for (name, watch) in &watches {
                    let stamp = watch.stamp(name);
                    if stamp == watch.loaded {
                        pending.remove(name);
                        continue;
                    }
                    // Wait for two matching samples, then report this revision once.
                    let (previous, sent) =
                        pending.entry(name.clone()).or_insert((watch.loaded, false));
                    if *previous != stamp {
                        *previous = stamp;
                        *sent = false;
                    } else if !*sent {
                        changed.send((name.clone(), watch.clone()));
                        *sent = true;
                    }
                }
            }
        }
    }
    changed.close();
}
