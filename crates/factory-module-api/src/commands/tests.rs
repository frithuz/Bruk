use serde_json::json;

use super::*;
use crate::{ModuleManifest, agent::IconRef};

fn context(view: View) -> CommandContext {
    CommandContext::new(view)
}

fn module() -> ModuleId {
    ModuleId::from_static("acme.deploy")
}

fn sync() -> CommandId {
    CommandId::from_static("sync")
}

fn manifest() -> ModuleManifest {
    ModuleManifest::new(module(), "Deploy Watch", "1.0.0")
        .with_command(CommandContribution::new(sync(), "Sync Deploy Status"))
}

#[test]
fn command_refs_name_the_module_and_the_command() {
    assert_eq!(command_ref(&module(), &sync()), "acme.deploy/sync");
    assert_eq!(
        split_command_ref(" acme.deploy/sync "),
        Some((module(), sync()))
    );
    assert_eq!(split_command_ref("acme.deploy"), None);
    assert_eq!(split_command_ref("Acme/sync"), None);
    assert_eq!(split_command_ref("acme/sync/more"), None);
}

#[test]
fn shortcuts_are_kept_one_way_and_labelled_as_macos_shows_them() {
    let shortcut = KeyShortcut::parse("Shift+CMD+U").unwrap();
    assert_eq!(shortcut.as_str(), "shift+mod+u");
    assert_eq!(shortcut.label(), "⇧⌘U");
    assert_eq!(KeyShortcut::parse("mod+shift+u").unwrap(), shortcut);
    assert_eq!(
        KeyShortcut::parse("option+control+f5").unwrap().as_str(),
        "ctrl+alt+f5"
    );
    assert_eq!(
        KeyShortcut::parse("mod+return").unwrap().as_str(),
        "mod+enter"
    );
    assert_eq!(KeyShortcut::parse("mod+enter").unwrap().label(), "⌘↩");
    assert_eq!(KeyShortcut::parse("ctrl+/").unwrap().label(), "⌃/");
    assert_eq!(KeyShortcut::parse("alt+mod+up").unwrap().label(), "⌥⌘↑");
    assert_eq!(
        serde_json::to_value(&shortcut).unwrap(),
        json!("shift+mod+u")
    );
    let back: KeyShortcut = serde_json::from_value(json!("cmd+shift+u")).unwrap();
    assert_eq!(back, shortcut);
}

#[test]
fn shortcuts_that_could_type_or_are_not_keys_are_refused() {
    for (text, reason) in [
        ("", "it is empty"),
        ("u", "it needs `mod` or `ctrl`, so it never types text"),
        (
            "shift+alt+u",
            "it needs `mod` or `ctrl`, so it never types text",
        ),
        ("mod+mod+u", "it has `mod` twice"),
        ("mod+cmd+u", "it has `cmd` twice"),
        ("hyper+u", "`hyper` isn't a modifier"),
        ("mod+", "it has no key"),
        ("mod++u", "it has an empty part"),
        ("mod+escape", "`escape` isn't a key Bruk binds"),
        ("mod+f25", "`f25` isn't a key Bruk binds"),
        ("mod+é", "`é` isn't a key Bruk binds"),
    ] {
        let err = KeyShortcut::parse(text).unwrap_err();
        assert_eq!(err.reason, reason, "{text}");
    }
    assert!(serde_json::from_value::<KeyShortcut>(json!("k")).is_err());
}

#[test]
fn when_predicates_test_what_the_window_shows() {
    let run = context(View::WorkflowRun)
        .with_projects(true)
        .with_project(ProjectRef::new(7, "api"))
        .with_run_state(RunState::Running);
    let dashboard = context(View::Dashboard);

    let when = When::parse(r#"has_selected_project && view == "workflow_run""#).unwrap();
    assert!(when.matches(&run));
    assert!(!when.matches(&dashboard));

    let when = When::parse("!has_projects || run_state != 'running'").unwrap();
    assert!(!when.matches(&run));
    assert!(when.matches(&dashboard));

    // Without a run, no `run_state == …` holds, and every `run_state != …` does.
    assert!(!When::run_state(RunState::Paused).matches(&dashboard));
    assert!((!When::run_state(RunState::Paused)).matches(&dashboard));
    assert!(When::has_run().matches(&run));
    assert!(!When::has_run().matches(&dashboard));
}

#[test]
fn when_predicates_bind_not_then_and_then_or_and_keep_their_text() {
    let when =
        When::parse(r#"view == "inbox" || has_projects && !(has_run || view != "chat")"#).unwrap();
    assert_eq!(
        when.to_string(),
        r#"view == "inbox" || has_projects && !(has_run || view != "chat")"#
    );
    assert!(when.matches(&context(View::Inbox)));
    assert!(!when.matches(&context(View::Chat)));
    assert!(when.matches(&context(View::Chat).with_projects(true)));

    let built = When::has_selected_project()
        .and(When::view(View::WorkQueue).or(When::view(View::Workflows)));
    assert_eq!(
        built.to_string(),
        r#"has_selected_project && (view == "work_queue" || view == "workflows")"#
    );
    assert_eq!(When::parse(&built.to_string()).unwrap(), built);
    assert_eq!(!!When::has_run(), When::has_run());

    let json = serde_json::to_value(&built).unwrap();
    assert_eq!(
        json,
        json!(r#"has_selected_project && (view == "work_queue" || view == "workflows")"#)
    );
    let back: When = serde_json::from_value(json).unwrap();
    assert_eq!(back, built);
}

#[test]
fn when_predicates_with_unknown_names_or_bad_syntax_are_refused() {
    for (text, reason) in [
        ("", "it is empty"),
        (
            "has_projetcs",
            "`has_projetcs` isn't something Bruk knows; it knows `has_projects`, `has_selected_project`, `has_run`, `view` and `run_state`",
        ),
        (
            r#"view == "runs""#,
            "`view` is never \"runs\"; it is one of \"dashboard\", \"inbox\", \"machines\", \"work_queue\", \"workflows\", \"workflow_editor\", \"workflow_run\", \"project_settings\", \"register_project\", \"chat\", \"workspace\", \"run_history\"",
        ),
        (
            "view",
            "`view` has a value: compare it, as in `view == \"dashboard\"`",
        ),
        (
            "view == workflow_run",
            "`view` is compared with a quoted name",
        ),
        (
            r#"has_run == "yes""#,
            "`has_run` holds or doesn't: write `has_run` or `!has_run` rather than comparing it",
        ),
        ("(has_run", "a `(` is never closed"),
        ("has_run)", "it has `)` where it should end"),
        ("has_run &&", "it ends where a fact should be"),
        ("has_run & has_projects", "it has '&', which it can't read"),
        (r#"view == "inbox"#, "a quote (\") is never closed"),
    ] {
        let err = When::parse(text).unwrap_err();
        assert_eq!(err.reason, reason, "{text}");
    }
    assert!(serde_json::from_value::<When>(json!("view == 'nowhere'")).is_err());
}

#[test]
fn commands_apply_everywhere_until_they_say_where() {
    let command = CommandContribution::new(sync(), "Sync");
    assert!(command.applies(&context(View::Inbox)));
    let command = command.with_when(When::view(View::WorkQueue));
    assert!(!command.applies(&context(View::Inbox)));
    assert!(command.applies(&context(View::WorkQueue)));
}

#[test]
fn chrome_is_listed_in_the_manifest_only_when_there_is_some() {
    let empty = serde_json::to_value(ModuleManifest::new(module(), "Deploy Watch", "1")).unwrap();
    assert_eq!(empty["contributions"], json!({ "agent_providers": [] }));

    let full = manifest()
        .with_command(
            CommandContribution::new(CommandId::from_static("open"), "Open Dashboard")
                .with_description("Opens the deploy dashboard")
                .with_keyword("browser")
                .with_shortcut(KeyShortcut::parse("mod+shift+u").unwrap())
                .with_when(When::has_selected_project()),
        )
        .with_menu_item(MenuItemContribution::new(ModuleMenu::Run, sync()).with_title("Sync Now"))
        .with_toolbar_item(
            ToolbarItemContribution::menu(
                ToolbarItemId::from_static("deploys"),
                "Deploys",
                [
                    ToolbarMenuEntry::new(sync()),
                    ToolbarMenuEntry::new(CommandId::from_static("open")).with_title("Open"),
                ],
            )
            .with_icon(IconRef::Monogram { text: "D".into() })
            .with_when(When::view(View::WorkQueue)),
        )
        .with_statusbar_item(
            StatusBarItemContribution::new(StatusBarItemId::from_static("status"), "Deploys OK")
                .with_tooltip("All environments are up to date")
                .with_command(sync()),
        );
    full.validate().unwrap();
    assert!(full.contributions.has_chrome());
    assert_eq!(
        full.contributions.command("open").unwrap().title,
        "Open Dashboard"
    );
    let json = serde_json::to_value(&full).unwrap();
    assert_eq!(
        json["contributions"],
        json!({
            "agent_providers": [],
            "commands": [
                { "id": "sync", "title": "Sync Deploy Status" },
                {
                    "id": "open",
                    "title": "Open Dashboard",
                    "description": "Opens the deploy dashboard",
                    "keywords": ["browser"],
                    "shortcut": "shift+mod+u",
                    "when": "has_selected_project",
                },
            ],
            "menu_items": [{ "menu": "run", "command": "sync", "title": "Sync Now" }],
            "toolbar_items": [{
                "id": "deploys",
                "title": "Deploys",
                "icon": { "kind": "monogram", "text": "D" },
                "action": {
                    "kind": "menu",
                    "entries": [{ "command": "sync" }, { "command": "open", "title": "Open" }],
                },
                "when": "view == \"work_queue\"",
            }],
            "statusbar_items": [{
                "id": "status",
                "text": "Deploys OK",
                "tooltip": "All environments are up to date",
                "command": "sync",
            }],
        })
    );
    let back: ModuleManifest = serde_json::from_value(json).unwrap();
    assert_eq!(back, full);
}

#[test]
fn validate_refuses_chrome_that_runs_unknown_commands_or_repeats_itself() {
    let message = |manifest: ModuleManifest| manifest.validate().unwrap_err().to_string();

    assert_eq!(
        message(manifest().with_command(CommandContribution::new(sync(), "Again"))),
        "module `acme.deploy` lists command `sync` more than once"
    );
    assert_eq!(
        message(manifest().with_menu_item(MenuItemContribution::new(
            ModuleMenu::Project,
            CommandId::from_static("missing")
        ))),
        "module `acme.deploy`: its Project menu item runs the command `missing`, which it doesn't list"
    );
    assert_eq!(
        message(
            manifest()
                .with_menu_item(MenuItemContribution::new(ModuleMenu::View, sync()))
                .with_menu_item(MenuItemContribution::new(ModuleMenu::View, sync()))
        ),
        "module `acme.deploy`: its View menu item runs `sync`, as another item of that menu does"
    );
    // The same command may have an item in each menu.
    manifest()
        .with_menu_item(MenuItemContribution::new(ModuleMenu::View, sync()))
        .with_menu_item(MenuItemContribution::new(ModuleMenu::Run, sync()))
        .validate()
        .unwrap();
    assert_eq!(
        message(
            manifest().with_toolbar_item(ToolbarItemContribution::button(
                ToolbarItemId::from_static("go"),
                "Go",
                CommandId::from_static("missing")
            ))
        ),
        "module `acme.deploy`: its toolbar item `go` runs the command `missing`, which it doesn't list"
    );
    assert_eq!(
        message(manifest().with_toolbar_item(ToolbarItemContribution::menu(
            ToolbarItemId::from_static("go"),
            "Go",
            []
        ))),
        "module `acme.deploy`: its toolbar item `go` opens a menu with nothing in it"
    );
    let button = || ToolbarItemContribution::button(ToolbarItemId::from_static("go"), "Go", sync());
    assert_eq!(
        message(
            manifest()
                .with_toolbar_item(button())
                .with_toolbar_item(button())
        ),
        "module `acme.deploy`: its toolbar item `go` is listed more than once"
    );
    assert_eq!(
        message(
            manifest().with_statusbar_item(
                StatusBarItemContribution::new(StatusBarItemId::from_static("s"), "OK")
                    .with_command(CommandId::from_static("missing"))
            )
        ),
        "module `acme.deploy`: its status bar item `s` runs the command `missing`, which it doesn't list"
    );
    let shortcut = || KeyShortcut::parse("mod+shift+u").unwrap();
    assert_eq!(
        message(
            ModuleManifest::new(module(), "Deploy Watch", "1")
                .with_command(CommandContribution::new(sync(), "Sync").with_shortcut(shortcut()))
                .with_command(
                    CommandContribution::new(CommandId::from_static("open"), "Open")
                        .with_shortcut(shortcut())
                )
        ),
        "module `acme.deploy`: its command `open` asks for ⇧⌘U, which another of its commands asks for"
    );
}

#[test]
fn validate_refuses_missing_long_or_multiline_titles_and_bad_icons() {
    let message = |manifest: ModuleManifest| manifest.validate().unwrap_err().to_string();
    assert_eq!(
        message(
            ModuleManifest::new(module(), "D", "1")
                .with_command(CommandContribution::new(sync(), " "))
        ),
        "module `acme.deploy`: its command `sync` has no title"
    );
    assert_eq!(
        message(
            ModuleManifest::new(module(), "D", "1").with_command(CommandContribution::new(
                sync(),
                "x".repeat(MAX_TITLE_LEN + 1)
            ))
        ),
        "module `acme.deploy`: its command `sync` has a title longer than 60 characters"
    );
    assert_eq!(
        message(
            manifest().with_statusbar_item(StatusBarItemContribution::new(
                StatusBarItemId::from_static("s"),
                "two\nlines"
            ))
        ),
        "module `acme.deploy`: its status bar item `s` has a text of more than one line"
    );
    assert_eq!(
        message(
            manifest().with_statusbar_item(StatusBarItemContribution::new(
                StatusBarItemId::from_static("s"),
                "x".repeat(MAX_STATUS_TEXT_LEN + 1)
            ))
        ),
        "module `acme.deploy`: its status bar item `s` has a text longer than 40 characters"
    );
    assert_eq!(
        message(
            manifest().with_toolbar_item(
                ToolbarItemContribution::button(ToolbarItemId::from_static("go"), "Go", sync())
                    .with_icon(IconRef::Monogram { text: "ABC".into() })
            )
        ),
        "module `acme.deploy`: its toolbar item `go` has a monogram that isn't one or two letters"
    );
    assert_eq!(
        message(
            manifest().with_toolbar_item(
                ToolbarItemContribution::button(ToolbarItemId::from_static("go"), "Go", sync())
                    .with_icon(IconRef::SvgTemplate {
                        svg: "<png/>".into()
                    })
            )
        ),
        "module `acme.deploy`: its toolbar item `go` has an SVG icon that isn't SVG markup"
    );
}

#[test]
fn requests_and_outcomes_cross_the_boundary_as_data() {
    let request = CommandRequest::new(
        sync(),
        CommandSource::StatusBar,
        context(View::WorkflowRun)
            .with_projects(true)
            .with_project(ProjectRef::new(3, "api"))
            .with_run_state(RunState::NeedsApproval),
    );
    let json = serde_json::to_value(&request).unwrap();
    assert_eq!(
        json,
        json!({
            "command": "sync",
            "source": "status_bar",
            "context": {
                "view": "workflow_run",
                "has_projects": true,
                "project": { "id": 3, "name": "api" },
                "run_state": "needs_approval",
            },
        })
    );
    assert_eq!(
        serde_json::from_value::<CommandRequest>(json).unwrap(),
        request
    );
    let outcome = CommandOutcome::done().with_message("Synced.");
    assert_eq!(
        serde_json::to_value(&outcome).unwrap(),
        json!({ "message": "Synced." })
    );
    assert_eq!(
        serde_json::from_value::<CommandOutcome>(json!({})).unwrap(),
        CommandOutcome::done()
    );
}
