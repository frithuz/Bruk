//! Preferences › Machines: each remote machine's connection, core and the projects it may work on.

use factory_machines::{
    CoreUpdatePolicy, MachineAgentKind, MachinePlatform, MachineRecord, NewMachineDraft,
};
use nsh_core::prelude::*;

use crate::machines::machines_page;
use crate::preferences::preferences_window;
use crate::state::core;

pub fn selected_prefs_machine_id() -> Option<u64> {
    machines_page().with(|machines| {
        preferences_window().with(|prefs_window| {
            prefs_window
                .selected_prefs_machine_id
                .filter(|id| machines.machines_fleet.machine(*id).is_some())
                .or_else(|| machines.machines_fleet.default_selected_id())
        })
    })
}

pub fn selected_prefs_machine() -> Option<MachineRecord> {
    machines_page().with(|machines| {
        preferences_window().with(|prefs_window| {
            let id = prefs_window
                .selected_prefs_machine_id
                .filter(|id| machines.machines_fleet.machine(*id).is_some())
                .or_else(|| machines.machines_fleet.default_selected_id())?;
            machines.machines_fleet.machine(id).cloned()
        })
    })
}

pub fn select_prefs_machine(id: u64) {
    machines_page().with_untracked(|machines| {
        preferences_window().update(|prefs_window| {
            if machines.machines_fleet.machine(id).is_some() {
                prefs_window.selected_prefs_machine_id = Some(id);
                prefs_window.preferences_error = None;
                prefs_window.preferences_feedback = None;
            }
        })
    });
}

pub fn test_prefs_machine_connection(id: u64) {
    batch(|| {
        machines_page().update(|machines| {
            preferences_window().update(|prefs_window| {
                match machines.machines_fleet.test_connection(id) {
                    Ok(msg) => {
                        prefs_window.preferences_error = None;
                        prefs_window.preferences_feedback = Some(msg);
                    }
                    Err(err) => {
                        prefs_window.preferences_error = Some(err.to_string());
                    }
                }
            })
        })
    });
}

pub fn update_prefs_machine_user(id: u64, user: &str) -> bool {
    let mut ok = false;
    batch(|| {
        machines_page().update(|machines| {
            preferences_window().update(|prefs_window| {
                match machines.machines_fleet.set_ssh_user(id, user) {
                    Ok(()) => {
                        prefs_window.preferences_error = None;
                        prefs_window.preferences_feedback =
                            Some(format!("Updated SSH user to '{}'.", user.trim()));
                        ok = true;
                    }
                    Err(err) => {
                        prefs_window.preferences_error = Some(err.to_string());
                    }
                }
            })
        })
    });
    ok
}

pub fn update_prefs_machine_jump_host(id: u64, jump_host: &str) -> bool {
    let mut ok = false;
    batch(|| {
        machines_page().update(|machines| {
            preferences_window().update(|prefs_window| {
                match machines.machines_fleet.set_jump_host(id, jump_host) {
                    Ok(()) => {
                        prefs_window.preferences_error = None;
                        let trimmed = jump_host.trim();
                        prefs_window.preferences_feedback = Some(
                            if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("none") {
                                "Cleared jump host.".to_owned()
                            } else {
                                format!("Jump host set to '{trimmed}'.")
                            },
                        );
                        ok = true;
                    }
                    Err(err) => {
                        prefs_window.preferences_error = Some(err.to_string());
                    }
                }
            })
        })
    });
    ok
}

pub fn update_prefs_machine_ssh_key(
    id: u64,
    key_name: &str,
    key_type: &str,
    fingerprint: &str,
) -> bool {
    let mut ok = false;
    batch(|| {
        machines_page().update(|machines| {
            preferences_window().update(|prefs_window| {
                match machines
                    .machines_fleet
                    .set_ssh_key(id, key_name, key_type, fingerprint)
                {
                    Ok(()) => {
                        prefs_window.preferences_error = None;
                        prefs_window.preferences_feedback =
                            Some(format!("SSH key set to '{}'.", key_name.trim()));
                        ok = true;
                    }
                    Err(err) => {
                        prefs_window.preferences_error = Some(err.to_string());
                    }
                }
            })
        })
    });
    ok
}

pub fn check_prefs_machine_core(id: u64) {
    batch(|| {
        machines_page().update(|machines| {
            preferences_window().update(|prefs_window| {
                match machines.machines_fleet.check_core_now(id) {
                    Ok(msg) => {
                        prefs_window.preferences_error = None;
                        prefs_window.preferences_feedback = Some(msg);
                    }
                    Err(err) => {
                        prefs_window.preferences_error = Some(err.to_string());
                    }
                }
            })
        })
    });
}

pub fn set_prefs_machine_core_update_policy(id: u64, policy: CoreUpdatePolicy) {
    batch(|| {
        machines_page().update(|machines| {
            preferences_window().update(|prefs_window| {
                match machines.machines_fleet.set_core_update_policy(id, policy) {
                    Ok(()) => {
                        prefs_window.preferences_error = None;
                        prefs_window.preferences_feedback = Some(format!(
                            "Core update policy set to '{}'.",
                            policy.short_label()
                        ));
                    }
                    Err(err) => {
                        prefs_window.preferences_error = Some(err.to_string());
                    }
                }
            })
        })
    });
}

pub fn set_prefs_machine_agent_signed_in(id: u64, agent: MachineAgentKind, signed_in: bool) {
    batch(|| {
        machines_page().update(|machines| {
            preferences_window().update(|prefs_window| {
                match machines
                    .machines_fleet
                    .set_agent_signed_in(id, agent, signed_in)
                {
                    Ok(()) => {
                        prefs_window.preferences_error = None;
                        prefs_window.preferences_feedback = Some(if signed_in {
                            format!("Signed in to {} inside Bruk.", agent.label())
                        } else {
                            format!("Signed out of {} on this machine.", agent.label())
                        });
                    }
                    Err(err) => {
                        prefs_window.preferences_error = Some(err.to_string());
                    }
                }
            })
        })
    });
}

pub fn update_prefs_machine_max_sessions(id: u64, value_str: &str) -> bool {
    let parsed = value_str.trim().parse::<u32>();
    let mut ok = false;
    batch(|| {
        machines_page().update(|machines| {
            preferences_window().update(|prefs_window| match parsed {
                Ok(n) => match machines.machines_fleet.set_max_sessions_at_once(id, n) {
                    Ok(()) => {
                        prefs_window.preferences_error = None;
                        prefs_window.preferences_feedback =
                            Some(format!("Sessions at once set to {n}."));
                        ok = true;
                    }
                    Err(err) => {
                        prefs_window.preferences_error = Some(err.to_string());
                    }
                },
                Err(_) => {
                    prefs_window.preferences_error =
                        Some("Sessions at once must be a number between 1 and 32.".to_owned());
                }
            })
        })
    });
    ok
}

pub fn toggle_prefs_machine_project(id: u64, project_name: &str) {
    let project = project_name.to_owned();
    batch(|| {
        machines_page().update(|machines| {
            preferences_window().update(|prefs_window| {
                match machines.machines_fleet.toggle_project_access(id, &project) {
                    Ok(enabled) => {
                        prefs_window.preferences_error = None;
                        prefs_window.preferences_feedback = Some(if enabled {
                            format!("Allowed '{project}' on this machine.")
                        } else {
                            format!("Removed '{project}' from this machine.")
                        });
                    }
                    Err(err) => {
                        prefs_window.preferences_error = Some(err.to_string());
                    }
                }
            })
        })
    });
}

pub fn add_prefs_machine(
    name: &str,
    ipv4: &str,
    port: &str,
    user: &str,
    platform: MachinePlatform,
) -> bool {
    let trimmed_name = name.trim();
    let trimmed_user = if user.trim().is_empty() {
        "bruk"
    } else {
        user.trim()
    };
    let trimmed_port = if port.trim().is_empty() {
        "22"
    } else {
        port.trim()
    };
    let address = if ipv4.trim().is_empty() {
        String::new()
    } else if ipv4.contains(':') {
        ipv4.trim().to_owned()
    } else {
        format!("{}:{trimmed_port}", ipv4.trim())
    };
    let ssh_target = if trimmed_name.is_empty() {
        String::new()
    } else {
        format!("{trimmed_user}@{trimmed_name}")
    };
    let draft = NewMachineDraft {
        name: trimmed_name.to_owned(),
        platform,
        os_label: String::new(),
        arch: String::new(),
        address,
        ssh_target,
        allowed_projects: available_machine_project_names(),
    };

    let mut added_ok = false;
    batch(|| {
        machines_page().update(|machines| {
            preferences_window().update(|prefs_window| {
                match machines.machines_fleet.add_machine(draft) {
                    Ok(added) => {
                        let new_id = added.id;
                        let new_name = added.name.clone();
                        prefs_window.selected_prefs_machine_id = Some(new_id);
                        prefs_window.preferences_error = None;
                        prefs_window.preferences_feedback =
                            Some(format!("Added machine '{new_name}'."));
                        added_ok = true;
                    }
                    Err(err) => {
                        prefs_window.preferences_error = Some(err.to_string());
                    }
                }
            })
        })
    });
    added_ok
}

pub fn remove_prefs_machine(id: u64) -> bool {
    let mut removed_ok = false;
    batch(|| {
        machines_page().update(|machines| {
            preferences_window().update(|prefs_window| {
                match machines.machines_fleet.remove_machine(id) {
                    Ok(removed) => {
                        if prefs_window.selected_prefs_machine_id == Some(id) {
                            prefs_window.selected_prefs_machine_id =
                                machines.machines_fleet.default_selected_id();
                        }
                        if machines.selected_machine_id == Some(id) {
                            machines.selected_machine_id =
                                machines.machines_fleet.default_selected_id();
                        }
                        prefs_window.preferences_error = None;
                        prefs_window.preferences_feedback =
                            Some(format!("Removed machine '{}'.", removed.name));
                        removed_ok = true;
                    }
                    Err(err) => {
                        prefs_window.preferences_error = Some(err.to_string());
                    }
                }
            })
        })
    });
    removed_ok
}

pub fn available_machine_project_names() -> Vec<String> {
    core().with(|s| {
        let mut names: Vec<String> = s
            .factory
            .projects()
            .iter()
            .map(|p| p.name.clone())
            .collect();
        if s.demo_mode {
            for fallback in ["api-gateway", "marketing-site", "mobile-app"] {
                if !names.iter().any(|n| n == fallback) {
                    names.push(fallback.to_owned());
                }
            }
        }
        names
    })
}
