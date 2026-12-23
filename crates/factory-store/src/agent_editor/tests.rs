use std::{fs, path::Path};

use tempfile::TempDir;

use super::*;

fn agent_file(root: &Path, id: &str, text: &str) {
    let dir = root.join(".agents/bruk/agents");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join(format!("{id}.md")), text).unwrap();
}

fn open_agent(root: &Path, opened: u64) -> (OpenAgent, BrukCatalog) {
    let catalog = BrukCatalog::load_for_project(root);
    let draft = AgentDraft::open(root, catalog.raw_agent("a").unwrap()).unwrap();
    let mut open = OpenAgent::new(opened, draft);
    open.wanted = 1;
    open.counting = true;
    (open, catalog)
}

fn count(open: &OpenAgent, catalog: &BrukCatalog) -> Result<estimate::Answer, String> {
    Ok(estimate::estimate(estimate::Request {
        draft: open.draft.clone(),
        catalog: catalog.clone(),
        previous: open.estimate.clone(),
    }))
}

fn type_text(open: &mut OpenAgent, text: &str) {
    open.draft.agent.instructions = text.to_owned();
    open.edited();
    open.wanted += 1;
}

#[test]
fn only_the_answer_for_the_latest_revision_counts() {
    let temp = TempDir::new().unwrap();
    agent_file(temp.path(), "a", "First.\n");
    let (mut open, catalog) = open_agent(temp.path(), 1);
    assert_eq!(open.status(), EstimateStatus::Updating);
    assert!(open.own_tokens().is_none());
    let first = count(&open, &catalog);
    type_text(&mut open, "Second, which is longer.");
    let second = count(&open, &catalog);
    type_text(&mut open, "Third.");
    let third = count(&open, &catalog);

    // They come back in the other order.
    assert!(!open.accept(1, 3, third));
    assert_eq!(open.status(), EstimateStatus::Ready);
    for (wanted, late) in [(2, second), (1, first)] {
        open.accept(1, wanted, late);
        assert_eq!(open.estimate().unwrap().own.text, "Third.");
    }

    // One that comes back after more was typed isn't shown, and asks for another count.
    open.counting = false;
    let before = open.estimate().unwrap().total();
    let answer = count(&open, &catalog);
    type_text(&mut open, "Fourth, after the count began.");
    assert!(open.accept(1, 3, answer));
    assert_eq!(open.status(), EstimateStatus::Updating);
    // The last total can still be read, but its ranges aren't offered for the new text.
    assert_eq!(open.estimate().unwrap().total(), before);
    assert!(open.own_tokens().is_none());
    let answer = count(&open, &catalog);
    assert!(!open.accept(1, 4, answer));
    assert_eq!(
        open.own_tokens().unwrap().text,
        "Fourth, after the count began."
    );
}

#[test]
fn an_answer_never_reaches_another_draft_of_the_same_name() {
    let (one, two) = (TempDir::new().unwrap(), TempDir::new().unwrap());
    agent_file(one.path(), "a", "One.\n");
    agent_file(two.path(), "a", "Two.\n");
    let (first, catalog) = open_agent(one.path(), 1);
    let (mut second, _) = open_agent(two.path(), 2);
    assert!(!second.accept(1, 1, count(&first, &catalog)));
    assert!(second.estimate().is_none());
    assert_eq!(second.status(), EstimateStatus::Updating);
}

#[test]
fn a_failed_count_says_so_and_leaves_the_draft() {
    let temp = TempDir::new().unwrap();
    agent_file(temp.path(), "a", "Text.\n");
    let (mut open, catalog) = open_agent(temp.path(), 1);
    type_text(&mut open, "Edited.");
    open.accept(1, 2, Err("it stopped".to_owned()));
    assert_eq!(
        open.status(),
        EstimateStatus::Failed("it stopped".to_owned())
    );
    assert_eq!(open.draft.agent.instructions, "Edited.");
    assert!(open.draft.save(&catalog).is_ok());
    // The next count clears it.
    open.wanted += 1;
    let answer = count(&open, &catalog);
    open.accept(1, 3, answer);
    assert_eq!(open.status(), EstimateStatus::Ready);
}

#[test]
fn a_file_changed_outside_is_followed_or_reported() {
    let temp = TempDir::new().unwrap();
    agent_file(temp.path(), "a", "Text.\n");
    let (mut open, catalog) = open_agent(temp.path(), 1);
    agent_file(temp.path(), "a", "Theirs.\n");
    let form = open.form();
    let answer = count(&open, &catalog);
    open.accept(1, 1, answer);
    assert_eq!(open.draft.agent.instructions, "Theirs.");
    assert_ne!(open.form(), form);
    assert_eq!(open.conflict, None);

    type_text(&mut open, "Mine.");
    fs::remove_file(temp.path().join(".agents/bruk/agents/a.md")).unwrap();
    let answer = count(&open, &catalog);
    open.accept(1, 2, answer);
    assert_eq!(open.conflict, Some(DiskState::Deleted));
    assert_eq!(open.draft.agent.instructions, "Mine.");
}

#[test]
fn a_missing_id_is_no_problem_until_the_first_try_to_save() {
    let temp = TempDir::new().unwrap();
    let catalog = BrukCatalog::load_for_project(temp.path());
    let mut open = OpenAgent::new(1, AgentDraft::new(temp.path(), None));
    open.wanted = 1;
    let answer = count(&open, &catalog);
    open.accept(1, 1, answer);
    assert_eq!(open.status(), EstimateStatus::Empty);
    assert_eq!(open.problems().count(), 0);
    open.tried_to_save = true;
    assert_eq!(open.problems().next().unwrap().field, AgentField::Id);
}

#[test]
fn a_draft_saved_or_kept_under_another_name_counts_again() {
    let temp = TempDir::new().unwrap();
    agent_file(temp.path(), "a", "Text.\n");
    let (open, _) = open_agent(temp.path(), 1);
    let key = |target| AgentKey {
        project: "app".to_owned(),
        target,
    };
    let (new, saved) = (
        key(AgentTarget::New(1)),
        key(AgentTarget::Saved("a".into())),
    );
    let mut editors = AgentEditors {
        active: Some(new.clone()),
        drafts: BTreeMap::from([(new.clone(), open)]),
        ..AgentEditors::default()
    };
    // The same name keeps the count that's running, whose answer will find it.
    editors.rename(&new, &new, |_| {});
    assert!(editors.drafts[&new].counting);
    // Another doesn't wait for an answer that can't.
    editors.rename(&new, &saved, |open| open.saving = false);
    assert_eq!(editors.active, Some(saved.clone()));
    assert!(!editors.drafts.contains_key(&new));
    assert!(!editors.drafts[&saved].counting);
    // One that was discarded meanwhile doesn't come back.
    editors.drafts.clear();
    editors.rename(&new, &saved, |_| {});
    assert!(editors.drafts.is_empty());
}
