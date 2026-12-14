//! The Advanced pane stages edits until Apply. A worker resolves destinations
//! and Keychain items for the current folder only.
use crate::{
    SettingChange,
    host::{is_current_host, module_host_slot},
    jobs::run_in_background,
};
use factory_module_api::secret::SecretString;
use factory_modules::{HostState, telemetry::SettingsPage};
use nsh_core::prelude::*;

#[derive(Default, Clone)]
pub struct Editor {
    pub page: Option<SettingsPage>,
    pub busy: bool,
    pub message: String,
    generation: u64,
}
fn state() -> Signal<Editor> {
    global::<Editor>()
}
pub fn editor() -> Editor {
    state().get()
}
pub(crate) fn clear() {
    state().update(|s| {
        *s = Editor {
            generation: s.generation + 1,
            ..Editor::default()
        }
    });
}
pub fn edit(field: &str, change: SettingChange) {
    state().update(|s| {
        if s.busy {
            return;
        }
        if let Some(page) = &mut s.page {
            s.message = match change.apply(&page.schema, field, &mut page.values) {
                Ok(_) => "Apply to save these changes.".into(),
                Err(_) => "Check this field.".into(),
            };
        }
    });
}
pub enum Action {
    Open,
    Save([SecretString; 2]),
    Test(&'static str, SecretString),
    Stop,
    Reset,
}

pub fn perform(action: Action) {
    let HostState::Ready(host) = module_host_slot().state() else {
        state().update(|s| s.message = "Open a Bruk folder and wait for the host to start.".into());
        return;
    };
    let current = state().get_untracked();
    if current.busy && !matches!(action, Action::Stop | Action::Reset) {
        return;
    }
    if matches!(action, Action::Stop | Action::Reset) {
        host.telemetry.stop_delivery();
    }
    let generation = current.generation + 1;
    state().update(|s| {
        s.busy = true;
        s.generation = generation;
        s.message = "Checking destinations…".into();
    });
    let worker = host.clone();
    run_in_background(
        "OpenTelemetry settings",
        move || {
            let page = current.page.unwrap_or_default();
            let message = match action {
                Action::Save(keys) => {
                    worker.save_telemetry(&page, keys)?;
                    "OpenTelemetry settings saved."
                }
                Action::Test(signal, key) => {
                    worker.test_otlp(&page, signal, key)?;
                    return Ok((
                        Some(page),
                        "The receiver accepted an empty batch. Changes are still unsaved.",
                    ));
                }
                Action::Stop => {
                    worker.stop_telemetry(false)?;
                    "External delivery stopped."
                }
                Action::Reset => {
                    worker.stop_telemetry(true)?;
                    return Ok((None, ""));
                }
                Action::Open => "",
            };
            worker.telemetry_page().map(|p| (Some(p), message))
        },
        move |result| {
            if !is_current_host(&host) {
                return;
            }
            state().update(|s| {
                if s.generation != generation {
                    return;
                }
                s.busy = false;
                match result {
                    Ok(Ok((page, msg))) => {
                        s.page = page;
                        s.message = msg.into();
                    }
                    Ok(Err(err)) => s.message = err.to_string(),
                    Err(_) => s.message = "Could not load OpenTelemetry settings.".into(),
                }
            });
        },
    );
}
