//! Where modules' views show in Bruk's window besides a status bar item's popover: sections of the
//! sidebar (`sidebar.section`), tabs of the run view (`run.tab`) and panels of the step inspector
//! (`inspector.panel`). Since API 0.3.
//!
//! Each one shows one of the module's [views](crate::views), named by its id, which the module
//! lists ([`ModuleManifest::with_view`](crate::ModuleManifest::with_view)) and draws like any
//! other ([`ViewProvider::render_view`](crate::views::ViewProvider::render_view)). Bruk draws
//! the view in a card that names the module with its badge, isolates its errors in that card, and
//! draws it again when what it shows for changes: the selected project, the run open in the run
//! view, the selected step.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::{
    ManifestError, ModuleId, ViewId, commands::When, manifest::ContributionManifest,
    steps::StepKind,
};

/// A sidebar section (`sidebar.section`): a group under *Projects* in Bruk's sidebar that shows
/// one of the module's views for the project selected there, and that people can fold away. It
/// shows while a project is selected and its `when` holds, titled with the view's title. A folded
/// section's view isn't drawn.
///
/// The view learns of the project from its request's context
/// ([`CommandContext::project`](crate::commands::CommandContext::project)).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct SidebarSectionContribution {
    /// The view it shows: one the module lists.
    pub view: ViewId,
    /// Starts folded away, until people open it.
    #[serde(default, skip_serializing_if = "is_false")]
    pub collapsed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub when: Option<When>,
}

impl SidebarSectionContribution {
    pub fn new(view: ViewId) -> Self {
        Self {
            view,
            collapsed: false,
            when: None,
        }
    }
}

setters!(SidebarSectionContribution {
    with_collapsed(collapsed): exact bool;
    with_when(when): some_exact When;
});

/// A run view tab (`run.tab`): a tab beside *Output* and *Diff* on the Workflow Run page that
/// shows one of the module's views for the run open there, titled with the view's title. It shows
/// while its `when` holds, and people can switch to it from the tab bar, the command palette and
/// the *From modules* group of the `View` menu.
///
/// The view learns of the run's selected step from its request's context
/// ([`CommandContext::step`](crate::commands::CommandContext::step)), and reads the run, the
/// step's output and the run's changes with
/// [`WorkspaceReadService`](crate::services::WorkspaceReadService) (which needs
/// [`Capability::WorkspaceRead`](crate::Capability::WorkspaceRead)).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct RunTabContribution {
    /// The view it shows: one the module lists.
    pub view: ViewId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub when: Option<When>,
}

impl RunTabContribution {
    pub fn new(view: ViewId) -> Self {
        Self { view, when: None }
    }
}

setters!(RunTabContribution {
    with_when(when): some_exact When;
});

/// A step inspector panel (`inspector.panel`): a card in the step inspector of the Workflow Run
/// and Workflow Editor pages that shows one of the module's views for the selected step, when the
/// step is of one of its `step_kinds` (any step while it lists none) and its `when` holds. A
/// `when` of `view == "workflow_run"` keeps it to the run view.
///
/// The view learns of the step from its request's context
/// ([`CommandContext::step`](crate::commands::CommandContext::step)): its id, name, kind, and in
/// the run view its number, for
/// [`WorkspaceReadService::step_output`](crate::services::WorkspaceReadService::step_output).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct InspectorPanelContribution {
    /// The view it shows: one the module lists.
    pub view: ViewId,
    /// The kinds of step it is for, each once; empty for every step.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub step_kinds: Vec<StepKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub when: Option<When>,
}

impl InspectorPanelContribution {
    pub fn new(view: ViewId) -> Self {
        Self {
            view,
            step_kinds: Vec::new(),
            when: None,
        }
    }

    /// Whether it is for a step of kind `kind` (`None` for a step whose kind Bruk doesn't know,
    /// which only a panel for every step is for).
    pub fn is_for(&self, kind: Option<&StepKind>) -> bool {
        self.step_kinds.is_empty() || kind.is_some_and(|kind| self.step_kinds.contains(kind))
    }
}

setters!(InspectorPanelContribution {
    with_step_kind(step_kinds): push StepKind;
    with_step_kinds(step_kinds): extend StepKind;
    with_when(when): some_exact When;
});

fn is_false(value: &bool) -> bool {
    !*value
}

/// Checks a manifest's sidebar sections, run tabs and inspector panels: each shows a view the
/// module lists (`views`), each view at most once in each place, and a panel names each kind of
/// step once.
pub(crate) fn validate(
    module: &ModuleId,
    contributions: &ContributionManifest,
    views: &BTreeSet<&ViewId>,
) -> Result<(), ManifestError> {
    let places = [
        (
            "sidebar section",
            contributions
                .sidebar_sections
                .iter()
                .map(|section| &section.view)
                .collect::<Vec<_>>(),
        ),
        (
            "run tab",
            contributions.run_tabs.iter().map(|tab| &tab.view).collect(),
        ),
        (
            "inspector panel",
            contributions
                .inspector_panels
                .iter()
                .map(|panel| &panel.view)
                .collect(),
        ),
    ];
    for (place, shown) in places {
        let mut seen = BTreeSet::new();
        for view in shown {
            if !views.contains(view) {
                return Err(ManifestError::UnknownView {
                    module: module.clone(),
                    item: format!("{place} `{view}`"),
                    view: view.clone(),
                });
            }
            if !seen.insert(view) {
                return Err(ManifestError::InvalidView {
                    module: module.clone(),
                    view: view.clone(),
                    message: format!("is in more than one {place}"),
                });
            }
        }
    }
    for panel in &contributions.inspector_panels {
        let mut kinds = BTreeSet::new();
        if let Some(kind) = panel.step_kinds.iter().find(|kind| !kinds.insert(*kind)) {
            return Err(ManifestError::InvalidView {
                module: module.clone(),
                view: panel.view.clone(),
                message: format!(
                    "lists the step kind `{kind}` more than once for its inspector panel"
                ),
            });
        }
    }
    Ok(())
}
