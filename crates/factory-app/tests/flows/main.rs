//! The app's headless flows, in one test binary. Every binary here links the whole app, so a file of
//! its own beside this directory would add that link to each build. Add a module instead, and pick one
//! with its name: `pnpm test:ui -E 'test(/^reset_flows::/)'`.
//!
//! Run them with nextest, as the pnpm scripts do. It gives each test a process of its own, which some
//! count on: they quit Bruk, which stops every child process, or turn on a build flag. Under `cargo
//! test` those would reach the tests beside them.

mod agent_modules_flows;
mod automatic_start_flows;
mod builtin_agent_flows;
mod chart_editor_flows;
mod chat_and_home_flows;
mod common;
mod documentation_flows;
mod internet_access_policy;
mod keyboard_navigation;
mod long_text_layout;
mod machines_flows;
mod module_chrome_flows;
mod module_packages_flows;
mod module_slots_flows;
mod module_views_flows;
mod pause_flows;
mod providers_and_settings_flows;
mod quit_flows;
mod recovery_flows;
mod reset_flows;
mod run_page;
mod run_page_bench;
mod shell_and_ops_flows;
mod workflow_files_flows;
mod workflow_manual;
mod workflows_flows;
mod workspace_page_flows;
