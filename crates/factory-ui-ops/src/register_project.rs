//! Project registration: clone a repository, create a new local repository, or link an existing clone.

use factory_config::display_with_tilde;
use factory_types::ProjectId;
use factory_ui_common::controls::{button, checkbox, input};
use nsh_core::{file_dialog::OpenDialog, prelude::*};

use factory_store as store;
use factory_ui_kit::{long_text::TextInRow, palette};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RegisterMode {
    /// Clone a remote into `<Bruk folder>/projects/<name>`.
    Clone,
    /// Create and initialize a new local git repository.
    Create,
    /// Track a clone that already exists elsewhere on disk.
    Link,
}

/// Full-canvas view for adding projects and managing tracked projects.
pub fn register_project_view() -> impl IntoElement {
    let mode = signal(RegisterMode::Clone);

    scroll().flex_1().bg(palette::canvas_bg()).child(
        view()
            .flex_1()
            .p(px(18.0))
            .gap(px(16.0))
            // The title and the line under it take the room Open Workspace leaves them, and the
            // line wraps there, so the button stays whole and in the window however narrow it is
            // (BRUK-245).
            .child(
                view()
                    .test_id("register-header")
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(12.0))
                    .child(
                        view()
                            .flex_1()
                            .min_w(px(0.0))
                            .gap(px(2.0))
                            .child(
                                text("Add a project")
                                    .role(AccessibilityRole::Header)
                                    .text_size(px(20.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(palette::text_primary()),
                            )
                            .child(
                                text("Clone a repository, create a new local repository, or link a clone you already have.")
                                    .test_id("register-header-subtitle")
                                    .text_size(px(13.5))
                                    .text_color(palette::text_muted()),
                            ),
                    )
                    .child(when(
                        || !store::tracked_project_ids().is_empty(),
                        || {
                            button()
                                .test_id("register-open-workspace")
                                .flex_shrink_0()
                                .on_press(store::open_workspace)
                                .px(px(12.0))
                                .py(px(6.5))
                                .rounded(px(8.0))
                                .border_1()
                                .border_color(palette::border_color())
                                .bg(palette::control_bg())
                                .hover(|s| s.bg(palette::subtle_surface_bg()))
                                .active(|s| s.opacity(0.75))
                                .child(
                                    text("Open Workspace")
                                        .text_size(px(13.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(palette::text_primary()),
                                )
                        },
                    )),
            )
            .child(
                nsh_base::tabs()
                    .accessibility_label("Registration method")
                    .flex_row()
                    .gap(px(2.0))
                    .p(px(2.0))
                    .self_start()
                    .rounded(px(9.0))
                    .bg(palette::segmented_track_bg())
                    .child(mode_button(
                        mode,
                        RegisterMode::Clone,
                        "register-mode-clone",
                        "Clone repository",
                    ))
                    .child(mode_button(
                        mode,
                        RegisterMode::Create,
                        "register-mode-create",
                        "New local repository",
                    ))
                    .child(mode_button(
                        mode,
                        RegisterMode::Link,
                        "register-mode-link",
                        "Link existing clone",
                    )),
            )
            .child(when(move || mode.get() == RegisterMode::Clone, clone_card))
            .child(when(
                move || mode.get() == RegisterMode::Create,
                create_card,
            ))
            .child(when(move || mode.get() == RegisterMode::Link, link_card))
            .child(tracked_projects_card())
            .child(when(|| !store::archived_project_ids().is_empty(), archived_projects_card)),
    )
}

fn mode_button(
    mode: Signal<RegisterMode>,
    value: RegisterMode,
    id: &'static str,
    label: &'static str,
) -> impl IntoElement {
    nsh_base::tab()
        .focus_visible(factory_ui_common::controls::focus_ring)
        .test_id(id)
        .accessibility_label(label)
        .selected(move || mode.get() == value)
        .on_press(move || {
            mode.set(value);
            store::clear_registration_error();
        })
        .px(px(12.0))
        .py(px(7.0))
        .rounded(px(7.0))
        .bg(move || {
            if mode.get() == value {
                palette::control_bg()
            } else {
                palette::segmented_track_bg()
            }
        })
        .active(|s| s.opacity(0.8))
        .child(
            text(label)
                .text_size(px(13.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || {
                    if mode.get() == value {
                        palette::accent_text()
                    } else {
                        palette::text_secondary()
                    }
                }),
        )
}

fn form_card() -> View {
    view()
        .p(px(18.0))
        .rounded(px(12.0))
        .border_1()
        .border_color(palette::border_color())
        .bg(palette::card_bg())
        .gap(px(14.0))
}

fn field_label(label: &'static str) -> impl IntoElement {
    text(label)
        .text_size(px(13.5))
        .font_weight(FontWeight::MEDIUM)
        .text_color(palette::text_primary())
}

fn registration_error_text() -> impl IntoElement {
    when(
        || store::registration_error().is_some(),
        || {
            text(move || store::registration_error().unwrap_or_default())
                .role(AccessibilityRole::Alert)
                .accessibility_live_region(|| nsh_core::LiveRegion::Assertive)
                .text_size(px(12.0))
                .text_color(palette::destructive_text())
        },
    )
}

fn primary_button_label(label: impl Fn() -> String + 'static) -> impl IntoElement {
    text(label)
        .text_size(px(13.5))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(palette::nav_active_fg())
}

fn text_input(label: &'static str) -> Input {
    input(label)
        .text_size(px(14.0))
        .min_w(px(0.0))
        .px(px(11.0))
        .py(px(8.0))
        .border_1()
        .border_color(palette::field_border())
        .bg(palette::card_inset_bg())
        .rounded(px(8.0))
        .text_color(palette::text_primary())
}

fn clone_card() -> impl IntoElement {
    form_card()
        .child(
            view().gap(px(6.0)).child(field_label("Repository")).child(
                text_input("Repository")
                    .test_id("register-clone-source")
                    .value(store::clone_source_input)
                    .on_change(store::set_clone_source_input)
                    .on_submit(|_: &str| store::clone_and_register_project())
                    .placeholder("https://github.com/owner/repo.git or owner/repo"),
            ),
        )
        .child(
            view()
                .gap(px(6.0))
                .child(field_label("Project Name"))
                .child(
                    text_input("Project Name")
                        .test_id("register-clone-name")
                        .value(store::clone_name_input)
                        .on_change(store::set_clone_name_input)
                        .placeholder("Project name"),
                )
                .child(
                    text(store::clone_destination_caption)
                        .text_size(px(12.5))
                        .text_color(palette::text_muted()),
                ),
        )
        .child(registration_error_text())
        .child(
            view().flex_row().items_center().justify_end().child(
                button()
                    .accessibility_label("Clone Repository")
                    .busy(store::clone_in_progress)
                    .disabled(|| {
                        store::clone_in_progress() || store::clone_source_input().trim().is_empty()
                    })
                    .on_press(store::clone_and_register_project)
                    .px(px(14.0))
                    .py(px(8.0))
                    .rounded(px(8.0))
                    .bg(palette::nav_active_bg())
                    .active(|s| s.opacity(0.8))
                    .disabled_style(|s| s.opacity(0.4))
                    .child(primary_button_label(|| {
                        if store::clone_in_progress() {
                            "Cloning…".to_owned()
                        } else {
                            "Clone Repository".to_owned()
                        }
                    })),
            ),
        )
}

fn create_card() -> impl IntoElement {
    let browse_location = move || {
        let mut dialog = OpenDialog::folders()
            .title("Select Parent Folder")
            .button_label("Use Folder");
        if let Some(dir) = store::create_browse_start_dir() {
            dialog = dialog.directory(dir);
        }
        let answer = pick_paths(dialog);
        spawn(async move {
            if let Ok(Some(paths)) = answer.await
                && let Some(chosen) = paths.into_iter().next()
            {
                store::set_create_location_input(&display_with_tilde(&chosen));
            }
        });
    };

    form_card()
        .child(
            view().gap(px(6.0)).child(field_label("Project Name")).child(
                text_input("Project Name")
                    .test_id("register-create-name")
                    .value(store::create_name_input)
                    .on_change(store::set_create_name_input)
                    .on_submit(|_: &str| store::create_local_repository_project())
                    .placeholder("Project name"),
            ),
        )
        .child(
            view()
                .gap(px(6.0))
                .child(field_label("Location"))
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .child(
                            text_input("Location")
                                .test_id("register-create-location")
                                .value(store::create_location_input)
                                .on_change(store::set_create_location_input)
                                .on_submit(|_: &str| store::create_local_repository_project())
                                .placeholder("Default projects folder")
                                .flex_1(),
                        )
                        .child(
                            button()
                                .test_id("register-create-browse")
                                .on_press(browse_location)
                                .px(px(12.0))
                                .py(px(8.0))
                                .rounded(px(8.0))
                                .border_1()
                                .border_color(palette::border_color())
                                .bg(palette::control_bg())
                                .hover(|s| s.bg(palette::subtle_surface_bg()))
                                .active(|s| s.opacity(0.75))
                                .child(
                                    text("Browse...")
                                        .text_size(px(13.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(palette::text_primary()),
                                ),
                        ),
                )
                .child(
                    text(store::create_destination_caption)
                        .text_size(px(12.5))
                        .text_color(palette::text_muted()),
                ),
        )
        .child(
            view()
                .gap(px(6.0))
                .child(field_label("Default Branch"))
                .child(
                    text_input("Default Branch")
                        .test_id("register-create-branch")
                        .value(store::create_branch_input)
                        .on_change(store::set_create_branch_input)
                        .on_submit(|_: &str| store::create_local_repository_project())
                        .placeholder("main"),
                ),
        )
        .child(
            checkbox(store::create_readme, store::toggle_create_readme)
                .test_id("register-create-readme")
                .accessibility_label("Create a starter README.md")
                .flex_row()
                .items_center()
                .gap(px(10.0))
                .p(px(12.0))
                .rounded(px(9.0))
                .border_1()
                .border_color(palette::border_color())
                .bg(palette::card_inset_bg())
                .child(
                    view()
                        .flex_1()
                        .min_w(px(0.0))
                        .gap(px(2.0))
                        .child(
                            text("Create a starter README.md")
                                .text_size(px(13.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette::text_primary()),
                        )
                        .child(
                            text("Includes README.md in the initial commit so git worktrees are ready immediately.")
                                .text_size(px(12.5))
                                .text_color(palette::text_muted()),
                        ),
                ),
        )
        .child(registration_error_text())
        .child(
            view().flex_row().items_center().justify_end().child(
                button()
                    .test_id("register-create-submit")
                    .accessibility_label("Create Repository")
                    .busy(store::create_in_progress)
                    .disabled(|| {
                        store::create_in_progress()
                            || store::create_name_input().trim().is_empty()
                    })
                    .on_press(store::create_local_repository_project)
                    .px(px(14.0))
                    .py(px(8.0))
                    .rounded(px(8.0))
                    .bg(palette::nav_active_bg())
                    .active(|s| s.opacity(0.8))
                    .disabled_style(|s| s.opacity(0.4))
                    .child(primary_button_label(|| {
                        if store::create_in_progress() {
                            "Creating…".to_owned()
                        } else {
                            "Create Repository".to_owned()
                        }
                    })),
            ),
        )
}

fn link_card() -> impl IntoElement {
    let project_name = signal(String::new());
    let repo_path = signal(String::new());

    let submit = move || {
        let name = project_name.get_untracked();
        let path = repo_path.get_untracked();
        if store::register_project(&name, &path) {
            project_name.set(String::new());
            repo_path.set(String::new());
        }
    };

    let browse_folder = move || {
        let mut dialog = OpenDialog::folders()
            .title("Select Repository Folder")
            .button_label("Select Repository");
        if let Some(dir) = store::default_projects_dir_path() {
            dialog = dialog.directory(dir);
        }
        let answer = pick_paths(dialog);
        spawn(async move {
            if let Ok(Some(paths)) = answer.await
                && let Some(chosen) = paths.into_iter().next()
            {
                if project_name.with_untracked(|name| name.trim().is_empty())
                    && let Some(folder_name) = chosen.file_name().and_then(|n| n.to_str())
                {
                    project_name.set(folder_name.to_owned());
                }
                repo_path.set(chosen.display().to_string());
            }
        });
    };

    form_card()
        .child(
            view()
                .gap(px(6.0))
                .child(field_label("Project Name"))
                .child(
                    text_input("Project Name")
                        .value(move || project_name.get())
                        .on_change(move |value: &str| project_name.set(value.to_owned()))
                        .placeholder("Project name"),
                ),
        )
        .child(
            view()
                .gap(px(6.0))
                .child(field_label("Repository Path"))
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .child(
                            text_input("Repository Path")
                                .value(move || repo_path.get())
                                .on_change(move |value: &str| repo_path.set(value.to_owned()))
                                .on_submit(move |_: &str| submit())
                                .placeholder("Repository path")
                                .flex_1(),
                        )
                        .child(
                            button()
                                .on_press(browse_folder)
                                .px(px(12.0))
                                .py(px(8.0))
                                .rounded(px(8.0))
                                .border_1()
                                .border_color(palette::border_color())
                                .bg(palette::control_bg())
                                .hover(|s| s.bg(palette::subtle_surface_bg()))
                                .active(|s| s.opacity(0.75))
                                .child(
                                    text("Browse...")
                                        .text_size(px(13.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(palette::text_primary()),
                                ),
                        ),
                )
                .child(
                    text("The clone stays where it is. Bruk only records its path.")
                        .text_size(px(12.5))
                        .text_color(palette::text_muted()),
                ),
        )
        .child(registration_error_text())
        .child(
            view().flex_row().items_center().justify_end().child(
                button()
                    .disabled(move || {
                        project_name.with(|n| n.trim().is_empty())
                            || repo_path.with(|p| p.trim().is_empty())
                    })
                    .on_press(submit)
                    .px(px(14.0))
                    .py(px(8.0))
                    .rounded(px(8.0))
                    .bg(palette::nav_active_bg())
                    .active(|s| s.opacity(0.8))
                    .disabled_style(|s| s.opacity(0.4))
                    .child(primary_button_label(|| "Link Project".to_owned())),
            ),
        )
}

fn tracked_projects_card() -> impl IntoElement {
    view()
        .test_id("register-tracked-projects")
        .p(px(16.0))
        .rounded(px(12.0))
        .border_1()
        .border_color(palette::border_color())
        .bg(palette::card_bg())
        .gap(px(10.0))
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(12.0))
                .child(
                    text("Tracked projects")
                        .flex_shrink_0()
                        .text_size(px(13.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette::text_primary()),
                )
                // A long path wraps beside the title, at its slashes, inside the card (BRUK-245).
                .child(
                    text(move || format!("Bruk folder: {}", store::home_root_display()))
                        .test_id("register-tracked-projects-folder")
                        .shrink_and_wrap()
                        .text_size(px(11.5))
                        .text_color(palette::text_muted()),
                ),
        )
        .child(when(
            || store::tracked_project_ids().is_empty(),
            || {
                text(|| if store::archived_project_ids().is_empty() {
                    "No projects yet. Clone a repository, create a new local repository, or link an existing clone above."
                } else {
                    "No active projects. Restore an archived project below."
                })
                    .text_size(px(12.5))
                    .text_color(palette::text_muted())
            },
        ))
        .child(each(
            store::tracked_project_ids,
            |id: &ProjectId| *id,
            |id, _| project_row(id.get_untracked(), false),
        ))
}

fn archived_projects_card() -> impl IntoElement {
    view()
        .test_id("register-archived-projects")
        .p(px(16.0))
        .rounded(px(12.0))
        .border_1()
        .border_color(palette::border_color())
        .bg(palette::card_bg())
        .gap(px(10.0))
        .child(
            text("Archived projects")
                .role(AccessibilityRole::Header)
                .text_size(px(13.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette::text_primary()),
        )
        .child(
            text("Restore keeps your history and leaves automatic starts off. Remove permanently deletes project records after confirmation.")
                .text_size(px(12.5))
                .text_color(palette::text_muted()),
        )
        .child(each(
            store::archived_project_ids,
            |id: &ProjectId| *id,
            |id, _| project_row(id.get_untracked(), true),
        ))
}

/// A project's row: its name, where its clone is, and its path, with actions
/// beside them. A name too long for the room they leave is cut with an ellipsis before its badge,
/// and the path wraps under it, so the badge and the buttons stay whole inside the row (BRUK-245).
fn project_row(id: ProjectId, archived: bool) -> impl IntoElement {
    let list = if archived { "archived" } else { "tracked" };
    let row = format!("register-{list}-project-{id}");
    let verb = if archived { "restore" } else { "archive" };
    let name = untracked(|| store::project_by_id(id))
        .map(|p| p.name)
        .unwrap_or_default();
    let action = if archived {
        "Restore"
    } else {
        "Archive Project"
    };
    view()
        .test_id(&row)
        .flex_row()
        .items_center()
        .justify_between()
        .p(px(12.0))
        .rounded(px(9.0))
        .border_1()
        .border_color(palette::border_color())
        .bg(palette::card_inset_bg())
        .gap(px(12.0))
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .gap(px(2.0))
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .child(
                            text(move || {
                                store::project_by_id(id).map(|p| p.name).unwrap_or_default()
                            })
                            .test_id(&format!("{row}-name"))
                            .shrink_and_truncate()
                            .text_size(px(13.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(palette::text_primary()),
                        )
                        .child(
                            view()
                                .test_id(&format!("{row}-badge"))
                                .flex_shrink_0()
                                .px(px(6.0))
                                .py(px(1.5))
                                .rounded(px(5.0))
                                .bg(palette::subtle_surface_bg())
                                .child(
                                    text(move || {
                                        if store::project_is_managed(id) {
                                            "In Bruk folder".to_owned()
                                        } else {
                                            "External clone".to_owned()
                                        }
                                    })
                                    .text_size(px(10.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(palette::text_secondary()),
                                ),
                        ),
                )
                .child(
                    text(move || {
                        store::project_by_id(id)
                            .map(|p| p.root_path.display().to_string())
                            .unwrap_or_default()
                    })
                    .test_id(&format!("{row}-path"))
                    .text_size(px(11.5))
                    .text_color(palette::text_muted()),
                ),
        )
        .child(
            view()
                .test_id(&format!("{row}-actions"))
                .flex_shrink_0()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .child(when(
                    move || !archived,
                    move || {
                        button()
                            .on_press(move || store::select_project(id))
                            .px(px(10.0))
                            .py(px(5.0))
                            .rounded(px(7.0))
                            .border_1()
                            .border_color(palette::border_color())
                            .bg(palette::control_bg())
                            .active(|s| s.opacity(0.75))
                            .child(
                                text("Open")
                                    .text_size(px(12.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(palette::text_primary()),
                            )
                    },
                ))
                .child(
                    button()
                        .test_id(&format!("{row}-{verb}"))
                        .accessibility_label(format!("{action} “{name}”"))
                        .disabled(move || store::exporting_project(id))
                        .disabled_style(|s| s.opacity(0.4))
                        .on_press(move || {
                            factory_ui_common::confirmation::review_project_archive(id, archived)
                        })
                        .px(px(10.0))
                        .py(px(5.0))
                        .rounded(px(7.0))
                        .border_1()
                        .border_color(palette::border_color())
                        .bg(palette::control_bg())
                        .active(|s| s.opacity(0.75))
                        .child(
                            text(action)
                                .text_size(px(12.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette::accent_text()),
                        ),
                )
                .child(
                    button()
                        .test_id(&format!("{row}-remove"))
                        .disabled(move || store::exporting_project(id))
                        .disabled_style(|s| s.opacity(0.4))
                        .on_press(move || review_removal(id))
                        .px(px(10.0))
                        .py(px(5.0))
                        .rounded(px(7.0))
                        .border_1()
                        .border_color(palette::destructive_text())
                        .active(|s| s.opacity(0.75))
                        .child(
                            text(if archived {
                                "Remove Permanently…"
                            } else {
                                "Remove"
                            })
                            .text_size(px(12.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(palette::destructive_text()),
                        ),
                ),
        )
}

fn review_removal(id: ProjectId) {
    use factory_ui_common::confirmation;
    let review = match store::ProjectRemoval::review(id) {
        Ok(review) => review,
        Err(message) => return confirmation::blocked("Cannot remove project", message),
    };
    let mut alert = nsh_base::alert_dialog()
        .title(review.title())
        .description(review.description())
        .cancel("cancel", "Cancel")
        .action("export", "Export Records…");
    if review.can_remove() {
        alert = alert.destructive("remove", "Remove Project");
    }
    confirmation::show(alert, move |action| match action {
        "export" => review.export(),
        "remove" => review.confirm(),
        _ => {}
    });
}
