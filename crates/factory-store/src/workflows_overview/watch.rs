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
use crate::jobs::{ThreadChannelTx, thread_channel};

const INTERVAL: Duration = Duration::from_millis(400);

#[derive(Clone, PartialEq, Eq)]
struct Watch {
    root: PathBuf,
    loaded: DefinitionStamp,
}

type Watches = BTreeMap<String, Watch>;

fn watched_projects() -> Watches {
    core().with(|core| {
        if core.demo_mode || core.using_sample_projects {
            return Watches::new();
        }
        project_settings().with(|settings| {
            workflows().with(|w| {
                core.factory
                    .projects()
                    .iter()
                    .filter_map(|project| {
                        let name = &project.name;
                        if !settings.project_settings.get(name)?.auto_reload_workflows {
                            return None;
                        }
                        let catalog = w.catalogs.get(name)?;
                        Some((
                            name.clone(),
                            Watch {
                                root: project.root_path.clone(),
                                loaded: catalog.definition_stamp,
                            },
                        ))
                    })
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
                let projects = batch
                    .into_iter()
                    .filter_map(|(name, watch)| {
                        // A disable, removal, save or manual reload can beat the notification.
                        (current.get(&name) == Some(&watch)).then_some((name, watch.root))
                    })
                    .collect();
                read_catalogs(projects, Refresh::Files);
            }
        });
    });
}

fn scan(updates: mpsc::Receiver<Watches>, changed: ThreadChannelTx<(String, Watch)>) {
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
                    let stamp = DefinitionStamp::read(&watch.root);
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
