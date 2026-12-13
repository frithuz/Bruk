//! Workflow step types modules contribute (`step.type`, BRUK-79), as the Workflow Editor offers
//! them: its palette's *From modules* section, the step inspector's form for a module step, and
//! the checks Validate makes of module steps.
//!
//! The list comes from the module host once it has started, and again whenever a module that
//! contributes step types is turned on or off. Until the host is up there are none to offer, and
//! Validate leaves module steps alone rather than call their types missing.

use factory_modules::HostState;
pub use factory_modules::StepTypeInfo;

use nsh_core::prelude::*;

use crate::{host::module_host_slot, jobs::run_in_background};

#[derive(Clone, Default)]
struct StepTypesState {
    /// From the host that is up; `None` until it has started.
    types: Option<Vec<StepTypeInfo>>,
}

fn state() -> Signal<StepTypesState> {
    global::<StepTypesState>()
}

/// Forgets the step types modules add, for a reset.
pub(crate) fn forget_everything() {
    state().set(StepTypesState::default());
}

/// Enabled step descriptors available to module settings.
pub fn module_step_types() -> Vec<StepTypeInfo> {
    state().with(|s| s.types.clone()).unwrap_or_default()
}

pub fn module_step_type(uses: &str) -> Option<StepTypeInfo> {
    module_step_types()
        .into_iter()
        .find(|info| info.uses == uses.trim())
}

/// Reads the list from the host that is up, after it started or a module was turned on or off.
pub(crate) fn refresh_step_types() {
    let HostState::Ready(host) = module_host_slot().state() else {
        return;
    };
    let types = host.step_types();
    if state().with_untracked(|s| s.types.as_ref() != Some(&types)) {
        state().update(|s| s.types = Some(types));
        crate::chart_editor::refresh_registry();
    }
}

/// Refreshes the list once the module host has started.
pub(crate) fn refresh_step_types_once_modules_start() {
    let slot = module_host_slot();
    run_in_background(
        "reading modules' step types once they start",
        move || {
            slot.wait(factory_modules::HOST_START_LIMIT, &|| false)
                .is_ok()
        },
        |started| {
            if started == Ok(true) {
                refresh_step_types();
            }
        },
    );
}
