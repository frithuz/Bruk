//! Destination actions for the currently visible selection.
use crate::settings_form::secondary_button;
use factory_store::telemetry::{self, Selection};
use nsh_core::prelude::*;

pub fn actions(selection: Selection) -> impl IntoElement {
    let tick = signal(0u32);
    let actions = computed(move || {
        tick.get();
        telemetry::viewers(selection)
    });
    // A delivery acknowledgement can arrive after the final run event.
    // The timer shares this view's lifetime and stops once links are ready.
    effect(move || {
        tick.get();
        if actions.with(|(_, pending)| *pending) {
            spawn(async move {
                timer(std::time::Duration::from_secs(2)).await;
                tick.update(|n| *n = n.wrapping_add(1));
            });
        }
    });
    dynamic(move || {
        let (items, _) = actions.get();
        let multiple = items.len() > 1;
        items
            .into_iter()
            .map(|action| {
                let id = action.test_id();
                let available = action.available();
                secondary_button(action.label(multiple), move || action.open())
                    .test_id(&id)
                    .disabled(!available)
                    .into_element()
            })
            .collect::<Vec<_>>()
    })
}
