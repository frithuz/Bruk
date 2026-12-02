//! Asking Bruk to draw a module's views again.

use crate::{ModuleError, ViewId};

/// Asks Bruk to draw one of the module's [views](crate::views) again, when what it shows changed
/// in the background (a deploy finished, a poll came back). Since API 0.3.
///
/// It needs no capability: it only reaches the module's own views. Any thread may call it, at any
/// time while the module is on.
pub trait UiRefreshService: Send + Sync {
    /// Has Bruk call [`ViewProvider::render_view`](crate::views::ViewProvider::render_view) for
    /// `view`, one the module's manifest lists, wherever the view shows now, and draw what it
    /// returns. Requests that come close together are drawn once; a view that shows nowhere is
    /// drawn the next time it is shown, as always. A view the manifest doesn't list is an error.
    fn refresh_view(&self, view: &ViewId) -> Result<(), ModuleError>;
}
