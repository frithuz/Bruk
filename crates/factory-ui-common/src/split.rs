//! Two-pane layouts. NSH owns the handle, drag, screen-reader adjustment
//! and proportional shrinking when the window cannot fit both minima.

use nsh_core::{
    element::{KeyOptions, on_key_with},
    geometry::Bounds,
    keymap::When,
    prelude::*,
};

/// A list on the left with the rest of the window for its detail.
pub fn with_list(
    label: &'static str,
    list: impl IntoElement,
    detail: impl IntoElement,
    width: f32,
    min_list: f32,
    min_detail: f32,
) -> View {
    Split {
        label,
        width,
        min_left: min_list,
        min_right: min_detail,
        inspector: false,
    }
    .panes(list, detail, || true)
}

/// A canvas that expands into the inspector's space while it is hidden.
pub fn with_inspector(
    label: &'static str,
    content: impl IntoElement,
    inspector: impl IntoElement,
    width: f32,
    min_content: f32,
    min_inspector: f32,
    visible: impl Fn() -> bool + 'static,
) -> View {
    Split {
        label,
        width,
        min_left: min_content,
        min_right: min_inspector,
        inspector: true,
    }
    .panes(content, inspector, visible)
}

#[derive(Clone, Copy)]
struct Split {
    label: &'static str,
    width: f32,
    min_left: f32,
    min_right: f32,
    inspector: bool,
}

impl Split {
    fn panes(
        self,
        left: impl IntoElement,
        right: impl IntoElement,
        visible: impl Fn() -> bool + 'static,
    ) -> View {
        let width = signal(px(self.width));
        let room = signal(0.0);
        let sized = |panel: nsh_base::ResizablePanelElement| {
            panel
                .size(move || Some(width.get()))
                .on_resize(move |size: &Points| width.set(*size))
        };
        let mut first = nsh_base::resizable_panel().min_size(px(self.min_left));
        let mut second = nsh_base::resizable_panel()
            .min_size(px(self.min_right))
            .visible(visible);
        if self.inspector {
            second = sized(second);
        } else {
            first = sized(first);
        }
        view()
            .flex_1()
            .min_w(px(0.0))
            .min_h(px(0.0))
            // The native divider reserves one point between the panels.
            .on_layout(move |b: &Bounds<Points>| room.set(b.size.width.0 - 1.0))
            .child(
                nsh_base::h_resizable()
                    .handle_accessibility_label(self.label)
                    .handle_class(
                        "justify-center bg-border group-hover:bg-primary group-active:bg-primary",
                    )
                    .render_handle(move |_| self.keyboard_grip(room, width))
                    .child(first.child(left))
                    .child(second.child(right)),
            )
    }

    // NSH's desktop handle supports drag and accessibility actions, but
    // does not bind arrow keys. Give its grip a Tab stop and capture just
    // the resizing keys. The enclosing handle remains the only adjustable.
    fn keyboard_grip(self, room: Signal<f32>, width: Signal<Points>) -> View {
        let focused = signal(false);
        effect(move || {
            if !focused.get() {
                return;
            }
            for key in ["left", "right", "home", "end"] {
                on_key_with(
                    key,
                    KeyOptions {
                        repeat: true,
                        for_focus: true,
                        when: When::NotEditing,
                        ..Default::default()
                    },
                    move |_| {
                        let room = room.get_untracked();
                        if room <= self.min_left + self.min_right {
                            return;
                        }
                        let limit = room - self.min_right;
                        // The divider position is the left width. The inspector
                        // keeps its width from the opposite edge on window resize.
                        let from_edge = |w| if self.inspector { room - w } else { w };
                        let x = from_edge(width.get_untracked().0).clamp(self.min_left, limit);
                        let next = match key {
                            "left" => x - 10.0,
                            "right" => x + 10.0,
                            "home" => self.min_left,
                            _ => limit,
                        }
                        .clamp(self.min_left, limit);
                        width.set(px(from_edge(next)));
                    },
                );
            }
        });
        view()
            .test_id(&format!("split-{}", self.label))
            .role(AccessibilityRole::Group)
            .label(format!("{} keyboard controls", self.label))
            .accessibility_description(
                "Use Left and Right to resize. Home and End move to the limits.",
            )
            .focusable(true)
            .focus_visible(crate::controls::focus_ring)
            .on_focus(move || focused.set(true))
            .on_blur(move || focused.set(false))
            .w(px(1.0))
            .h(px(40.0))
    }
}
