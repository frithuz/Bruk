//! The pieces `factory-ui-kit` shares for long text (BRUK-231), each laid out on its own in a
//! headless app: a text in a row shrinks before it wraps or cuts, a label and value row keeps its
//! label on one line and wraps its value, a monospace block keeps each line whole and scrolls
//! sideways, and a wrapping one wraps its lines and scrolls sideways only to a run that can't, a
//! text split into paragraphs for it.

use factory_ui_kit::long_text::{
    TextInRow, label_value_row, mono_block, paragraphs, wrapping_mono_block,
};
use nsh_core::{EllipsizeMode, element::Root, prelude::*};
use nsh_engine::EngineConfig;
use nsh_testing::Headless;

#[allow(unused_imports)]
use crate::common::*;

const MESSAGE: &str = "Needs setup: Could not resolve workflow 'Triage' for 'wrap-api'";
const PATH: &str = "~/Projects/acme/services/billing-api/config/production.yaml";
const HASH: &str =
    "sha512-Zq3X0v9c8mD7kP2rT5wY1uB4nE6aH0jL3sG9fQ2xV8bN7mK1pR5tW4yU6iO0eA3dC9gF2hJ8lS7zX1cV5bN==";
const DIGEST: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855e3b0c44298fc1c149afbf4c8996fb924";
const OUTPUT: &str =
    "warning: unused import in crates/factory-runner/src/steps/agent.rs, remove it or allow it";

/// Each sample in a box of its own, `width` wide, under the test id `id`.
fn sample(id: &str, width: f32, content: impl IntoElement) -> impl IntoElement {
    view().test_id(id).w(px(width)).child(content)
}

/// A row as the screens draw them: a short text beside the one a sample is about.
fn row(content: impl IntoElement) -> View {
    view()
        .flex_row()
        .items_start()
        .gap(px(8.0))
        .child(text("Status").flex_shrink_0())
        .child(content)
}

/// The samples, in a window: nsh shows only what an app's windows hold.
#[component]
fn Samples() -> impl IntoElement {
    nsh_core::element::desktop::window()
        .id("samples")
        .content(samples_content)
}

fn samples_content() -> impl IntoElement {
    view()
        .gap(px(16.0))
        .child(sample(
            "plain",
            240.0,
            row(text(MESSAGE).truncate().test_id("plain-text")),
        ))
        .child(sample(
            "wrap",
            240.0,
            row(text(MESSAGE).shrink_and_wrap().test_id("wrap-text")),
        ))
        .child(sample(
            "tail",
            240.0,
            row(text(MESSAGE).shrink_and_truncate().test_id("tail-text")),
        ))
        .child(sample(
            "middle",
            240.0,
            row(text(PATH)
                .shrink_and_truncate_middle()
                .test_id("middle-text")),
        ))
        .child(sample(
            "inspector",
            260.0,
            view()
                .gap(px(8.0))
                .child(label_value_row("Blocked by", text(MESSAGE)))
                .child(label_value_row("Workflow", text("Triage")).mono()),
        ))
        .child(sample(
            "settings-wide",
            600.0,
            label_value_row("Working directory", text(PATH)).label_width(148.0),
        ))
        .child(sample(
            "settings-narrow",
            240.0,
            view()
                .gap(px(8.0))
                .child(label_value_row("Working directory", text(PATH)).label_width(148.0))
                .child(label_value_row("Host", text("build-01")).label_width(148.0)),
        ))
        .child(sample(
            "mono",
            200.0,
            view().overflow_hidden().child(
                mono_block(
                    view()
                        .child(view().test_id("mono-hash-line").child(text(HASH)))
                        .child(
                            view()
                                .test_id("mono-short-line")
                                .bg(rgb(0xE6FFEC))
                                .child(text("+ lockfileVersion: 9")),
                        ),
                )
                .test_id("mono-block"),
            ),
        ))
        .child(sample(
            "wrapping",
            260.0,
            view().overflow_hidden().child(
                wrapping_mono_block(
                    4.0,
                    [
                        view()
                            .flex_row()
                            .items_start()
                            .gap(px(8.0))
                            .child(text("WARN").flex_shrink_0())
                            .child(text(OUTPUT).shrink_and_wrap().test_id("wrapping-output"))
                            .child(
                                text("+1 \u{2212}0")
                                    .flex_shrink_0()
                                    .test_id("wrapping-suffix"),
                            )
                            .into_element(),
                        text(DIGEST).test_id("wrapping-hash").into_element(),
                        text("ok").test_id("wrapping-short").into_element(),
                    ],
                )
                .test_id("wrapping-block"),
            ),
        ))
}

fn start() -> App {
    let mut config = EngineConfig::new(Root::new::<Samples>(|| ()));
    on_a_mac(&mut config);
    config.viewport = Size::new(px(800.0), px(1200.0));
    config.clock = manual_clock();
    let mut app = App::new(Headless::start(config).unwrap());
    app.wait_for("id:mono-block").unwrap();
    app
}

/// Plain `.truncate()` in a row cuts nothing: the text keeps its whole width and runs past its
/// row. Each helper shrinks the text to the room its row leaves it first, then wraps it, or cuts
/// it at its end or in its middle.
#[test]
fn a_text_in_a_row_shrinks_before_it_wraps_or_is_cut() {
    let app = start();
    let layout = Layout::of(app.screen());

    assert!(
        layout.edges("id:plain-text").right > layout.edges("id:plain").right,
        "{:?} {:?}",
        layout.edges("id:plain-text"),
        layout.edges("id:plain")
    );

    layout.assert_inside("id:wrap-text", "id:wrap");
    layout.assert_wraps("id:wrap-text");

    for (text, around) in [("id:tail-text", "id:tail"), ("id:middle-text", "id:middle")] {
        layout.assert_inside(text, around);
        assert_eq!(layout.lines(text), 1, "{text}");
        assert!(layout.edges(text).width() > 100.0, "{text}");
    }
    let ellipsis = |selector: &str| {
        let id = app.screen().id(selector).unwrap();
        let node = app
            .screen()
            .layout_nodes()
            .into_iter()
            .find(|node| node.id == id)
            .unwrap();
        let text = node.text.unwrap().text;
        (text.max_lines, text.ellipsize)
    };
    assert_eq!(ellipsis("id:tail-text"), (1, EllipsizeMode::Tail));
    assert_eq!(ellipsis("id:middle-text"), (1, EllipsizeMode::Middle));
}

/// In an inspector, a label and value row keeps its label on one line and wraps a long value
/// beside it inside its box, level with the label, and a short value sits at the right edge.
#[test]
fn a_label_and_value_row_wraps_its_value_beside_its_label() {
    let app = start();
    let layout = Layout::of(app.screen());
    let inside = |selector: &str| format!("id:inspector >> {selector}");
    let (label, value) = (
        inside("text:Blocked by"),
        inside(&format!("text:{MESSAGE}")),
    );

    layout.assert_one_line(&label);
    layout.assert_wraps(&value);
    layout.assert_inside(&value, "id:inspector");
    assert!(layout.edges(&value).left >= layout.edges(&label).right);
    assert_eq!(layout.edges(&value).top, layout.edges(&label).top);

    let (short_label, short) = (inside("text:Workflow"), inside("text:Triage"));
    layout.assert_one_line(&short);
    assert!(layout.edges(&short).left > layout.edges(&short_label).right);
    assert_eq!(
        layout.edges(&short).right,
        layout.edges("id:inspector").right
    );
    let mono = app.screen().span_style(&inside("text:/^Triage$/")).unwrap();
    assert!(mono.font_family.is_some());
}

/// With a label column, the labels line up in a column as wide as asked where the row has room,
/// and each value starts after it. In a narrow row the column takes a third of the row, but never
/// less than its label needs to stay on one line, and the value wraps in the rest.
#[test]
fn a_label_column_gives_up_room_in_a_narrow_row() {
    let app = start();
    let layout = Layout::of(app.screen());

    let wide = |selector: &str| format!("id:settings-wide >> {selector}");
    let (label, value) = (
        wide("text:Working directory"),
        wide(&format!("text:{PATH}")),
    );
    assert_eq!(layout.edges(&label).width(), 148.0);
    assert_eq!(layout.edges(&value).left, layout.edges(&label).left + 158.0);
    layout.assert_one_line(&value);

    let narrow = |selector: &str| format!("id:settings-narrow >> {selector}");
    let (label, value) = (
        narrow("text:Working directory"),
        narrow(&format!("text:{PATH}")),
    );
    layout.assert_one_line(&label);
    assert!(layout.edges(&label).width() < 148.0);
    layout.assert_inside(&value, "id:settings-narrow");
    layout.assert_wraps(&value);
    assert!(layout.edges(&value).left >= layout.edges(&label).right);

    let short_label = narrow("text:Host");
    layout.assert_one_line(&short_label);
    let third = (240.0 - 10.0) / 3.0;
    assert!(
        (layout.edges(&short_label).width() - third).abs() < 0.5,
        "{:?}",
        layout.edges(&short_label)
    );
}

/// A monospace block keeps a line with a long unbroken run on one line, whole, and scrolls
/// sideways to it, and a short line's background reaches as far as the long line.
#[test]
fn a_mono_block_keeps_each_line_whole_and_scrolls_sideways() {
    let app = start();
    let layout = Layout::of(app.screen());
    let hash = format!("text:{HASH}");

    layout.assert_one_line(&hash);
    layout.assert_inside("id:mono-block", "id:mono");
    assert!(layout.edges(&hash).right > layout.edges("id:mono-block").right);
    assert_eq!(
        layout.edges("id:mono-short-line").right,
        layout.edges("id:mono-hash-line").right
    );

    let screen = app.screen();
    let id = screen.id("id:mono-block").unwrap();
    let block = screen
        .layout_nodes()
        .into_iter()
        .find(|node| node.id == id)
        .unwrap();
    let scroll = block.scroll.expect("a scroll view");
    assert!(scroll.horizontal);
    let content = scroll.content_size.expect("its content is laid out");
    assert!(
        content.width.0 >= layout.edges(&hash).width(),
        "{content:?}"
    );
    assert!(screen.span_style(&hash).unwrap().font_family.is_some());
}

/// A wrapping monospace block wraps a long line at its width, beside a badge and a suffix that
/// keep theirs, and a line with a run too long to wrap stays one line, whole, for the block to
/// scroll sideways to, without making the other lines wrap any wider.
#[test]
fn a_wrapping_mono_block_wraps_its_lines_and_scrolls_to_a_run_that_cant() {
    let app = start();
    let layout = Layout::of(app.screen());

    layout.assert_wraps("id:wrapping-output");
    layout.assert_inside("id:wrapping-output", "id:wrapping-block");
    layout.assert_one_line("id:wrapping-suffix");
    layout.assert_inside("id:wrapping-suffix", "id:wrapping-block");
    layout.assert_one_line("text:WARN");
    layout.assert_one_line("id:wrapping-short");

    layout.assert_one_line("id:wrapping-hash");
    layout.assert_inside("id:wrapping-block", "id:wrapping");
    assert!(layout.edges("id:wrapping-hash").right > layout.edges("id:wrapping-block").right);

    let screen = app.screen();
    let id = screen.id("id:wrapping-block").unwrap();
    let block = screen
        .layout_nodes()
        .into_iter()
        .find(|node| node.id == id)
        .unwrap();
    let scroll = block.scroll.expect("a scroll view");
    assert!(scroll.horizontal);
    let content = scroll.content_size.expect("its content is laid out");
    assert!(
        content.width.0 >= layout.edges("id:wrapping-hash").width(),
        "{content:?}"
    );
    assert!(
        screen
            .span_style(&format!("text:{OUTPUT}"))
            .unwrap()
            .font_family
            .is_some()
    );
}

/// A text with line breaks splits into paragraphs for a wrapping monospace block, each with the
/// blank lines before it, which joined with line breaks are the text again, but for the blank lines
/// at its end.
#[test]
fn a_text_is_split_into_paragraphs_that_keep_the_blank_lines_before_them() {
    let license = "Copyright 2020\n\n\n----\nTITLE\n----\n\nPREAMBLE\nThe goals\n";
    assert_eq!(
        paragraphs(license),
        [
            "Copyright 2020",
            "\n\n----\nTITLE\n----",
            "\nPREAMBLE\nThe goals"
        ]
    );
    assert_eq!(paragraphs(license).join("\n"), license.trim_end());

    // Blank lines before the first paragraph stay with it, as do lines of spaces.
    assert_eq!(paragraphs("\n  \nOne\n  \nTwo"), ["\n  \nOne", "  \nTwo"]);
    assert_eq!(paragraphs("One line"), ["One line"]);
    assert_eq!(paragraphs(""), [""]);
}

mod runs {
    use super::*;
    use crate::run_page::{self as fixture, activity, change, route};
    use factory_store as store;
    use factory_ui_workflows::run_page::{run_page_view, view_menu_items};
    use factory_workflows::{
        RunExecutionState, WorkflowRunViewData,
        output::{Failure, StoragePause},
    };
    use nsh_core::element::desktop::{MenuItem, set_application_menu, window};
    use tempfile::TempDir;

    #[component]
    fn RunFrame() -> impl IntoElement {
        use factory_ui_kit::sidebar::SidebarSize;
        global::<SidebarSize>().set(SidebarSize::Large);
        factory_ui_kit::palette::Theme::default().apply(factory_app::tokens_for_appearance(
            &store::appearance_settings(),
        ));
        let mut items = view_menu_items(true);
        items.push(factory_ui_workflows::run_page::find_menu_item(true));
        items.push(
            MenuItem::new("Inspector")
                .shortcut("alt+mod+i")
                .on_select(store::toggle_workflow_run_inspector),
        );
        set_application_menu(vec![MenuItem::submenu("View", items)]);
        window()
            .id("layout")
            .content(|| factory_app::shell_with(run_page_view(), view))
    }

    fn frame(run: WorkflowRunViewData, scale: f32) -> (TempDir, App) {
        let dir = fixture::setup(run);
        let app = saved(&dir, "run-1".into(), scale);
        (dir, app)
    }

    fn saved(dir: &TempDir, run: String, scale: f32) -> App {
        let file = dir.path().join("factory.db");
        let mut app = start_window_with(
            Root::new::<RunFrame>(|| ()),
            move || {
                store::init_with_database_path(&file, factory_runner::LocalRunner);
                store::set_monospace_font_size(14);
                store::open_workflow_run_by_id(&run);
            },
            move |config| {
                config.environment.font_scale = scale;
                config.environment.reduce_motion = true;
            },
        );
        app.wait_for("id:rp-headline").unwrap();
        app
    }

    fn busy() -> WorkflowRunViewData {
        let mut run = change::edited_run();
        run.execution_state = RunExecutionState::Running;
        run.facts.ended_ms = None;
        route::advance(
            &mut run,
            "verify/test",
            "Watch for duplicate totals after a receipt is delivered twice",
        );
        let call = activity::call("Check for duplicates in payment receipts", 2);
        run.facts.storage = Some(StoragePause {
            entry: call.id().unwrap(),
            step: 1,
            reason: Failure::DiskFull,
        });
        run.steps[1].transcript.push(call);
        run.facts.task =
            Some("Verify the final invoice and retry after dropped payments. ".repeat(5));
        run
    }

    fn resize(app: &mut App, w: f32, h: f32) {
        resize_window_holding(app, "id:rp-page", Size::new(px(w), px(h)));
        app.wait_until_idle().unwrap();
    }

    #[test]
    fn every_view_has_reading_space_with_the_sidebar_inspector_banner_and_composer() {
        for scale in [1., 1.35] {
            let (_dir, mut app) = frame(busy(), scale);
            for (width, height) in [(1360., 920.), (960., 640.)] {
                resize(&mut app, width, height);
                for (key, content) in [
                    ("mod+1", "id:rp-story-scroll"),
                    ("mod+2", "id:rp-route-scroll"),
                    ("mod+3", "id:rp-timeline-scroll"),
                    ("mod+4", "id:rp-activity-list"),
                    ("mod+5", "id:rp-change-scroll"),
                ] {
                    app.press_key(key).unwrap();
                    app.wait_for(content).unwrap();
                    let l = Layout::of(app.screen());
                    let page = l.edges("id:rp-page");
                    let reading = l.edges(content);
                    let heading = l.edges("id:rp-heading-scroll");
                    let summary = l.edges("id:rp-summary-scroll");
                    eprintln!(
                        "{width}x{height} at {scale} · {content} · {reading:?}, heading {}, banner {}",
                        heading.height(),
                        summary.height()
                    );
                    assert!(l.edges("id:sidebar").right <= page.left);
                    assert!(l.edges("id:app-footer").top >= page.bottom);
                    assert!(l.edges("id:app-header").bottom <= page.top);
                    assert!(l.edges("id:wf-inspector-panel").left >= reading.right);
                    l.assert_inside(content, "id:rp-page");
                    l.assert_inside("id:wf-run-steer-input", "id:rp-page");
                    l.assert_within_sides("id:wf-output-pause", "id:rp-summary-scroll");
                    l.assert_within_sides("id:rp-switcher", "id:rp-heading-scroll");
                    assert!(
                        reading.height() >= 64. && reading.width() >= 340.,
                        "{key} {reading:?}"
                    );
                    if width == 960. {
                        assert!(reading.width() < 560.);
                        if key == "mod+4" {
                            l.assert_one_line("id:rp-entry-time >> nth=0");
                            app.tab_to("id:rp-filter-toggle");
                            app.press_key("mod+f").unwrap();
                            app.wait_for("id:rp-find").unwrap();
                            app.press_key("c").unwrap();
                            assert_eq!(app.screen().input_text("id:rp-find").unwrap(), Some("c"));
                            let measured = Layout::of(app.screen());
                            let open = measured.edges(content);
                            eprintln!("{scale} with Find open · {open:?}");
                            measured.assert_inside("id:rp-find", "id:rp-log-tools");
                            assert!(open.height() >= 54., "{open:?}");
                            app.tab_to("id:rp-log-entry >> nth=0");
                            assert!(app.has_focus_ring("id:rp-log-entry >> nth=0"));
                        }
                    }
                }
                app.press_key("alt+mod+i").unwrap();
                assert!(!app.screen().matches("id:wf-inspector-panel").unwrap());
                app.press_key("alt+mod+i").unwrap();
                app.wait_for("id:wf-inspector-panel").unwrap();
            }
        }
    }

    #[test]
    fn a_focused_command_result_and_its_last_line_fit_the_visible_list() {
        let dir = TempDir::new().unwrap();
        let (app, id) = activity::output_app(&dir, "seq 1 700; echo 'Final receipt'");
        drop(app);
        let mut app = saved(&dir, id, 1.35);
        resize(&mut app, 960., 640.);
        app.press_key("mod+4").unwrap();
        app.tab_to("id:rp-log-entry");
        app.press_key("space").unwrap();
        app.wait_for("id:rp-output").unwrap();
        app.tab_to("id:rp-output");
        Layout::of(app.screen()).assert_inside("id:rp-output", "id:rp-activity-list");
        for (width, height) in [(1360., 920.), (960., 640.)] {
            resize(&mut app, width, height);
            assert!(app.has_focus_ring("id:rp-output"));
            app.press_key("end").unwrap();
            app.wait_for("id:rp-result-pages >> text:/Final receipt/")
                .unwrap();
            let l = Layout::of(app.screen());
            l.assert_inside("id:rp-output", "id:rp-activity-list");
            let last = l.edges("id:rp-result-pages >> text:/Final receipt/");
            let viewport = l.edges("id:rp-output");
            assert!(
                last.bottom <= viewport.bottom + 1. && last.bottom > viewport.top,
                "{last:?} in {viewport:?}"
            );
            app.press_key("home").unwrap();
            app.wait_for("id:rp-result-pages >> text:Command").unwrap();
        }
    }

    #[test]
    fn resizing_at_large_text_keeps_the_focused_map_stop_visible() {
        let run = route::feature();
        let stop = route::stop(&run, "red");
        let (_dir, mut app) = frame(run, 1.35);
        app.press_key("mod+2").unwrap();
        app.tab_to(&stop);
        for w in [960., 1360., 960.] {
            resize(&mut app, w, 640.);
            assert!(app.has_focus_ring(&stop));
            let layout = Layout::of(app.screen());
            layout.assert_inside(&stop, "id:rp-route-scroll");
            layout.assert_inside(&format!("{stop} >> id:rp-route-marker"), &stop);
        }
    }
}
