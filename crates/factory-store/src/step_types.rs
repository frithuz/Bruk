//! Workflow step types modules contribute (`step.type`, BRUK-79), as the Workflow Editor offers
//! them: its palette's *From modules* section, the step inspector's form for a module step, and
//! the checks Validate makes of module steps.
//!
//! The list comes from the module host once it has started, and again whenever a module that
//! contributes step types is turned on or off. Until the host is up there are none to offer, and
//! Validate leaves module steps alone rather than call their types missing.

use factory_modules::HostState;
pub use factory_modules::StepTypeInfo;
use factory_workflows::ModuleStepType;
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

fn to_editor(info: StepTypeInfo) -> ModuleStepType {
    ModuleStepType {
        uses: info.uses,
        module_name: info.module_name,
        descriptor: info.descriptor,
        schema: info.schema,
    }
}

/// The step types of the modules that are on, in load order: none while the host starts.
pub fn module_step_types() -> Vec<ModuleStepType> {
    state()
        .with(|s| s.types.clone())
        .unwrap_or_default()
        .into_iter()
        .map(to_editor)
        .collect()
}

/// The step type `uses` names, while a module that is on contributes it.
pub fn module_step_type(uses: &str) -> Option<ModuleStepType> {
    module_step_types()
        .into_iter()
        .find(|step_type| step_type.uses == uses.trim())
}

/// The step types, without drawing again when they change; `None` while the host starts.
pub(crate) fn module_step_types_untracked() -> Option<Vec<ModuleStepType>> {
    state()
        .with_untracked(|s| s.types.clone())
        .map(|types| types.into_iter().map(to_editor).collect())
}

/// Reads the list from the host that is up, after it started or a module was turned on or off.
pub(crate) fn refresh_step_types() {
    let HostState::Ready(host) = module_host_slot().state() else {
        return;
    };
    let types = host.step_types();
    if state().with_untracked(|s| s.types.as_ref() != Some(&types)) {
        state().update(|s| s.types = Some(types));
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
