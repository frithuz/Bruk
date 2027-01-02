//! Semantic focus targets can be restored after a page unmounts,
//! including when opening Activity while editing a review.
use factory_store::{self as store, run_page as nav};
use nsh_core::prelude::*;

pub fn focus(key: impl Into<nav::Focus>) -> ElementRef {
    let key = key.into();
    let anchor = element_ref();
    let at = key.clone();
    anchor.on_focus_in(move || {
        if let Some(run) = store::audit::active_run_id() {
            nav::remember(&run, |m| m.reading.focus = Some(at.clone()));
        }
    });
    effect(move || {
        if nav::restore().as_ref() == Some(&key) {
            let to = key.clone();
            after_answer(move || {
                if anchor.node().is_some() && nav::arrival().2.as_ref() == Some(&to) {
                    anchor.focus();
                    anchor.reveal(
                        RevealOptions::default()
                            .vertical(ScrollAlignment::Nearest)
                            .animated(false),
                    );
                    anchor.set_accessibility_focus();
                    nav::arrived(&to);
                }
            });
        }
    });
    anchor
}

/// Keep the last stop within the view separate from the focused
/// inspector control. A side trip to Activity preserves both.
pub fn in_view(key: impl Into<nav::Focus>) -> ElementRef {
    let key = key.into();
    let anchor = focus(key.clone());
    anchor.on_focus_in(move || {
        if let Some(id) = store::audit::active_run_id() {
            let screen = nav::screen();
            nav::remember(&id, |m| m.reading.in_view = Some((screen, key.clone())));
        }
    });
    anchor
}
