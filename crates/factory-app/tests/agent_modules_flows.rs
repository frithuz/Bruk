//! Headless Native Shell UI tests for everything behind the `agent_modules` build flag.
//!
//! Build flags are process-wide, so every test in this binary turns the flag on first and tests
//! that need it off live in the other test binaries.

mod common;

use std::time::Duration;

use factory_flags::Flag;
use nsh_testing::Headless;
use tempfile::TempDir;

#[allow(unused_imports)]
use common::*;

const SWITCH: &str = "role:button[Use the new agent module]";

/// Presses the switch once launch probes have settled, pressing again only if the press was
/// dropped (see `select_provider`), and waits for `feedback`.
fn flip_switch(app: &mut Headless, feedback: &str) {
    app.wait_for("id:prefs-claude-agent-module").unwrap();
    app.idle(Duration::from_millis(750)).unwrap();
    for _ in 0..5 {
        app.press(SWITCH).unwrap();
        if app
            .wait_for_within(feedback, Duration::from_secs(1))
            .is_ok()
        {
            return;
        }
    }
    app.wait_for(feedback).unwrap();
}

#[test]
fn each_agent_has_a_use_the_new_agent_module_switch_that_persists() {
    factory_flags::testing::enable(Flag::AgentModules);
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");

    {
        let mut app = start_with_db(db_path.clone());
        app.press_key("mod+,").unwrap();
        flip_switch(&mut app, "Claude will run through its agent module.");
    }

    // The switch is saved: after a restart, pressing it turns it off again.
    let mut app = start_with_db(db_path);
    app.press_key("mod+,").unwrap();
    flip_switch(&mut app, "Claude will run through the Claude CLI.");
}
