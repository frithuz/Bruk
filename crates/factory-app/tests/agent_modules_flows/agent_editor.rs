//! The Agents page and the agent editor: making and changing a project's agents, the preview of
//! the instructions Bruk gives them, the Context estimate and the token highlights.

use super::*;
use factory_core::RunExecutionState;

const TEXT: &str = "label:Instructions";
const PREVIEW: &str = "id:agent-preview-text";

/// A repository with a base agent, a skill, a file to include and a workflow whose step runs the
/// agent `helper`, which it doesn't have yet.
fn repository(temp: &TempDir, name: &str) -> PathBuf {
    let repo = temp.path().join(name);
    init_repo(&repo);
    for (path, text) in [
        (
            ".agents/bruk/agents/core.md",
            "---\nname: Core\ndescription: What every agent here follows.\nsandbox: workspace_write\nskills: [house-style]\n---\nFollow the house rules.\n",
        ),
        (
            ".agents/bruk/skills/house-style.md",
            "---\nid: house-style\nname: House style\ndescription: How we write.\n---\nWrite short sentences.\n",
        ),
        (
            ".agents/bruk/skills/checks.md",
            "---\nid: checks\nname: Checks\ndescription: How we check.\n---\nRun every check twice.\n",
        ),
        (
            ".agents/bruk/workflows/use-helper.yaml",
            "id: use-helper\nmeta: {bruk: {name: Use helper}}\ninitial: Help\nstates:\n  Help:\n    meta: {bruk: {name: Help out}}\n    invoke:\n      id: help\n      src: bruk.agent\n      input: {agent: helper, provider: claude, prompt: Help out.}\n      onDone: {target: done}\n  done: {type: final}\n",
        ),
        ("docs/style.md", "Prefer plain words 🧿.\n"),
    ] {
        let path = repo.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    repo
}

fn open_agents(app: &mut App) {
    press_for(app, "id:sidebar-agents-1", "id:agents-list");
}

/// Picks `option` in the combobox whose field is `field`, by typing `typed`.
fn pick(app: &mut App, field: &str, typed: &str, option: &str) {
    app.type_text(field, typed).unwrap();
    let option = format!("role:option[{option}]");
    app.wait_for_within(&option, WAIT).unwrap();
    app.press(&option).unwrap();
    app.wait_for_gone(&option, WAIT).unwrap();
}

/// The lines of text the editor in `selector` shows, from the top.
fn shown_text(app: &App, selector: &str) -> String {
    let nodes = app.screen().layout_nodes();
    let root = app.screen().id(selector).unwrap();
    let inside = |mut id| {
        while id != root {
            match nodes.iter().find(|node| node.id == id) {
                Some(node) => id = node.parent,
                None => return false,
            }
        }
        true
    };
    let mut rows: Vec<(f32, String)> = nodes
        .iter()
        .filter(|node| !node.hidden && inside(node.id))
        .filter_map(|node| {
            let text = node.text.as_ref()?;
            Some((node.bounds.origin.y.0, text.text.text.to_string()))
        })
        .collect();
    rows.sort_by(|a, b| a.0.total_cmp(&b.0));
    rows.into_iter()
        .map(|(_, text)| text)
        .collect::<Vec<_>>()
        .join("\n")
}

/// Waits for the estimate of what the editor has now.
fn wait_for_estimate(app: &mut App) {
    for words in ["text:Updating…", "text:Counting tokens…"] {
        app.wait_for_gone(words, WAIT).unwrap();
    }
    app.wait_until_idle().unwrap();
}

/// The total in the Context panel.
fn total(app: &App) -> String {
    shown_text(app, "id:agent-context-total")
}

/// Writes one of the project's agents.
fn write_agent(repo: &Path, id: &str, text: &str) {
    std::fs::write(repo.join(format!(".agents/bruk/agents/{id}.md")), text).unwrap();
}

fn read_agent(repo: &Path, id: &str) -> String {
    std::fs::read_to_string(repo.join(format!(".agents/bruk/agents/{id}.md"))).unwrap()
}

/// Starts Bruk with no agent installed on a project named `helpers`.
fn start_offline(temp: &TempDir) -> (App, PathBuf) {
    let repo = repository(temp, "helpers");
    let mut app = start_with_db(temp.path().join("factory.db"));
    link_project(&mut app, "helpers", &repo);
    (app, repo)
}

fn edit_agent(app: &mut App, id: &str) {
    let row = format!("id:agents-row-project-{id}");
    app.wait_for_within(&row, WAIT).unwrap();
    app.press(&row).unwrap();
    press_for(app, "id:agents-edit", "id:agent-editor-header");
    app.wait_until_idle().unwrap();
}

fn new_agent(app: &mut App, name: &str) {
    press_for(app, "id:agents-new", "id:agent-editor-header");
    app.type_text("id:agent-name", name).unwrap();
}

fn utf16_slice(text: &str, start: u32, end: u32) -> String {
    let units: Vec<u16> = text.encode_utf16().collect();
    String::from_utf16(&units[start as usize..end as usize]).unwrap()
}

/// The spans of the text in `selector` with a background, from the top: what each says, its
/// background and its own color.
fn colored_spans(app: &App, selector: &str) -> Vec<(String, u32, u32)> {
    let nodes = app.screen().layout_nodes();
    let root = app.screen().id(selector).unwrap();
    let inside = |mut id| {
        while id != root {
            match nodes.iter().find(|node| node.id == id) {
                Some(node) => id = node.parent,
                None => return false,
            }
        }
        true
    };
    let mut rows: Vec<_> = nodes
        .iter()
        .filter(|node| !node.hidden && inside(node.id))
        .filter_map(|node| {
            Some((
                node.bounds.origin.y.0,
                Arc::clone(&node.text.as_ref()?.text),
            ))
        })
        .collect();
    rows.sort_by(|a, b| a.0.total_cmp(&b.0));
    rows.iter()
        .flat_map(|(_, text)| {
            text.spans.iter().filter_map(|span| {
                let background = span.style.background.as_ref()?;
                Some((
                    utf16_slice(&text.text, span.start, span.end),
                    background.color.0,
                    span.style.color.0,
                ))
            })
        })
        .collect()
}

/// The pieces of the text in `selector` with a background, from the top, and their colors.
fn colored(app: &App, selector: &str) -> Vec<(String, u32)> {
    colored_spans(app, selector)
        .into_iter()
        .map(|(text, background, _)| (text, background))
        .collect()
}

/// `over` on the opaque color `under`, both `0xRRGGBBAA`.
fn blend(over: u32, under: u32) -> u32 {
    let ([r, g, b, a], [r0, g0, b0, _]) = (over.to_be_bytes(), under.to_be_bytes());
    let alpha = f32::from(a) / 255.0;
    let mix = |over: u8, under: u8| {
        (f32::from(over) * alpha + f32::from(under) * (1.0 - alpha)).round() as u8
    };
    u32::from_be_bytes([mix(r, r0), mix(g, g0), mix(b, b0), 255])
}

/// The WCAG contrast ratio of two opaque colors.
fn contrast(a: u32, b: u32) -> f32 {
    let luminance = |color: u32| {
        let [r, g, b, _] = color.to_be_bytes().map(|channel| {
            let channel = f32::from(channel) / 255.0;
            if channel <= 0.04045 {
                channel / 12.92
            } else {
                ((channel + 0.055) / 1.055).powf(2.4)
            }
        });
        0.2126 * r + 0.7152 * g + 0.0722 * b
    };
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

#[test]
fn a_new_agent_gives_chats_and_steps_what_its_preview_showed() {
    let fake = Fake::ready();
    let _modules = with_fake(&fake);
    let temp = TempDir::new().unwrap();
    let repo = repository(&temp, "helpers");
    let mut app = start_with_claude(temp.path().join("factory.db"));
    link_project(&mut app, "helpers", &repo);

    open_agents(&mut app);
    app.press("id:agents-new").unwrap();
    app.wait_for("id:agent-editor-header").unwrap();
    app.type_text("id:agent-name", "Helper").unwrap();
    app.type_text("id:agent-description", "Helps out.").unwrap();
    app.press("id:agent-extends").unwrap();
    app.wait_for("role:option[Core · Project]").unwrap();
    app.press("role:option[Core · Project]").unwrap();
    app.type_text(TEXT, "Help with [the notes](docs/other.md).")
        .unwrap();
    app.press("id:agent-context-btn").unwrap();
    app.wait_for("id:agent-context-panel").unwrap();
    wait_for_estimate(&mut app);
    let before = total(&app);

    app.type_text("id:agent-include-files-add", "docs/style.md")
        .unwrap();
    app.press("id:agent-include-files-add-button").unwrap();
    pick(
        &mut app,
        "id:agent-skills-add",
        "Checks",
        "Checks · Project",
    );
    wait_for_estimate(&mut app);
    let with_file = total(&app);
    assert_ne!(before, with_file);
    app.wait_for("id:agent-source-files-0").unwrap();

    // The file changes, and so does the estimate. Nothing is saved yet.
    std::fs::write(
        repo.join("docs/style.md"),
        "Prefer plain words 🧿.\nNever shout, and explain every number.\n",
    )
    .unwrap();
    app.press("id:agent-context-refresh").unwrap();
    app.wait_until_idle().unwrap();
    wait_for_estimate(&mut app);
    assert_ne!(total(&app), with_file);
    assert!(!repo.join(".agents/bruk/agents/helper.md").exists());

    // Its source shows what it adds.
    app.press("id:agent-source-files-0").unwrap();
    app.wait_for("Showing docs/style.md").unwrap();
    let preview = shown_text(&app, PREVIEW);
    let expected = "Follow the house rules.\n\nHelp with [the notes](docs/other.md).\n\n## File: docs/style.md\n\nPrefer plain words 🧿.\nNever shout, and explain every number.\n\n## Skill: House style\n\nWrite short sentences.\n\n## Skill: Checks\n\nRun every check twice.";
    assert_eq!(preview.trim_end(), expected);
    app.press("id:agent-preview-back").unwrap();
    app.wait_for_gone("id:agent-preview", WAIT).unwrap();

    app.press("id:agent-save").unwrap();
    app.wait_for("id:agent-editor-message").unwrap();
    let saved = std::fs::read_to_string(repo.join(".agents/bruk/agents/helper.md")).unwrap();
    assert!(saved.contains("extends: core"), "{saved}");
    assert!(saved.contains("docs/style.md"), "{saved}");
    assert!(!saved.contains("Never shout"), "{saved}");

    // A chat with it gets that text once.
    app.press("id:sidebar-chats-1").unwrap();
    press_for(&mut app, "id:chat-new-agent", "role:option[Helper]");
    app.press("role:option[Helper]").unwrap();
    send_and_wait(&mut app, &fake, "Hello", 1);
    let instructions = |fake: &Fake, index: usize| {
        let state = fake.state();
        state.sessions[index].instructions.clone().unwrap()
    };
    let chat = instructions(&fake, 0);
    assert_eq!(chat.matches(expected).count(), 1, "{chat}");
    assert_eq!(chat.matches("Never shout").count(), 1, "{chat}");

    // So does a step.
    app.press("id:sidebar-workflows-1").unwrap();
    press_for(&mut app, "id:wfo-row-use-helper", "id:wfo-inspector-run");
    app.press("id:wfo-inspector-run").unwrap();
    press_for(&mut app, "id:wfo-run-start", "id:wf-run-state-pill");
    wait_for_run_saved(&mut app, 1, RunExecutionState::Succeeded);
    let step = instructions(&fake, 1);
    assert_eq!(step.matches(expected).count(), 1, "{step}");

    // It opens again as it was saved.
    open_agents(&mut app);
    app.press("id:agents-row-project-helper").unwrap();
    app.press("id:agents-edit").unwrap();
    app.wait_for("id:agent-editor-header").unwrap();
    assert_eq!(
        app.screen().input_text("id:agent-name").unwrap(),
        Some("Helper")
    );
    assert_eq!(
        shown_text(&app, "id:agent-instructions").trim_end(),
        "Help with [the notes](docs/other.md)."
    );
    assert!(!app.screen().enabled("id:agent-save").unwrap());
}

#[test]
fn changing_one_setting_keeps_the_rest_of_the_file() {
    let temp = TempDir::new().unwrap();
    let (mut app, repo) = start_offline(&temp);
    let written = "---\n# Kept by hand.\nname: Careful\ndescription: Looks twice.\nextends: core\nprovider: gone-provider\nskills: [checks, lost-skill]\nsubagents: [nobody]\ntools:\n  deny: [WebSearch]\nteam_note: ours\n---\nLook twice.\n";
    write_agent(&repo, "careful", written);
    open_agents(&mut app);
    edit_agent(&mut app, "careful");

    // What a base sets, what's missing and what isn't set can be told apart.
    assert_eq!(
        shown_text(&app, "id:agent-origin-sandbox"),
        "From Core: Workspace write."
    );
    assert_eq!(
        shown_text(&app, "id:agent-origin-model"),
        "Not set, so it's the project's or the provider's default."
    );
    assert_eq!(shown_text(&app, "id:agent-origin-provider"), "Set here.");
    let screen = app.screen();
    for line in [
        "id:agent-field-skills >> text:/Not in this project now/",
        "id:agent-field-subagents >> text:/Not in this project now/",
        "id:agent-skills-inherited >> text:House style",
        "id:agent-extends >> text:/Core/",
        "id:agent-provider >> text:/gone-provider/",
    ] {
        assert!(screen.matches(line).unwrap(), "{line}");
    }
    assert!(!screen.enabled("id:agent-save").unwrap());
    // References that were already missing don't keep other changes from being saved.
    app.clear("id:agent-description").unwrap();
    app.type_text("id:agent-description", "Looks three times.")
        .unwrap();
    app.press("id:agent-save").unwrap();
    app.wait_for("text:Saved .agents/bruk/agents/careful.md")
        .unwrap();
    assert_eq!(
        read_agent(&repo, "careful"),
        written.replace("Looks twice.", "Looks three times.")
    );

    // Built-in agents are only shown, and can be a base.
    app.press("id:agent-editor-back").unwrap();
    app.press("id:agents-row-builtin-implementer").unwrap();
    app.wait_for("id:agents-details-read-only").unwrap();
    assert!(!app.screen().matches("id:agents-edit").unwrap());
    app.press("id:agents-extend").unwrap();
    app.wait_for("id:agent-editor-header").unwrap();
    assert!(
        app.screen()
            .matches("id:agent-extends >> text:/Implementer/")
            .unwrap()
    );
}

#[test]
fn edits_stay_through_navigation_and_cancel_asks() {
    let temp = TempDir::new().unwrap();
    let (mut app, repo) = start_offline(&temp);
    write_agent(&repo, "careful", "---\nname: Careful\n---\nLook twice.\n");
    open_agents(&mut app);
    edit_agent(&mut app, "careful");
    app.type_text(TEXT, "And again. ").unwrap();
    app.wait_for("id:agent-editor-unsaved").unwrap();
    let edited = shown_text(&app, "id:agent-instructions");
    assert!(edited.contains("And again."), "{edited}");

    // Away and back, by the page's own button and by the sidebar.
    app.press("id:agent-editor-back").unwrap();
    app.wait_for("id:agents-row-unsaved").unwrap();
    app.press("id:sidebar-workflows-1").unwrap();
    open_agents(&mut app);
    edit_agent(&mut app, "careful");
    assert_eq!(shown_text(&app, "id:agent-instructions"), edited);

    app.press("id:agent-cancel").unwrap();
    app.wait_for("id:agent-discard-banner").unwrap();
    app.press("id:agent-keep-editing").unwrap();
    app.wait_for_gone("id:agent-discard-banner", WAIT).unwrap();
    assert_eq!(shown_text(&app, "id:agent-instructions"), edited);
    app.press("id:agent-cancel").unwrap();
    app.press("id:agent-discard").unwrap();
    app.wait_for("id:agents-list").unwrap();
    assert!(!app.screen().matches("id:agents-row-unsaved").unwrap());
    assert!(!read_agent(&repo, "careful").contains("And again."));

    // A new agent that wasn't saved is listed until it's saved or discarded.
    new_agent(&mut app, "Draft one");
    app.press("id:agent-editor-back").unwrap();
    app.wait_for("text:Not saved yet").unwrap();
    app.press("label:Continue Draft one").unwrap();
    app.wait_for("id:agent-editor-header").unwrap();
    assert_eq!(
        app.screen().input_text("id:agent-name").unwrap(),
        Some("Draft one")
    );
    // Nothing is missing but an ID it can have twice.
    app.clear("id:agent-id").unwrap();
    app.type_text("id:agent-id", "careful").unwrap();
    app.press("id:agent-save").unwrap();
    app.wait_for("id:agent-problem-id").unwrap();
    assert!(!read_agent(&repo, "careful").contains("Draft one"));
}

#[test]
fn a_file_changed_or_deleted_outside_never_costs_the_draft() {
    let temp = TempDir::new().unwrap();
    let (mut app, repo) = start_offline(&temp);
    write_agent(&repo, "careful", "---\nname: Careful\n---\nLook twice.\n");
    open_agents(&mut app);
    edit_agent(&mut app, "careful");
    app.type_text("id:agent-description", "Mine.").unwrap();
    write_agent(
        &repo,
        "careful",
        "---\nname: Careful\nmodel: theirs-1\n---\nLook twice.\n",
    );
    app.press("id:agent-save").unwrap();
    app.wait_for("id:agent-conflict-banner").unwrap();
    assert_eq!(
        app.screen().input_text("id:agent-description").unwrap(),
        Some("Mine.")
    );
    assert!(!read_agent(&repo, "careful").contains("Mine."));
    app.press("id:agent-conflict-keep").unwrap();
    app.wait_for_gone("id:agent-conflict-banner", WAIT).unwrap();
    app.press("id:agent-save").unwrap();
    app.wait_for("text:Saved .agents/bruk/agents/careful.md")
        .unwrap();
    let saved = read_agent(&repo, "careful");
    assert!(
        saved.contains("theirs-1") && saved.contains("Mine."),
        "{saved}"
    );

    app.type_text("id:agent-description", " More.").unwrap();
    std::fs::remove_file(repo.join(".agents/bruk/agents/careful.md")).unwrap();
    app.press("id:agent-save").unwrap();
    app.wait_for("id:agent-conflict-keep").unwrap();
    // Even from the list, which hasn't got the agent any more.
    app.press("id:agent-editor-back").unwrap();
    press_for(&mut app, "id:agents-reload", "text:Not saved yet");
    app.press("label:Continue Careful").unwrap();
    app.press("id:agent-conflict-keep").unwrap();
    app.wait_for_gone("id:agent-conflict-banner", WAIT).unwrap();
    app.press("id:agent-save").unwrap();
    app.wait_for("text:Saved .agents/bruk/agents/careful.md")
        .unwrap();
    assert!(read_agent(&repo, "careful").contains("More."));
}

#[test]
fn included_files_are_read_followed_and_explained() {
    let temp = TempDir::new().unwrap();
    let (mut app, repo) = start_offline(&temp);
    std::fs::write(repo.join("docs/base.md"), "The base's file.\n").unwrap();
    std::fs::write(repo.join("docs/empty.md"), "\n").unwrap();
    std::fs::write(temp.path().join("outside.md"), "Secret.\n").unwrap();
    write_agent(
        &repo,
        "core",
        "---\nname: Core\nskills: [house-style]\ninclude_files: [docs/base.md]\n---\nFollow the house rules.\n",
    );
    write_agent(
        &repo,
        "careful",
        "---\nname: Careful\nextends: core\nskills: [house-style]\ninclude_files: [./docs/style.md, docs/base.md, docs/empty.md, docs/lost.md]\n---\nSee [the style](docs/style.md).\n",
    );
    open_agents(&mut app);
    app.press("id:agents-reload").unwrap();
    edit_agent(&mut app, "careful");
    app.press("id:agent-context-btn").unwrap();
    wait_for_estimate(&mut app);
    // The missing one is named in the panel, beside its row and in the preview.
    assert!(shown_text(&app, "id:agent-context-status").starts_with("Incomplete."));
    app.wait_for("id:agent-context-files >> text:docs/lost.md")
        .unwrap();
    app.wait_for("id:agent-context-files >> text:docs/empty.md")
        .unwrap();
    app.wait_for("id:agent-include-files-row-docs/lost.md >> text:/Not included/")
        .unwrap();
    app.press("id:agent-mode-preview").unwrap();
    app.wait_for("id:agent-preview-incomplete").unwrap();
    let preview = shown_text(&app, PREVIEW);
    assert_eq!(preview.matches("## File: docs/base.md").count(), 1);
    assert_eq!(preview.matches("## File: docs/style.md").count(), 1);
    assert_eq!(preview.matches("Write short sentences.").count(), 1);
    assert!(preview.contains("See [the style](docs/style.md)."));
    app.press("id:agent-mode-edit").unwrap();

    // A file from outside the project isn't read, whichever way it's named.
    for path in ["../outside.md", "docs/../../outside.md"] {
        app.type_text("id:agent-include-files-add", path).unwrap();
        app.press("id:agent-include-files-add-button").unwrap();
        wait_for_estimate(&mut app);
        app.wait_for("id:agent-problem-include-files").unwrap();
        let row = format!("id:agent-include-files-remove-{path}");
        app.press(&row).unwrap();
        app.wait_for_gone(&row, WAIT).unwrap();
    }
    assert!(!app.screen().shows("Secret."));

    // The missing file turns up, and the base's own changes. Both are followed.
    std::fs::write(repo.join("docs/lost.md"), "Found again.\n").unwrap();
    app.wait_for_gone(
        "id:agent-include-files-row-docs/lost.md >> text:/Not included/",
        WAIT,
    )
    .unwrap();
    wait_for_estimate(&mut app);
    assert!(!app.screen().matches("id:agent-context-status").unwrap());
    let with_lost = total(&app);

    // Removing one leaves the file, and changes the estimate and the preview.
    app.press("id:agent-include-files-remove-docs/lost.md")
        .unwrap();
    wait_for_estimate(&mut app);
    assert_ne!(total(&app), with_lost);
    app.press("id:agent-mode-preview").unwrap();
    app.wait_for(PREVIEW).unwrap();
    assert!(!shown_text(&app, PREVIEW).contains("Found again."));
    assert!(repo.join("docs/lost.md").exists());
    app.press("id:agent-mode-edit").unwrap();
    app.press("id:agent-save").unwrap();
    app.wait_for("text:Saved .agents/bruk/agents/careful.md")
        .unwrap();
    let saved = read_agent(&repo, "careful");
    assert!(!saved.contains("lost.md"), "{saved}");
    assert!(saved.contains("docs/empty.md"), "{saved}");
}

#[test]
fn a_list_is_ordered_and_trimmed_from_the_keyboard() {
    let temp = TempDir::new().unwrap();
    let (mut app, repo) = start_offline(&temp);
    write_agent(
        &repo,
        "careful",
        "---\nname: Careful\nskills: [checks, house-style]\n---\nLook twice.\n",
    );
    open_agents(&mut app);
    app.press("id:agents-reload").unwrap();
    edit_agent(&mut app, "careful");
    app.tab_to("id:agent-skills-down-checks");
    app.press_key("enter").unwrap();
    app.wait_until_idle().unwrap();
    assert!(!app.screen().enabled("id:agent-skills-down-checks").unwrap());
    app.tab_to("id:agent-skills-remove-checks");
    app.press_key("enter").unwrap();
    app.wait_for_gone("id:agent-skills-row-checks", WAIT)
        .unwrap();
    // The focus goes to the field below, where it can be found and added again.
    app.press_key("c").unwrap();
    app.wait_for("role:option[Checks · Project]").unwrap();
    app.press_key("escape").unwrap();
    app.press("id:agent-save").unwrap();
    app.wait_for("text:Saved .agents/bruk/agents/careful.md")
        .unwrap();
    let saved = read_agent(&repo, "careful");
    assert!(saved.contains("skills: [house-style]"), "{saved}");
}

#[test]
fn a_file_is_chosen_from_inside_the_project() {
    let temp = TempDir::new().unwrap();
    let (mut app, repo) = start_offline(&temp);
    open_agents(&mut app);
    new_agent(&mut app, "Helper");
    app.on_open_dialog(vec![temp.path().join("outside.md")])
        .unwrap();
    app.press("id:agent-include-files-choose").unwrap();
    app.wait_for("text:/isn't in this project/").unwrap();
    app.on_open_dialog(vec![repo.join("docs/style.md")])
        .unwrap();
    app.press("id:agent-include-files-choose").unwrap();
    app.wait_for("id:agent-include-files-row-docs/style.md")
        .unwrap();
}

#[test]
fn the_estimate_waits_for_refresh_when_the_project_does() {
    let temp = TempDir::new().unwrap();
    let (mut app, repo) = start_offline(&temp);
    app.press("id:sidebar-project-1").unwrap();
    app.press_key("mod+shift+,").unwrap();
    press_for(
        &mut app,
        "id:ps-tab-workflows",
        "id:ps-auto-reload-workflows",
    );
    app.press("id:ps-auto-reload-workflows").unwrap();
    write_agent(
        &repo,
        "careful",
        "---\nname: Careful\ninclude_files: [docs/style.md]\n---\nLook twice.\n",
    );
    open_agents(&mut app);
    app.press("id:agents-reload").unwrap();
    edit_agent(&mut app, "careful");
    app.press("id:agent-context-btn").unwrap();
    wait_for_estimate(&mut app);
    let before = total(&app);
    std::fs::write(
        repo.join("docs/style.md"),
        "Much longer than before. ".repeat(40),
    )
    .unwrap();
    app.wait(Duration::from_secs(3)).unwrap();
    assert_eq!(total(&app), before);
    app.press("id:agent-context-refresh").unwrap();
    app.wait_until_idle().unwrap();
    wait_for_estimate(&mut app);
    assert_ne!(total(&app), before);
}

#[test]
fn a_budget_only_warns_and_an_empty_agent_is_not_an_error() {
    let temp = TempDir::new().unwrap();
    let (mut app, _repo) = start_offline(&temp);
    open_agents(&mut app);
    new_agent(&mut app, "Helper");
    app.press("id:agent-context-btn").unwrap();
    wait_for_estimate(&mut app);
    assert!(shown_text(&app, "id:agent-context-status").contains("no instructions yet"));
    assert!(!app.screen().matches("id:agent-context-meter").unwrap());
    assert!(!app.screen().matches("id:agent-context-table").unwrap());

    app.type_text(TEXT, "Say hello to everyone you meet, and mean it.")
        .unwrap();
    wait_for_estimate(&mut app);
    assert!(!app.screen().matches("id:agent-context-status").unwrap());
    let label = |app: &App| {
        app.screen()
            .accessibility(Some("id:agent-context-btn"))
            .unwrap()
            .unwrap()
            .name
    };
    assert_eq!(label(&app), format!("Context, about {}", total(&app)));

    // A budget gives the meter something to measure against.
    app.type_text("id:agent-context-budget", "5").unwrap();
    app.press_key("enter").unwrap();
    app.wait_for("id:agent-context-meter").unwrap();
    app.wait_for("id:agent-context-budget-meter").unwrap();
    app.wait_for("id:agent-budget-warning").unwrap();
    assert!(label(&app).contains("of the budget"), "{}", label(&app));
    // Going over it stops nothing, with the panel closed too.
    app.press("id:agent-context-close").unwrap();
    app.wait_for_gone("id:agent-context-panel", WAIT).unwrap();
    app.press("id:agent-save").unwrap();
    app.wait_for("text:Saved .agents/bruk/agents/helper.md")
        .unwrap();
    app.press("id:agent-context-btn").unwrap();
    app.clear("id:agent-context-budget").unwrap();
    app.press_key("enter").unwrap();
    app.wait_for_gone("id:agent-budget-warning", WAIT).unwrap();
    assert!(!app.screen().matches("id:agent-context-meter").unwrap());
}

#[test]
fn agents_of_the_same_name_in_two_projects_stay_apart() {
    let temp = TempDir::new().unwrap();
    let (mut app, first) = start_offline(&temp);
    let second = repository(&temp, "others");
    write_agent(&first, "careful", "---\nname: Careful\n---\nOne.\n");
    write_agent(
        &second,
        "careful",
        "---\nname: Careful\ninclude_files: [docs/style.md]\n---\nTwo, which has a file.\n",
    );
    app.press("id:register-mode-link").unwrap();
    app.type_text("text:Project name", "others").unwrap();
    app.type_text("text:Repository path", &second.display().to_string())
        .unwrap();
    app.press("role:button[Link Project]").unwrap();
    app.wait_for("Registered project 'others'").unwrap();

    open_agents(&mut app);
    edit_agent(&mut app, "careful");
    app.type_text(TEXT, "Edited here. ").unwrap();
    app.press("id:agent-context-btn").unwrap();
    wait_for_estimate(&mut app);
    let first_total = total(&app);
    press_for(&mut app, "id:sidebar-agents-2", "id:agents-list");
    edit_agent(&mut app, "careful");
    wait_for_estimate(&mut app);
    assert_eq!(
        shown_text(&app, "id:agent-instructions").trim_end(),
        "Two, which has a file."
    );
    assert!(!app.screen().matches("id:agent-editor-unsaved").unwrap());
    press_for(&mut app, "id:agent-context-btn", "id:agent-context-panel");
    assert_ne!(total(&app), first_total);
    open_agents(&mut app);
    edit_agent(&mut app, "careful");
    wait_for_estimate(&mut app);
    assert!(shown_text(&app, "id:agent-instructions").contains("Edited here."));
    assert_eq!(total(&app), first_total);
}

/// Where every line of the editor in `selector` is, and what it says.
fn lines(app: &App, selector: &str) -> Vec<(String, String)> {
    let nodes = app.screen().layout_nodes();
    let root = app.screen().id(selector).unwrap();
    let inside = |mut id| {
        while id != root {
            match nodes.iter().find(|node| node.id == id) {
                Some(node) => id = node.parent,
                None => return false,
            }
        }
        true
    };
    let mut lines: Vec<_> = nodes
        .iter()
        .filter(|node| !node.hidden && inside(node.id))
        .filter_map(|node| {
            let text = node.text.as_ref()?.text.text.to_string();
            Some((format!("{:?}", node.bounds), text))
        })
        .collect();
    lines.sort();
    lines
}

fn token_line(app: &App) -> String {
    shown_text(app, "id:agent-instructions-token")
}

#[test]
fn token_colors_follow_the_text_and_change_nothing_about_it() {
    use nsh_core::{
        platform::ColorScheme,
        prelude::{Size, px},
    };

    const WRITTEN: &str = "# Rules\n\n- Café 👩‍👩‍👧 `let x = 1;`\n\tTabbed, 日本語 and e\u{301}.\n\nA line that is long enough to wrap in the editor, whichever width the window happens to have, because it goes on and on about nothing in particular.";
    let temp = TempDir::new().unwrap();
    let (mut app, repo) = start_offline(&temp);
    write_agent(
        &repo,
        "marked",
        &format!("---\nname: Marked\ninclude_files: [docs/style.md]\n---\n{WRITTEN}\n"),
    );
    open_agents(&mut app);
    app.press("id:agents-reload").unwrap();
    edit_agent(&mut app, "marked");
    wait_for_estimate(&mut app);
    const EDITOR: &str = "id:agent-instructions";
    let all = |colored: &[(String, u32)]| -> String {
        colored.iter().map(|(text, _)| text.as_str()).collect()
    };
    // The editor draws a tab as spaces, and a wrapped line as several.
    let unbroken = |text: &str| text.replace('\t', "  ").replace('\n', "");

    // Off until asked for.
    assert!(colored(&app, EDITOR).is_empty());
    let before = lines(&app, EDITOR);
    app.press("id:agent-show-tokens").unwrap();
    app.wait_for("id:agent-instructions-token").unwrap();
    app.wait_until_idle().unwrap();
    let marked = colored(&app, EDITOR);
    assert_eq!(all(&marked), unbroken(WRITTEN));
    let mut tones: Vec<u32> = marked.iter().map(|(_, color)| *color).collect();
    tones.sort();
    tones.dedup();
    assert_eq!(tones.len(), 2, "{tones:?}");
    assert_eq!(lines(&app, EDITOR), before, "the text moved");

    // In light and dark the text can be read on both, and they differ in more than hue.
    for scheme in [ColorScheme::Light, ColorScheme::Dark] {
        app.set_environment("an appearance", |env| env.color_scheme = scheme)
            .unwrap();
        app.wait_until_idle().unwrap();
        let page = app
            .screen()
            .view_style(EDITOR)
            .unwrap()
            .unwrap()
            .background_color
            .unwrap();
        let spans = colored_spans(&app, EDITOR);
        for (text, background, color) in &spans {
            let ratio = contrast(*color, blend(*background, page));
            assert!(ratio >= 4.5, "{scheme:?} {text:?}: {ratio}");
        }
        let mut tones: Vec<u32> = spans.iter().map(|span| blend(span.1, page)).collect();
        tones.sort_unstable();
        tones.dedup();
        let &[one, two] = tones.as_slice() else {
            panic!("{scheme:?}: {tones:x?}");
        };
        assert!(
            contrast(one, two) >= 1.2,
            "{scheme:?}: {}",
            contrast(one, two)
        );
    }
    app.set_environment("light", |env| env.color_scheme = ColorScheme::Light)
        .unwrap();

    // In another width too.
    app.set_viewport(Size::new(px(860.0), px(700.0))).unwrap();
    app.wait_until_idle().unwrap();
    let narrow = lines(&app, EDITOR);
    assert_ne!(narrow, before);
    assert_eq!(all(&colored(&app, EDITOR)), unbroken(WRITTEN));
    app.press("id:agent-show-tokens").unwrap();
    app.wait_until_idle().unwrap();
    assert_eq!(lines(&app, EDITOR), narrow);
    app.press("id:agent-show-tokens").unwrap();
    app.set_viewport(Size::new(px(1280.0), px(900.0))).unwrap();
    app.wait_until_idle().unwrap();

    // Typing leaves no old colors, and the new text gets its own.
    app.type_text(TEXT, "Ünïcode 🎉 ").unwrap();
    wait_for_estimate(&mut app);
    let typed = shown_text(&app, EDITOR);
    assert!(typed.contains("Ünïcode 🎉"), "{typed}");
    assert_eq!(all(&colored(&app, EDITOR)), unbroken(&typed));
    // Each step takes back a word.
    for _ in 0..4 {
        app.press_key("mod+z").unwrap();
    }
    wait_for_estimate(&mut app);
    assert_eq!(unbroken(&shown_text(&app, EDITOR)), unbroken(WRITTEN));
    assert_eq!(all(&colored(&app, EDITOR)), unbroken(WRITTEN));

    // A selection covers them, and copies only the text.
    app.press_key("mod+a").unwrap();
    app.wait_until_idle().unwrap();
    assert!(colored(&app, EDITOR).is_empty());
    assert!(
        token_line(&app).ends_with("tokens in the selection."),
        "{}",
        token_line(&app)
    );
    app.press_key("mod+c").unwrap();
    app.wait_until_idle().unwrap();
    assert_eq!(app.screen().clipboard(), Some(WRITTEN));

    // From token to token.
    app.press_key("mod+up").unwrap();
    app.wait_until_idle().unwrap();
    assert!(
        token_line(&app).starts_with("Token 1 of "),
        "{}",
        token_line(&app)
    );
    app.press("id:agent-instructions-next-token").unwrap();
    app.press("id:agent-instructions-next-token").unwrap();
    app.wait_until_idle().unwrap();
    let line = token_line(&app);
    assert!(line.starts_with("Selected: Token 2 of "), "{line}");
    assert!(
        line.contains(" · ID ") && line.contains("“ Rules"),
        "{line}"
    );
    app.press("id:agent-instructions-previous-token").unwrap();
    app.wait_until_idle().unwrap();
    assert!(token_line(&app).contains("“#”"), "{}", token_line(&app));
    assert_eq!(unbroken(&shown_text(&app, EDITOR)), unbroken(WRITTEN));
    assert!(!app.screen().matches("id:agent-editor-unsaved").unwrap());

    // The preview has them on its own text, the file's too.
    app.press("id:agent-mode-preview").unwrap();
    app.wait_for(PREVIEW).unwrap();
    app.wait_until_idle().unwrap();
    let preview = shown_text(&app, PREVIEW);
    assert!(preview.contains("Prefer plain words 🧿."));
    assert_eq!(all(&colored(&app, PREVIEW)), unbroken(&preview));
    app.press("id:agent-preview-show-tokens").unwrap();
    app.wait_until_idle().unwrap();
    assert!(colored(&app, PREVIEW).is_empty());
    app.press("id:agent-preview-back").unwrap();
    app.wait_for_gone(PREVIEW, WAIT).unwrap();
    assert!(colored(&app, EDITOR).is_empty());

    // What's saved has nothing of it.
    app.type_text("id:agent-description", "Marks.").unwrap();
    app.press("id:agent-save").unwrap();
    app.wait_for("text:Saved .agents/bruk/agents/marked.md")
        .unwrap();
    assert!(read_agent(&repo, "marked").ends_with(&format!("---\n{WRITTEN}\n")));
}

#[test]
fn the_editor_and_its_panel_work_from_the_keyboard() {
    let temp = TempDir::new().unwrap();
    let (mut app, repo) = start_offline(&temp);
    write_agent(
        &repo,
        "careful",
        "---\nname: Careful\nextends: core\n---\nLook twice.\n",
    );
    open_agents(&mut app);
    app.press("id:agents-reload").unwrap();
    edit_agent(&mut app, "careful");
    wait_for_estimate(&mut app);

    // Tab goes through the text field instead of into it.
    app.press("id:agent-instructions >> text:Look twice.")
        .unwrap();
    app.assert_focus_after("tab", "id:agent-extends");
    app.press("id:agent-instructions >> text:Look twice.")
        .unwrap();
    app.assert_focus_after("shift+tab", "id:agent-show-tokens");
    assert!(!app.screen().matches("id:agent-editor-unsaved").unwrap());

    // The buttons at the top are one toolbar: Tab goes to it, and the arrows along it.
    app.shift_tab_to("id:agent-editor-back");
    app.focus_to("Agent actions", "right", "id:agent-context-btn", 6)
        .unwrap();
    app.press_key("enter").unwrap();
    app.wait_for("id:agent-context-panel").unwrap();
    app.tab_to("id:agent-source-skills-0");
    app.press_key("enter").unwrap();
    app.wait_for("Showing House style").unwrap();
    app.shift_tab_to("id:agent-preview-back");
    app.press_key("enter").unwrap();
    app.wait_for_gone("id:agent-preview", WAIT).unwrap();
    app.type_text(TEXT, "More. ").unwrap();
    assert!(shown_text(&app, "id:agent-instructions").contains("More."));

    // Closing the panel goes back to what opened it.
    app.tab_to("id:agent-context-close");
    app.press_key("enter").unwrap();
    app.wait_for_gone("id:agent-context-panel", WAIT).unwrap();
    app.press_key("enter").unwrap();
    app.wait_for("id:agent-context-panel").unwrap();
}

#[test]
fn the_panel_sits_beside_the_fields_or_below_them_and_moves_nothing() {
    use nsh_core::prelude::{Size, px};

    let long = format!("docs/{}/style.md", "a-rather-long-folder-name".repeat(6));
    let temp = TempDir::new().unwrap();
    let (mut app, repo) = start_offline(&temp);
    std::fs::create_dir_all(repo.join(&long).parent().unwrap()).unwrap();
    std::fs::write(repo.join(&long), "Plain words. ".repeat(4_000)).unwrap();
    write_agent(
        &repo,
        "careful",
        &format!("---\nname: Careful\nextends: core\ninclude_files: [{long}]\n---\nLook twice.\n"),
    );
    open_agents(&mut app);
    app.press("id:agents-reload").unwrap();
    edit_agent(&mut app, "careful");
    app.set_viewport(Size::new(px(1280.0), px(800.0))).unwrap();
    wait_for_estimate(&mut app);
    app.type_text("id:agent-description", "Half a sent")
        .unwrap();
    app.scroll("id:agent-form-scroll", px(120.0)).unwrap();
    app.wait_until_idle().unwrap();
    let top = |app: &App| Layout::of(app.screen()).edges("id:agent-form").top;
    let scrolled = top(&app);
    app.press("id:agent-context-btn").unwrap();
    app.wait_for("id:agent-context-table").unwrap();
    let layout = Layout::of(app.screen());
    let (panel, form) = (
        layout.edges("id:agent-context-panel"),
        layout.edges("id:agent-form-scroll"),
    );
    assert!(panel.left >= form.right, "{panel:?} {form:?}");
    assert_eq!(layout.edges("id:agent-form").top, scrolled);
    // The large file comes first, and its path stays inside.
    layout.assert_within_sides("id:agent-source-files-0", "id:agent-context-panel");
    assert!(app.screen().matches("role:columnheader[Source]").unwrap());
    app.press("id:agent-source-files-0").unwrap();
    app.wait_for("id:agent-preview-text").unwrap();
    app.press("id:agent-preview-back").unwrap();
    app.wait_for_gone("id:agent-preview", WAIT).unwrap();
    assert_eq!(
        app.screen().input_text("id:agent-description").unwrap(),
        Some("Half a sent")
    );

    app.set_viewport(Size::new(px(820.0), px(900.0))).unwrap();
    app.wait_until_idle().unwrap();
    let layout = Layout::of(app.screen());
    let (panel, form) = (
        layout.edges("id:agent-context-panel"),
        layout.edges("id:agent-form-scroll"),
    );
    assert!(panel.top >= form.bottom, "{panel:?} {form:?}");
    for control in [
        "id:agent-editor-back",
        "id:agent-mode-preview",
        "id:agent-context-btn",
        "id:agent-cancel",
        "id:agent-save",
    ] {
        layout.assert_inside(control, "id:agent-editor-header");
    }
    layout.assert_inside("id:agent-editor-header", "id:agent-editor");
    assert_eq!(
        app.screen().input_text("id:agent-description").unwrap(),
        Some("Half a sent")
    );
}
