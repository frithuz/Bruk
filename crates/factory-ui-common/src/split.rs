//! Two-pane layouts. NSH owns the handle, drag, screen-reader adjustment
//! and proportional shrinking when the window cannot fit both minima.

use std::collections::BTreeMap;

use nsh_core::{
    element::{KeyOptions, on_key_with},
    geometry::{Axis, Bounds},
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
        axis: Axis::Horizontal,
        remember: false,
    }
    .panes(list, detail, || true)
}

/// Keep a manually chosen width when the inspector remounts.
pub fn session_width(initial: f32) -> Width {
    Width {
        initial,
        remember: true,
    }
}

pub struct Width {
    initial: f32,
    remember: bool,
}

impl From<f32> for Width {
    fn from(initial: f32) -> Self {
        Self {
            initial,
            remember: false,
        }
    }
}

/// A canvas that expands into the inspector's space while it is hidden.
pub fn with_inspector(
    label: &'static str,
    content: impl IntoElement,
    inspector: impl IntoElement,
    width: impl Into<Width>,
    min_content: f32,
    min_inspector: f32,
    visible: impl Fn() -> bool + 'static,
) -> View {
    let width = width.into();
    Split {
        label,
        width: width.initial,
        min_left: min_content,
        min_right: min_inspector,
        inspector: true,
        axis: Axis::Horizontal,
        remember: width.remember,
    }
    .panes(content, inspector, visible)
}

/// Two panes stacked, the upper `height` points tall to start with. Where
/// people move the divider holds for the rest of the app's session, each
/// time the split is made again, and a restart starts it from `height`.
pub fn stacked(
    label: &'static str,
    upper: impl IntoElement,
    lower: impl IntoElement,
    height: f32,
    min_upper: f32,
    min_lower: f32,
) -> View {
    Split {
        label,
        width: height,
        min_left: min_upper,
        min_right: min_lower,
        inspector: false,
        axis: Axis::Vertical,
        remember: true,
    }
    .panes(upper, lower, || true)
}

/// A responsive split can use the same label for a horizontal
/// inspector and a stacked one. Keep the two dimensions independent.
#[derive(Clone, Default)]
struct Remembered(BTreeMap<(&'static str, bool), Points>);

#[derive(Clone, Copy)]
struct Split {
    label: &'static str,
    /// The first pane's size along the axis (the inspector's for an inspector).
    width: f32,
    min_left: f32,
    min_right: f32,
    inspector: bool,
    axis: Axis,
    remember: bool,
}

impl Split {
    fn panes(
        self,
        left: impl IntoElement,
        right: impl IntoElement,
        visible: impl Fn() -> bool + 'static,
    ) -> View {
        let label = self.label;
        let vertical = self.axis == Axis::Vertical;
        let key = (label, vertical);
        let start = self
            .remember
            .then(|| global::<Remembered>().with_untracked(|sizes| sizes.0.get(&key).copied()))
            .flatten();
        let width = signal(start.unwrap_or(px(self.width)));
        if self.remember {
            effect(move || {
                let size = width.get();
                global::<Remembered>().update(|sizes| {
                    sizes.0.insert(key, size);
                });
            });
        }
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
            .on_layout(move |b: &Bounds<Points>| {
                let along = if vertical {
                    b.size.height
                } else {
                    b.size.width
                };
                room.set(along.0 - 1.0);
            })
            .child(
                nsh_base::resizable_panel_group()
                    .axis(self.axis)
                    .handle_accessibility_label(self.label)
                    .handle_class(if vertical {
                        "items-center bg-border group-hover:bg-primary group-active:bg-primary"
                    } else {
                        "justify-center bg-border group-hover:bg-primary group-active:bg-primary"
                    })
                    .render_handle(move |_| self.keyboard_grip(room, width))
                    .child(first.child(left))
                    .child(second.child(right)),
            )
    }

    // NSH's macOS handle supports drag and accessibility actions, but
    // does not bind arrow keys. Give its grip a Tab stop and capture just
    // the resizing keys. The enclosing handle remains the only splitter.
    fn keyboard_grip(self, room: Signal<f32>, width: Signal<Points>) -> View {
        let focused = signal(false);
        effect(move || {
            if !focused.get() {
                return;
            }
            let (back, forward) = match self.axis {
                Axis::Vertical => ("up", "down"),
                Axis::Horizontal => ("left", "right"),
            };
            for key in [back, forward, "home", "end"] {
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
                            "home" => self.min_left,
                            "end" => limit,
                            _ if key == back => x - 10.0,
                            _ => x + 10.0,
                        }
                        .clamp(self.min_left, limit);
                        width.set(px(from_edge(next)));
                    },
                );
            }
        });
        let (description, w, h) = match self.axis {
            Axis::Vertical => (
                "Use Up and Down to resize. Home and End move to the limits.",
                40.0,
                1.0,
            ),
            Axis::Horizontal => (
                "Use Left and Right to resize. Home and End move to the limits.",
                1.0,
                40.0,
            ),
        };
        view()
            .test_id(&format!("split-{}", self.label))
            .role(AccessibilityRole::Group)
            .label(format!("{} keyboard controls", self.label))
            .accessibility_description(description)
            .focusable(true)
            .focus_visible(crate::controls::focus_ring)
            .on_focus(move || focused.set(true))
            .on_blur(move || focused.set(false))
            .w(px(w))
            .h(px(h))
    }
}
