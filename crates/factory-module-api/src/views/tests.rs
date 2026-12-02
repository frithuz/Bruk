use serde_json::json;

use super::*;
use crate::{
    CommandId, ModuleManifest, StatusBarItemId, StepTypeId,
    commands::{CommandContext, SelectedStep, StatusBarItemContribution, View, When},
    steps::StepKind,
};

fn sample() -> ViewDocument {
    ViewDocument::new()
        .with_node(Text::new("Deploys").with_style(TextStyle::Heading))
        .with_node(Badge::new("Healthy").with_tone(Tone::Success))
        .with_node(
            Stack::horizontal()
                .with_child(
                    Metrics::new()
                        .with_item(Metric::new("Coverage", "87.4%").with_detail("+1.2%"))
                        .with_item(Metric::new("Failures", "0").with_tone(Tone::Success)),
                )
                .with_child(ViewNode::Divider),
        )
        .with_node(
            KeyValueList::new()
                .with_item(KeyValue::new("Production", "v1.4.2").with_monospace(true))
                .with_item(KeyValue::new("Staging", "v1.5.0-rc.1").with_tone(Tone::Warning)),
        )
        .with_node(
            Table::new([
                TableColumn::new("File"),
                TableColumn::new("Lines").with_align(ColumnAlign::Trailing),
            ])
            .with_row(TableRow::new(["src/lib.rs", "92%"]))
            .with_row(TableRow::new(["src/main.rs", "40%"]).with_tone(Tone::Error))
            .with_empty_text("No files"),
        )
        .with_node(ProgressBar::new("Uploading", 3, 5).with_detail("3 of 5 files"))
        .with_node(ProgressBar::indeterminate("Waiting for CI"))
        .with_node(Callout::new(Tone::Warning, "Staging is behind").with_body("By 3 commits."))
        .with_node(Markdown::new("**Bold** and [a link](https://example.com)"))
        .with_node(CodeBlock::new("cargo test").with_language("sh"))
        .with_node(Toggle::new("watch", "Watch this branch", true))
        .with_node(Button::new("sync", "Sync Now").with_style(ButtonStyle::Primary))
        .with_node(
            Select::new(
                "env",
                "Environment",
                [
                    SelectChoice::new("prod", "Production"),
                    SelectChoice::new("staging", "Staging"),
                ],
            )
            .with_selected("prod"),
        )
}

#[test]
fn a_document_serializes_as_tagged_nodes_and_back() {
    let document = sample();
    document.validate().unwrap();
    let json = serde_json::to_value(&document).unwrap();
    assert_eq!(
        json["nodes"][0],
        json!({ "kind": "text", "text": "Deploys", "style": "heading" })
    );
    assert_eq!(
        json["nodes"][1],
        json!({ "kind": "badge", "text": "Healthy", "tone": "success" })
    );
    assert_eq!(json["nodes"][2]["kind"], "stack");
    assert_eq!(json["nodes"][2]["axis"], "horizontal");
    assert_eq!(
        json["nodes"][2]["children"][1],
        json!({ "kind": "divider" })
    );
    assert_eq!(
        json["nodes"][5],
        json!({
            "kind": "progress_bar",
            "label": "Uploading",
            "completed": 3,
            "total": 5,
            "detail": "3 of 5 files"
        })
    );
    assert_eq!(
        json["nodes"][10],
        json!({ "kind": "toggle", "action_id": "watch", "label": "Watch this branch", "on": true })
    );
    let back: ViewDocument = serde_json::from_value(json).unwrap();
    assert_eq!(back, document);
}

#[test]
fn nodes_written_by_hand_take_their_defaults() {
    let document: ViewDocument = serde_json::from_value(json!({
        "nodes": [
            { "kind": "text", "text": "Hello" },
            { "kind": "stack", "children": [{ "kind": "divider" }] },
            { "kind": "callout", "title": "Heads up" },
            { "kind": "button", "action_id": "go", "label": "Go" },
            { "kind": "progress_bar", "label": "Working" }
        ]
    }))
    .unwrap();
    document.validate().unwrap();
    assert_eq!(document.nodes[0], Text::new("Hello").into());
    assert!(matches!(
        &document.nodes[1],
        ViewNode::Stack(Stack { axis: Axis::Vertical, children }) if children.len() == 1
    ));
    assert!(matches!(
        &document.nodes[2],
        ViewNode::Callout(Callout { tone: Tone::Neutral, body, .. }) if body.is_empty()
    ));
    assert!(matches!(
        &document.nodes[4],
        ViewNode::ProgressBar(progress) if progress.fraction().is_none()
    ));
    let empty: ViewDocument = serde_json::from_value(json!({})).unwrap();
    assert!(empty.is_empty());
    empty.validate().unwrap();
}

#[test]
fn a_progress_bar_knows_how_far_it_is() {
    assert_eq!(ProgressBar::new("a", 1, 4).fraction(), Some(0.25));
    assert_eq!(ProgressBar::new("a", 0, 0).fraction(), Some(1.0));
    assert_eq!(ProgressBar::indeterminate("a").fraction(), None);
}

fn error(document: ViewDocument) -> String {
    document.validate().unwrap_err().to_string()
}

#[test]
fn validate_names_where_a_document_goes_wrong() {
    assert_eq!(
        error(ViewDocument::new().with_node(Button::new("Go Now", "Go"))),
        "nodes[0] (a button) has the action id `Go Now`, which isn't an id (lowercase letters, digits, '.', '-' and '_')"
    );
    assert_eq!(
        error(
            ViewDocument::new()
                .with_node(Button::new("go", "Go"))
                .with_node(Stack::vertical().with_child(Toggle::new("go", "Go too", false)))
        ),
        "nodes[1].children[0] (a toggle) uses the action id `go`, as another control of the view does"
    );
    assert_eq!(
        error(ViewDocument::new().with_node(Button::new("go", "  "))),
        "nodes[0] (a button) has no label"
    );
    assert_eq!(
        error(ViewDocument::new().with_node(Badge::new("two\nlines"))),
        "nodes[0] (a badge) has a text of more than one line"
    );
    assert_eq!(
        error(
            ViewDocument::new().with_node(
                Table::new([TableColumn::new("A"), TableColumn::new("B")])
                    .with_row(TableRow::new(["only one"]))
            )
        ),
        "nodes[0] (a table) has 1 cells in row 0, for 2 columns"
    );
    assert_eq!(
        error(ViewDocument::new().with_node(Table::new([]))),
        "nodes[0] (a table) has no columns"
    );
    assert_eq!(
        error(ViewDocument::new().with_node(ProgressBar::new("Copying", 6, 5))),
        "nodes[0] (a progress bar) has completed 6 of a total of 5"
    );
    assert_eq!(
        error(ViewDocument::new().with_node(Select::new("env", "Environment", []))),
        "nodes[0] (a pop-up menu) has no options"
    );
    assert_eq!(
        error(ViewDocument::new().with_node(Select::new(
            "env",
            "Environment",
            [
                SelectChoice::new("a", "A"),
                SelectChoice::new("a", "Also A")
            ]
        ))),
        "nodes[0] (a pop-up menu) has the option `a` more than once"
    );
    assert_eq!(
        error(ViewDocument::new().with_node(
            Select::new("env", "Environment", [SelectChoice::new("a", "A")]).with_selected("b")
        )),
        "nodes[0] (a pop-up menu) shows `b`, which isn't one of its options"
    );
    assert_eq!(
        error(ViewDocument::new().with_node(CodeBlock::new("x".repeat(MAX_VIEW_TEXT_LEN + 1)))),
        format!("nodes[0] (a code block) has a code longer than {MAX_VIEW_TEXT_LEN} bytes")
    );
}

#[test]
fn validate_keeps_documents_to_a_size_bruk_can_draw() {
    let mut nested = ViewNode::from(Text::new("deep"));
    for _ in 0..MAX_VIEW_DEPTH {
        nested = Stack::vertical().with_child(nested).into();
    }
    let too_deep = ViewDocument::new().with_node(nested);
    assert!(error(too_deep).ends_with(&format!(
        "is nested deeper than the {MAX_VIEW_DEPTH} levels a view may have"
    )));

    let crowded =
        ViewDocument::new().with_nodes((0..=MAX_VIEW_NODES).map(|i| Text::new(i.to_string())));
    assert_eq!(
        error(crowded),
        format!(
            "nodes[{MAX_VIEW_NODES}] (a text) is past the {MAX_VIEW_NODES} nodes a view may have"
        )
    );

    let long_table = Table::new([TableColumn::new("A")])
        .with_rows((0..=MAX_TABLE_ROWS).map(|i| TableRow::new([i.to_string()])));
    assert!(error(ViewDocument::new().with_node(long_table)).contains("rows a table may have"));
}

fn action(id: &str, value: ViewActionValue) -> ViewAction {
    ViewAction::new(
        ViewId::from_static("status"),
        id,
        value,
        CommandContext::new(View::Dashboard),
    )
}

#[test]
fn check_action_takes_only_what_the_document_offers() {
    let document = sample().with_node(Button::new("off", "Disabled").with_disabled(true));
    document
        .check_action(&action("sync", ViewActionValue::Press))
        .unwrap();
    document
        .check_action(&action("watch", ViewActionValue::Toggle { on: false }))
        .unwrap();
    document
        .check_action(&action(
            "env",
            ViewActionValue::Select {
                value: "staging".into(),
            },
        ))
        .unwrap();

    let refused = |id: &str, value: ViewActionValue| {
        document
            .check_action(&action(id, value))
            .unwrap_err()
            .to_string()
    };
    assert_eq!(
        refused("gone", ViewActionValue::Press),
        "action `gone` names no control the view shows"
    );
    assert_eq!(
        refused("off", ViewActionValue::Press),
        "action `off` names a control that is disabled"
    );
    assert_eq!(
        refused("sync", ViewActionValue::Toggle { on: true }),
        "action `sync` doesn't fit the control, which is a button"
    );
    assert_eq!(
        refused(
            "env",
            ViewActionValue::Select {
                value: "moon".into()
            }
        ),
        "action `env` chooses `moon`, which isn't one of its options"
    );
    let control = document.control("env").unwrap();
    assert_eq!(control.label(), "Environment");
    assert_eq!(control.action_id(), "env");
}

#[test]
fn actions_and_outcomes_serialize_with_tagged_values() {
    let json = serde_json::to_value(action(
        "env",
        ViewActionValue::Select {
            value: "prod".into(),
        },
    ))
    .unwrap();
    assert_eq!(json["view_id"], "status");
    assert_eq!(json["value"], json!({ "kind": "select", "value": "prod" }));
    assert_eq!(json["context"]["view"], "dashboard");
    let back: ViewAction = serde_json::from_value(json).unwrap();
    assert_eq!(back.action_id, "env");

    let outcome = ViewActionOutcome::render(ViewDocument::new().with_node(Text::new("Done")))
        .with_message("Synced.");
    let back: ViewActionOutcome =
        serde_json::from_value(serde_json::to_value(&outcome).unwrap()).unwrap();
    assert_eq!(back, outcome);
    assert_eq!(ViewActionOutcome::refresh().document, None);
}

fn manifest() -> ModuleManifest {
    ModuleManifest::new(
        ModuleId::from_static("acme.deploy"),
        "Deploy Watch",
        "1.0.0",
    )
    .with_view(ViewContribution::new(
        ViewId::from_static("status"),
        "Deploys",
    ))
}

#[test]
fn views_are_listed_in_the_manifest_only_when_there_are_some() {
    let listed = manifest().with_statusbar_item(
        StatusBarItemContribution::new(StatusBarItemId::from_static("deploys"), "Deploys OK")
            .with_view(ViewId::from_static("status")),
    );
    listed.validate().unwrap();
    let json = serde_json::to_value(&listed).unwrap();
    assert_eq!(
        json["contributions"]["views"],
        json!([{ "id": "status", "title": "Deploys" }])
    );
    assert_eq!(
        json["contributions"]["statusbar_items"][0]["view"],
        "status"
    );
    let back: ModuleManifest = serde_json::from_value(json).unwrap();
    assert_eq!(back, listed);
    assert!(!back.contributions.is_empty());
    assert_eq!(back.contributions.view("status").unwrap().title, "Deploys");

    let plain = ModuleManifest::new(ModuleId::from_static("acme.plain"), "Plain", "1");
    assert!(
        !serde_json::to_value(plain).unwrap()["contributions"]
            .as_object()
            .unwrap()
            .contains_key("views")
    );
}

#[test]
fn validate_refuses_views_that_are_not_right() {
    let twice = manifest().with_view(ViewContribution::new(
        ViewId::from_static("status"),
        "Again",
    ));
    assert_eq!(
        twice.validate().unwrap_err().to_string(),
        "module `acme.deploy`: its view `status` is listed more than once"
    );
    let untitled = ModuleManifest::new(ModuleId::from_static("acme.deploy"), "Deploy Watch", "1")
        .with_view(ViewContribution::new(ViewId::from_static("status"), " "));
    assert_eq!(
        untitled.validate().unwrap_err().to_string(),
        "module `acme.deploy`: its view `status` has no title"
    );
    let long = ModuleManifest::new(ModuleId::from_static("acme.deploy"), "Deploy Watch", "1")
        .with_view(ViewContribution::new(
            ViewId::from_static("status"),
            "x".repeat(MAX_VIEW_TITLE_LEN + 1),
        ));
    assert!(matches!(
        long.validate(),
        Err(ManifestError::InvalidView { .. })
    ));

    let unknown = manifest().with_statusbar_item(
        StatusBarItemContribution::new(StatusBarItemId::from_static("deploys"), "Deploys OK")
            .with_view(ViewId::from_static("history")),
    );
    assert_eq!(
        unknown.validate().unwrap_err().to_string(),
        "module `acme.deploy`: its status bar item `deploys` opens the view `history`, which it doesn't list"
    );

    let both = manifest()
        .with_command(crate::commands::CommandContribution::new(
            CommandId::from_static("sync"),
            "Sync",
        ))
        .with_statusbar_item(
            StatusBarItemContribution::new(StatusBarItemId::from_static("deploys"), "Deploys OK")
                .with_command(CommandId::from_static("sync"))
                .with_view(ViewId::from_static("status")),
        );
    assert_eq!(
        both.validate().unwrap_err().to_string(),
        "module `acme.deploy`: its status bar item `deploys` both runs a command and opens a view; it can do one"
    );
}

#[test]
fn places_are_listed_in_the_manifest_only_when_there_are_some() {
    let status = || ViewId::from_static("status");
    let listed = manifest()
        .with_sidebar_section(SidebarSectionContribution::new(status()).with_collapsed(true))
        .with_run_tab(RunTabContribution::new(status()).with_when(When::parse("has_run").unwrap()))
        .with_inspector_panel(
            InspectorPanelContribution::new(status())
                .with_step_kind(StepKind::AgentTask)
                .with_step_kind(StepKind::module(
                    ModuleId::from_static("acme.chat"),
                    StepTypeId::from_static("post"),
                )),
        );
    listed.validate().unwrap();
    assert!(listed.contributions.has_view_places());
    let json = serde_json::to_value(&listed).unwrap();
    assert_eq!(
        json["contributions"]["sidebar_sections"],
        json!([{ "view": "status", "collapsed": true }])
    );
    assert_eq!(
        json["contributions"]["run_tabs"],
        json!([{ "view": "status", "when": "has_run" }])
    );
    assert_eq!(
        json["contributions"]["inspector_panels"],
        json!([{ "view": "status", "step_kinds": ["agent_task", "acme.chat/post"] }])
    );
    let back: ModuleManifest = serde_json::from_value(json).unwrap();
    assert_eq!(back, listed);

    // A panel for every step, written by hand, and a manifest with no places at all.
    let by_hand: InspectorPanelContribution =
        serde_json::from_value(json!({ "view": "status" })).unwrap();
    assert!(by_hand.step_kinds.is_empty());
    let plain = manifest();
    assert!(!plain.contributions.has_view_places());
    let json = serde_json::to_value(plain).unwrap();
    for key in ["sidebar_sections", "run_tabs", "inspector_panels"] {
        assert!(
            !json["contributions"].as_object().unwrap().contains_key(key),
            "{key}"
        );
    }
    let places_only = ModuleManifest::new(ModuleId::from_static("acme.tab"), "Tab", "1")
        .with_run_tab(RunTabContribution::new(status()));
    assert!(!places_only.contributions.is_empty());
}

#[test]
fn validate_refuses_places_that_show_views_the_module_doesnt_list_or_show_them_twice() {
    let status = || ViewId::from_static("status");
    let history = || ViewId::from_static("history");
    let cases = [
        (
            manifest().with_sidebar_section(SidebarSectionContribution::new(history())),
            "module `acme.deploy`: its sidebar section `history` opens the view `history`, which it doesn't list",
        ),
        (
            manifest().with_run_tab(RunTabContribution::new(history())),
            "module `acme.deploy`: its run tab `history` opens the view `history`, which it doesn't list",
        ),
        (
            manifest().with_inspector_panel(InspectorPanelContribution::new(history())),
            "module `acme.deploy`: its inspector panel `history` opens the view `history`, which it doesn't list",
        ),
        (
            manifest()
                .with_run_tab(RunTabContribution::new(status()))
                .with_run_tab(RunTabContribution::new(status())),
            "module `acme.deploy`: its view `status` is in more than one run tab",
        ),
        (
            manifest().with_inspector_panel(
                InspectorPanelContribution::new(status())
                    .with_step_kinds([StepKind::ShellCommand, StepKind::ShellCommand]),
            ),
            "module `acme.deploy`: its view `status` lists the step kind `shell_command` more than once for its inspector panel",
        ),
    ];
    for (manifest, message) in cases {
        assert_eq!(manifest.validate().unwrap_err().to_string(), message);
    }

    // One view may show in several places at once.
    manifest()
        .with_sidebar_section(SidebarSectionContribution::new(status()))
        .with_run_tab(RunTabContribution::new(status()))
        .with_inspector_panel(InspectorPanelContribution::new(status()))
        .with_statusbar_item(
            StatusBarItemContribution::new(StatusBarItemId::from_static("deploys"), "Deploys")
                .with_view(status()),
        )
        .validate()
        .unwrap();
}

#[test]
fn an_inspector_panel_is_for_the_kinds_of_step_it_names() {
    let post = StepKind::module(
        ModuleId::from_static("acme.chat"),
        StepTypeId::from_static("post"),
    );
    let every = InspectorPanelContribution::new(ViewId::from_static("cost"));
    assert!(every.is_for(Some(&StepKind::AgentTask)));
    assert!(every.is_for(Some(&post)));
    assert!(every.is_for(None));

    let agents = every.clone().with_step_kind(StepKind::AgentTask);
    assert!(agents.is_for(Some(&StepKind::AgentTask)));
    assert!(!agents.is_for(Some(&StepKind::ShellCommand)));
    assert!(!agents.is_for(Some(&post)));
    assert!(!agents.is_for(None));

    let posts = every.with_step_kind(post.clone());
    assert!(posts.is_for(Some(&post)));
    assert!(!posts.is_for(Some(&StepKind::AgentTask)));
}

#[test]
fn the_selected_step_comes_with_what_the_window_shows() {
    let plain = CommandContext::new(View::WorkflowRun);
    assert!(
        !serde_json::to_value(&plain)
            .unwrap()
            .as_object()
            .unwrap()
            .contains_key("step")
    );
    let context = plain.with_step(
        SelectedStep::new("implement", "Implement")
            .with_kind(StepKind::AgentTask)
            .with_number(3),
    );
    let json = serde_json::to_value(&context).unwrap();
    assert_eq!(
        json["step"],
        json!({ "id": "implement", "name": "Implement", "kind": "agent_task", "number": 3 })
    );
    let back: CommandContext = serde_json::from_value(json).unwrap();
    assert_eq!(back, context);

    // A step of a workflow, in the Workflow Editor, has no number; one of an old run, no id.
    let editor: SelectedStep = serde_json::from_value(json!({ "name": "Plan" })).unwrap();
    assert_eq!(editor.id, "");
    assert_eq!(editor.kind, None);
    assert_eq!(editor.number, None);
    let request = ViewRequest::new(ViewId::from_static("cost"), context.clone());
    assert_eq!(
        request.context.step.as_ref().map(|step| step.id.as_str()),
        Some("implement")
    );
}

#[test]
fn view_refs_name_the_module_and_the_view() {
    assert_eq!(
        view_ref(
            &ModuleId::from_static("acme.deploy"),
            &ViewId::from_static("status")
        ),
        "acme.deploy/status"
    );
    assert!(is_action_id("sync-now"));
    assert!(!is_action_id("Sync"));
}
