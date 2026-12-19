//! The Machines page: the remote machines agents run on and their cores.

use factory_machines::{MachineRecord, MachinesFleet, NewMachineDraft};
use factory_workflows::RunDetailTab;
use nsh_core::prelude::*;

use crate::runs::view::run_views;
use crate::shell::{ActiveView, shell};
use crate::state::core;

/// The Machines page: the fleet and the page's drawers and panels.
#[derive(Clone, Default)]
pub(crate) struct MachinesPage {
    pub(crate) machines_fleet: MachinesFleet,
    pub(crate) selected_machine_id: Option<u64>,
    pub(crate) machines_changes_expanded: bool,
    pub(crate) machines_update_cores_open: bool,
    pub(crate) machines_add_drawer_open: bool,
    pub(crate) machines_settings_open: bool,
}

/// The signal that holds [`MachinesPage`]: what reads it draws again when it changes, and only then.
pub(crate) fn machines_page() -> Signal<MachinesPage> {
    global::<MachinesPage>()
}

pub fn machines_fleet() -> MachinesFleet {
    machines_page().with(|s| s.machines_fleet.clone())
}

pub fn machines() -> Vec<MachineRecord> {
    machines_page().with(|s| s.machines_fleet.machines.clone())
}

pub fn selected_machine_id() -> Option<u64> {
    machines_page().with(|s| {
        s.selected_machine_id
            .filter(|id| s.machines_fleet.machine(*id).is_some())
            .or_else(|| s.machines_fleet.default_selected_id())
    })
}

pub fn selected_machine() -> Option<MachineRecord> {
    machines_page().with(|s| {
        let id = s
            .selected_machine_id
            .filter(|id| s.machines_fleet.machine(*id).is_some())
            .or_else(|| s.machines_fleet.default_selected_id())?;
        s.machines_fleet.machine(id).cloned()
    })
}

pub fn select_machine(id: u64) {
    batch(|| {
        shell().update(|shell| {
            machines_page().update(|machines| {
                if machines.machines_fleet.machine(id).is_some() {
                    machines.selected_machine_id = Some(id);
                    machines.machines_changes_expanded = false;
                    machines.machines_settings_open = false;
                    shell.status_message = None;
                }
            })
        })
    });
}

pub fn disconnect_machine(id: u64) {
    batch(|| {
        shell().update(|shell| {
            machines_page().update(|machines| {
                match machines.machines_fleet.disconnect_machine(id) {
                    Ok(machine) => {
                        machines.machines_changes_expanded = false;
                        shell.status_message = Some(format!(
                            "Disconnected '{}'. Running sessions continue on the host.",
                            machine.name
                        ));
                    }
                    Err(err) => {
                        shell.status_message = Some(err.to_string());
                    }
                }
            })
        })
    });
}

pub fn reconnect_machine(id: u64) {
    batch(|| {
        shell().update(|shell| {
            machines_page().update(
                |machines| match machines.machines_fleet.reconnect_machine(id) {
                    Ok(machine) => {
                        shell.status_message =
                            Some(format!("Reconnected machine '{}'", machine.name));
                    }
                    Err(err) => {
                        shell.status_message = Some(err.to_string());
                    }
                },
            )
        })
    });
}

pub fn open_machine_in_terminal(id: u64) {
    shell().update(|shell| {
        machines_page().with_untracked(|machines| {
            if let Some(machine) = machines.machines_fleet.machine(id) {
                if machine.is_local {
                    shell.status_message =
                        Some("Opened local terminal session on This Mac".to_owned());
                } else {
                    shell.status_message = Some(format!(
                        "Opened SSH terminal for {} ({})",
                        machine.ssh_target, machine.address_primary
                    ));
                }
            }
        })
    });
}

pub fn update_machine_core(id: u64) {
    batch(|| {
        shell().update(|shell| {
            machines_page().update(|machines| match machines.machines_fleet.update_core(id) {
                Ok(machine) => {
                    shell.status_message = Some(format!(
                        "Updated Bruk core on '{}' to {} (schema {})",
                        machine.name, machine.core_version, machine.core_schema
                    ));
                }
                Err(err) => {
                    shell.status_message = Some(err.to_string());
                }
            })
        })
    });
}

pub fn update_all_suggested_cores() {
    batch(|| {
        shell().update(|shell| {
            machines_page().update(|machines| {
                let updated = machines.machines_fleet.update_all_suggested_cores();
                machines.machines_update_cores_open = false;
                if updated == 0 {
                    shell.status_message =
                        Some("All compatible cores are already up to date.".to_owned());
                } else if updated == 1 {
                    shell.status_message = Some(format!(
                        "Updated 1 machine core to Bruk {} (schema {})",
                        machines.machines_fleet.bruk_version, machines.machines_fleet.bruk_schema
                    ));
                } else {
                    shell.status_message = Some(format!(
                        "Updated {updated} machine cores to Bruk {} (schema {})",
                        machines.machines_fleet.bruk_version, machines.machines_fleet.bruk_schema
                    ));
                }
            })
        })
    });
}

pub fn add_machine(draft: NewMachineDraft) -> Result<(), String> {
    let mut outcome = Ok(());
    batch(|| {
        shell().update(|shell| {
            machines_page().update(
                |machines| match machines.machines_fleet.add_machine(draft) {
                    Ok(added) => {
                        let id = added.id;
                        let name = added.name.clone();
                        machines.selected_machine_id = Some(id);
                        machines.machines_add_drawer_open = false;
                        machines.machines_changes_expanded = false;
                        machines.machines_settings_open = false;
                        shell.status_message = Some(format!("Added machine '{name}' over SSH"));
                    }
                    Err(err) => {
                        let msg = err.to_string();
                        shell.status_message = Some(msg.clone());
                        outcome = Err(msg);
                    }
                },
            )
        })
    });
    outcome
}

pub fn toggle_machine_project_access(id: u64, project_name: &str) {
    let project = project_name.to_owned();
    batch(|| {
        shell().update(|shell| {
            machines_page().update(|machines| {
                match machines.machines_fleet.toggle_project_access(id, &project) {
                    Ok(enabled) => {
                        let machine_name = machines
                            .machines_fleet
                            .machine(id)
                            .map(|m| m.name.clone())
                            .unwrap_or_default();
                        shell.status_message = Some(if enabled {
                            format!("Allowed '{project}' to run on '{machine_name}'")
                        } else {
                            format!("Removed '{project}' from '{machine_name}'")
                        });
                    }
                    Err(err) => {
                        shell.status_message = Some(err.to_string());
                    }
                }
            })
        })
    });
}

pub fn remove_machine(id: u64) {
    batch(|| {
        shell().update(|shell| {
            machines_page().update(
                |machines| match machines.machines_fleet.remove_machine(id) {
                    Ok(removed) => {
                        if machines.selected_machine_id == Some(id) {
                            machines.selected_machine_id =
                                machines.machines_fleet.default_selected_id();
                        }
                        machines.machines_settings_open = false;
                        machines.machines_changes_expanded = false;
                        shell.status_message = Some(format!("Removed machine '{}'", removed.name));
                    }
                    Err(err) => {
                        shell.status_message = Some(err.to_string());
                    }
                },
            )
        })
    });
}

pub fn machines_changes_expanded() -> bool {
    machines_page().with(|s| s.machines_changes_expanded)
}

pub fn toggle_machines_changes_expanded() {
    machines_page().update(|s| {
        s.machines_changes_expanded = !s.machines_changes_expanded;
    });
}

pub fn machines_update_cores_open() -> bool {
    machines_page().with(|s| s.machines_update_cores_open)
}

pub fn set_machines_update_cores_open(open: bool) {
    machines_page().update(|s| {
        s.machines_update_cores_open = open;
        if open {
            s.machines_add_drawer_open = false;
        }
    });
}

pub fn machines_add_drawer_open() -> bool {
    machines_page().with(|s| s.machines_add_drawer_open)
}

pub fn set_machines_add_drawer_open(open: bool) {
    machines_page().update(|s| {
        s.machines_add_drawer_open = open;
        if open {
            s.machines_update_cores_open = false;
        }
    });
}

pub fn machines_settings_open() -> bool {
    machines_page().with(|s| s.machines_settings_open)
}

pub fn toggle_machines_settings_open() {
    machines_page().update(|s| {
        s.machines_settings_open = !s.machines_settings_open;
    });
}

pub fn open_machine_session(project_name: &str, workflow_name: &str, run_number: u32) {
    if crate::demo::runs::open_run(project_name, run_number) {
        return;
    }
    let project = project_name.to_owned();
    let workflow = workflow_name.to_owned();
    batch(|| {
        core().update(|core| {
            shell().update(|shell| {
                run_views().update(|run_views| {
                    if let Some(pid) = core
                        .factory
                        .projects()
                        .iter()
                        .find(|p| p.name == project)
                        .map(|p| p.id)
                    {
                        core.selected_project = Some(pid);
                        shell.expanded_projects.insert(pid);
                    }
                    let run = run_views.ensure_workflow_run_mut(&project, &workflow);
                    run.run_number = run_number;
                    let step_index = run.active_step_index;
                    run_views.active_workflow_run_key = (project, workflow);
                    run_views.workflow_run_selected_step = step_index;
                    run_views.workflow_run_tab = RunDetailTab::Output;
                    shell.active_view = ActiveView::WorkflowRun;
                    shell.status_message = None;
                })
            })
        })
    });
}
