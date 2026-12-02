//! Requests to draw views again, recorded.

use std::{collections::BTreeSet, sync::Mutex};

use super::lock;
use crate::{ModuleError, ViewId, services::UiRefreshService};

/// A [`UiRefreshService`] that records the views the module asked Bruk to draw again. Made by
/// [`TestHost::for_module`](super::TestHost::for_module), it refuses views the module's manifest
/// doesn't list, as Bruk does.
#[derive(Debug, Default)]
pub struct RecordingUiRefresh {
    /// The views the module lists; `None` takes any.
    known: Mutex<Option<BTreeSet<ViewId>>>,
    refreshed: Mutex<Vec<ViewId>>,
}

impl RecordingUiRefresh {
    pub fn new() -> Self {
        Self::default()
    }

    /// Refuses views other than `views`.
    pub fn only(&self, views: impl IntoIterator<Item = ViewId>) {
        *lock(&self.known) = Some(views.into_iter().collect());
    }

    /// The views the module asked to draw again, in order.
    pub fn refreshed(&self) -> Vec<ViewId> {
        lock(&self.refreshed).clone()
    }

    /// [`RecordingUiRefresh::refreshed`], forgetting them.
    pub fn take(&self) -> Vec<ViewId> {
        std::mem::take(&mut *lock(&self.refreshed))
    }
}

impl UiRefreshService for RecordingUiRefresh {
    fn refresh_view(&self, view: &ViewId) -> Result<(), ModuleError> {
        if let Some(known) = lock(&self.known).as_ref()
            && !known.contains(view)
        {
            return Err(ModuleError::invalid_input(format!(
                "the module lists no view `{view}`"
            )));
        }
        lock(&self.refreshed).push(view.clone());
        Ok(())
    }
}
