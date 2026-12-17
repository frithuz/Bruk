//! The Telemetry pane stages edits until Apply. A worker resolves destinations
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
                Ok(_) => {
                    page.refresh_workflow_permissions(field);
                    "Apply to save these changes.".into()
                }
                Err(_) => "Check this field.".into(),
            };
        }
    });
}
/// The masked draft stays in the control until Apply. A different
/// Authorization header may address a different tenant at the same URL.
pub fn logs_header_changed() {
    state().update(|s| {
        if let Some(page) = &mut s.page {
            page.refresh_workflow_permissions("logs.key");
            s.message =
                "Apply the Logs header first, then review and approve workflow events.".into();
        }
    });
}
pub enum Action {
    Open,
    Save([SecretString; 3]),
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
                    worker.save_telemetry_with_logs(&page, keys)?;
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

/// Where a viewer action was rendered. Run numbers and titles are not unique.
#[derive(Clone, Copy, Eq, PartialEq)]
pub enum Selection {
    Run,
    Workspace,
    Chat,
}

impl Selection {
    fn id(self) -> Option<String> {
        use crate::shell::{ActiveView, active_view};
        match (self, active_view()) {
            (Self::Run, ActiveView::WorkflowRun) => crate::runs::view::run_views().with(|views| {
                views
                    .workflow_run_slots
                    .get(&views.active_workflow_run_key)
                    .cloned()
            }),
            (Self::Workspace, ActiveView::Workspace) => {
                crate::workspace::selected_workspace_run_id()
            }
            (Self::Chat, ActiveView::Chat) => crate::chats::active_chat_id(),
            _ => None,
        }
    }
}

#[derive(Clone, Eq, PartialEq)]
pub struct ViewerAction {
    selection: Selection,
    id: String,
    viewer: factory_modules::telemetry::Viewer,
}

impl ViewerAction {
    pub fn available(&self) -> bool {
        self.viewer.available()
    }
    pub fn label(&self, multiple: bool) -> String {
        let name = if multiple {
            format!("{} · {}", self.viewer.name, self.viewer.project)
        } else {
            self.viewer.name.clone()
        };
        if self.available() {
            format!("Open in {name}")
        } else {
            format!("No {name} trace yet")
        }
    }
    pub fn test_id(&self) -> String {
        format!("telemetry-open-{}", self.viewer.module)
    }

    pub fn open(&self) {
        let HostState::Ready(host) = module_host_slot().state() else {
            return;
        };
        if self.selection.id().as_ref() != Some(&self.id) || !self.available() {
            return;
        }
        let action = self.clone();
        let viewer = self.viewer.clone();
        let worker = host.clone();
        run_in_background(
            "Opening a trace",
            move || worker.viewer_url(&viewer),
            move |result| {
                if !is_current_host(&host) || action.selection.id().as_ref() != Some(&action.id) {
                    return;
                }
                if let Ok(Some(url)) = result
                    && host.telemetry.current_viewer(&action.viewer)
                {
                    crate::shell::open_external_url(url, "telemetry");
                } else {
                    crate::shell::set_status_message(
                        "The trace link is unavailable. Check destination access in OpenTelemetry settings.",
                    );
                }
            },
        );
    }
}

/// The bool requests a refresh while the host starts or delivery is pending.
/// Reading the selected item never calls a module or creates a new trace.
pub fn viewers(selection: Selection) -> (Vec<ViewerAction>, bool) {
    let Some(id) = selection.id() else {
        return (vec![], false);
    };
    crate::module_pages::observe_module_changes();
    state().with(|s| s.generation);
    let host = match module_host_slot().state() {
        HostState::Ready(host) => host,
        HostState::Starting => return (vec![], true),
        _ => return (vec![], false),
    };
    let viewers = host.telemetry.viewers(&id, selection == Selection::Chat);
    let pending = viewers.iter().any(|v| !v.available());
    (
        viewers
            .into_iter()
            .map(|viewer| ViewerAction {
                id: id.clone(),
                selection,
                viewer,
            })
            .collect(),
        pending,
    )
}
