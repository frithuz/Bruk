//! Reactive per-surface application state backed by `factory-core` and SQLite.
//!
//! Each domain of the app (the window around the pages, the projects, chats, runs, the work queue,
//! the Inbox, Preferences, …) has a module here that keeps the domain's state in a signal of its
//! own, with the functions the views call, re-exported below. A change to one domain draws again
//! only what reads that domain.

pub mod accounts;
pub mod agent_editor;
mod agent_pages;
pub mod artifacts;
pub mod audit;
pub mod chart_editor;
mod chats;
mod commands;
mod dashboard;
mod database_move;
mod demo;
mod events;
mod folder_icon;
mod github_auth;
mod home;
mod host;
mod identity;
mod in_flight;
pub use identity::{pressed_notification, profile_title, uses_memory_secrets, window_title};
mod inbox;
mod issue_sources;
mod jitter;
mod jobs;
mod json_export;
pub use json_export::export_json_file;
mod load;
mod machines;
mod main_window;
mod manual_start;
mod mcp;
mod module_pages;
mod module_picker;
mod module_views;
mod pause;
pub use pause::{toggle_pause_all_work, work_pause_label, work_pause_message};
mod preferences;
mod project_settings;
mod projects;
mod quit;
mod reset;
pub mod review;
mod run_form;
pub mod run_page;
mod runs;
mod secret_picks;
mod secrets;
mod shell;
mod state;
mod step_types;
pub mod telemetry;
pub mod tool_output;
mod updater;
mod work_queue;
mod workflow_editor;
mod workflows_overview;
mod workspace;
mod workspace_read;

#[cfg(test)]
mod tests;

pub use agent_pages::{
    AgentModulePage, InstallActivity, SignInActivity, agent_badge, agent_label, agent_module_page,
    agent_selectable, agent_turned_off, cancel_agent_module_install, cancel_agent_module_sign_in,
    check_agent_module_status, ensure_agent_module_page, install_agent_module,
    is_openable_sign_in_url, load_agent_module_page, offered_agents, open_agent_module_sign_in_url,
    pin_agent_module_version, refresh_agent_module_status, replace_builtin_modules,
    rollback_agent_module_version, run_agent_module_action, set_agent_module_setting,
    sign_in_agent_module, sign_out_agent_module, try_agent_again,
};
pub use chats::access::{
    ChatLock, ChatLockAction, FrozenChat, SignInNeeded, active_chat_lock, chat_summary_lock,
    start_fresh_from_chat,
};
pub use chats::attachments::{
    PendingChatAttachment, add_chat_attachment_uris, add_chat_attachments,
    add_pasted_chat_attachment, chat_pending_attachments, file_uri_to_path, remove_chat_attachment,
};
pub use chats::composer::{
    NoChatAgent, account_effort_label, chat_account_options, chat_agent_options,
    chat_default_effort_label, chat_default_model_label, chat_effort_options, chat_model_options,
    chat_new_account, chat_new_agent, chat_new_effort, chat_new_model, chat_new_provider,
    chat_new_sandbox, chat_new_workspace, chat_no_agent, chat_provider_options,
    chat_worktree_available, effort_label, provider_effort_options, provider_model_options,
    retry_new_chat_account, set_active_chat_sandbox, set_chat_new_account, set_chat_new_agent,
    set_chat_new_effort, set_chat_new_model, set_chat_new_provider, set_chat_new_sandbox,
    set_chat_new_workspace, watch_chat_new_model_agent,
};
pub use chats::git::{
    ActiveChatChanges, ChatGitSummary, active_chat_changes, apply_active_chat_to_checkout,
    ask_agent_to_commit_active_chat, chat_changes_open, open_active_chat_in_terminal,
    refresh_active_chat_changes, toggle_chat_changes,
};
pub use chats::prune::{
    can_prune_merged_worktrees, prune_merged_worktrees, pruning_merged_worktrees,
};
pub use chats::refusal::{ChatSendFix, ChatSendRefusal, chat_send_blocked, chat_send_refusal};
pub use chats::settings_change::{
    ChatSettingsChange, active_chat_settings_change, keep_chat_settings_change,
    undo_chat_settings_change,
};
pub use chats::turns::{send_chat_message, stop_active_chat};
pub use chats::{
    ActiveChatContext, ActiveChatMeta, ChatEntryRow, ChatLeftOutMcp, ChatMcpOffer,
    active_chat_context, active_chat_id, active_chat_left_out_mcp, active_chat_meta,
    active_chat_permission_prompts, active_chat_rows, add_back_chat_mcp_server,
    allow_chat_permission_once, answer_chat_permission, archive_chat,
    archived_chat_summaries_for_project, chat_context_open, chat_counts_for_project,
    chat_mcp_offer, chat_summaries_for_project, chat_try_again_offer, delete_chat,
    deny_chat_permission, flush_chat_saves, open_chats_for_project, select_chat,
    start_chat_without_mcp_server, start_chat_without_mcp_servers, start_new_chat,
    toggle_chat_context, try_chat_again, try_chat_turn_again, unarchive_chat,
};
pub use commands::{
    BUILTIN_SHORTCUTS, ModuleCommand, ModuleMenuEntry, ModuleStatusItem, ModuleToolbarAction,
    ModuleToolbarItem, available_module_commands, command_context, command_palette_open,
    module_command, module_command_running, module_commands, module_menu_entries, module_shortcuts,
    module_statusbar_items, module_toolbar_items, run_module_command, selected_step,
    set_command_palette_open, toggle_command_palette,
};
pub use dashboard::{
    DashboardAction, DashboardStatus, DashboardTarget, DashboardWork, dashboard_filter_options,
    dashboard_granularity, dashboard_project_filter, dashboard_snapshot, dashboard_work,
    set_dashboard_granularity, set_dashboard_project_filter, step_dashboard_period,
    toggle_tokens_show_table, tokens_show_table,
};
pub use database_move::{confirm_database_cloned, confirm_database_moved};
pub use demo::{demo_mode, set_demo_mode, toggle_demo_mode};
pub use events::{AppEvent, AppEvents, EventFeed, NoEvent, Subscription, app_events};
/// The built-in modules that reach nothing until asked to (GitHub Issues), which isolated tests
/// load in place of every built-in module.
pub use factory_modules::offline_builtin_modules;
pub use folder_icon::{
    folder_icon_available, folder_icon_error, folder_icon_on, toggle_folder_icon,
};
pub use home::{
    complete_home_setup, db_path_display, home_paths_display, home_root, home_root_display,
    home_setup_error, home_setup_root_input, home_setup_target_has_database, needs_home_setup,
    project_is_managed, set_home_setup_root_input,
};
pub use host::{module_host, module_host_slot};
pub use in_flight::{StillBusy, WorkInFlight, wait_outside, work_in_flight};
pub use inbox::conversations::{answer_draft, send_answers, sending_answers, set_answer_draft};
pub use inbox::setup::{inbox_dismiss_setup_item, inbox_fix_setup_item};
pub use inbox::{
    ReviewAction, inbox_allow_for_run, inbox_allow_once, inbox_always_allow,
    inbox_always_allow_open, inbox_always_allow_pattern, inbox_answer_question,
    inbox_answer_review, inbox_answered_expanded, inbox_approve_review, inbox_choose_review,
    inbox_deny_selected, inbox_edited_command, inbox_editing_command, inbox_feedback, inbox_filter,
    inbox_grant_more_attempts, inbox_let_agent_decide, inbox_note_draft, inbox_open_selected_run,
    inbox_primary_answer, inbox_question_choice, inbox_quick_allow, inbox_quick_deny,
    inbox_request_changes, inbox_secondary_deny_shortcut, inbox_select_relative,
    inbox_select_request, inbox_selected_answered, inbox_selected_id, inbox_selected_pending,
    inbox_state, inbox_stop_exhausted_run, inbox_waiting_rules_open, pending_inbox_count,
    set_inbox_always_allow_pattern, set_inbox_edited_command, set_inbox_filter,
    set_inbox_note_draft, set_inbox_question_choice, toggle_inbox_always_allow_open,
    toggle_inbox_answered_expanded, toggle_inbox_editing_command, toggle_inbox_waiting_rules,
    toggle_snooze_notifications,
};
pub use issue_sources::{
    IssueSourceInfo, IssueSourcePage, ensure_issue_source_page, issue_source, issue_source_name,
    issue_source_page, issue_source_qualifiers, issue_source_unavailable, issue_sources,
    load_issue_source_page, lookup_work, set_issue_source_setting, tracker_states,
};
pub use machines::{
    add_machine, disconnect_machine, machines, machines_add_drawer_open, machines_changes_expanded,
    machines_fleet, machines_settings_open, machines_update_cores_open, open_machine_in_terminal,
    open_machine_session, reconnect_machine, remove_machine, select_machine, selected_machine,
    selected_machine_id, set_machines_add_drawer_open, set_machines_update_cores_open,
    toggle_machine_project_access, toggle_machines_changes_expanded, toggle_machines_settings_open,
    update_all_suggested_cores, update_machine_core,
};
pub use main_window::{MAIN_WINDOW_ID, hand_over_main_window, main_window};
pub use manual_start::{
    cancel_manual_start, confirm_manual_start, manual_account_rows, manual_start_summary,
    manual_start_warning, set_manual_account,
};
pub use mcp::{
    ListedTool, McpServerError, ProjectMcpView, apply_mcp_fix, chat_mcp_agents,
    list_chat_mcp_tools, open_project_mcp_file, project_mcp_view, set_chat_mcp_trust,
};
pub use module_pages::{
    ModuleInfo, ModulePane, ModulesPage, PackageFailure, PackageStatus, RestartStatus,
    approve_reviewed_package, cancel_module_install, decline_reviewed_package, ensure_modules_page,
    install_module_package, load_modules_page, modules_page, pickable_secrets,
    remove_failed_package, rescan_native_modules, restart_module, run_module_setting_action,
    select_module, set_module_enabled, set_module_setting, uninstall_module_package,
    with_module_packages,
};
pub use module_picker::choose_module_package;
pub use module_views::{
    ModuleRunTab, ModuleView, ModuleViewPlace, hide_module_view, module_inspector_panels,
    module_run_tab_available, module_run_tabs, module_sidebar_section_folded,
    module_sidebar_sections, module_view, redraw_module_view, show_module_view,
    toggle_module_sidebar_section, use_module_view_control,
};
pub use preferences::appearance::{
    ModuleTheme, appearance_settings, close_font_picker, module_themes, open_mono_font_picker,
    open_ui_font_picker, set_appearance_mode, set_mono_font, set_monospace_font_size, set_theme,
    set_ui_font, toggle_compact_sidebar,
};
pub use preferences::machines::{
    add_prefs_machine, available_machine_project_names, check_prefs_machine_core,
    remove_prefs_machine, select_prefs_machine, selected_prefs_machine, selected_prefs_machine_id,
    set_prefs_machine_agent_signed_in, set_prefs_machine_core_update_policy,
    test_prefs_machine_connection, toggle_prefs_machine_project, update_prefs_machine_jump_host,
    update_prefs_machine_max_sessions, update_prefs_machine_ssh_key, update_prefs_machine_user,
};
pub use preferences::{
    GeneralFlag, add_agent_account, add_agent_in_providers, add_named_agent_account,
    clear_preferences_messages, close_preferences, default_projects_dir_display,
    default_projects_dir_path, detected_ssh_auth_sock, open_agent_page, open_modules_preferences,
    open_preferences, open_preferences_tab, open_providers_preferences, preferences,
    preferences_error, preferences_feedback, preferences_focused, preferences_module,
    preferences_open, preferences_tab, remove_agent_account, rename_agent_account,
    reset_preferences_to_defaults, select_provider, selected_provider_id,
    set_default_agent_account, set_default_landing_view, set_default_projects_dir,
    set_preferences_focused, set_preferences_page, set_preferences_tab, set_ssh_auth_sock,
    step_artifact_retention_days, step_log_retention_days, step_max_concurrent_subagents,
    step_max_parallel_steps, toggle_general_flag, toggle_keep_artifacts_forever,
    toggle_keep_worktrees_on_failure,
};
pub use project_settings::{
    active_project_settings, active_project_workflow_settings, add_project_env_var,
    add_project_trusted_host, clear_project_settings_messages, delete_project_intake,
    move_project_intake, open_project_settings, open_project_settings_tab, project_settings_error,
    project_settings_feedback, project_settings_tab, project_source_blocking_runs,
    remove_project_env_var, remove_project_source, remove_project_trusted_host,
    resume_project_intake, save_project_completion_states, save_project_intakes,
    select_project_github_pat, set_project_account_default, set_project_branch_prefix,
    set_project_default_branch, set_project_default_provider, set_project_github_repo,
    set_project_issue_source, set_project_max_concurrent_runs_str, set_project_model_override,
    set_project_network_requests, set_project_permission_timeout, set_project_preferred_runner,
    set_project_sandbox_escapes, set_project_sandbox_mode, set_project_settings_tab,
    step_project_issue_check_minutes, step_project_max_concurrent_runs,
    step_project_max_concurrent_subagents, step_project_max_parallel_steps,
    step_project_step_timeout, toggle_project_account_approval, toggle_project_account_restriction,
    toggle_project_add_working_label, toggle_project_auto_cleanup_worktrees,
    toggle_project_auto_reload_workflows, toggle_project_auto_start,
    toggle_project_inherit_host_path, toggle_project_intake, toggle_project_isolated_worktrees,
    toggle_project_trusted_authors_only, toggle_project_workflow, use_project_github_cli,
};
pub use projects::archive::ProjectArchive;
pub use projects::clone::{
    clone_and_register_project, clone_destination_caption, clone_in_progress, clone_name_input,
    clone_source_input, set_clone_name_input, set_clone_source_input,
};
pub use projects::create::{
    create_branch_input, create_browse_start_dir, create_destination_caption, create_in_progress,
    create_local_repository_project, create_location_input, create_name_input, create_readme,
    set_create_branch_input, set_create_location_input, set_create_name_input,
    toggle_create_readme,
};
pub use projects::removal::{ProjectRemoval, exporting_project};
pub use projects::{
    archived_project_ids, clear_registration_error, is_project_expanded,
    open_or_register_project_path, project_by_id, project_ids, recent_projects, register_project,
    registration_error, select_project, selected_project, selected_project_id,
    toggle_project_expanded, tracked_project_ids,
};
pub use quit::{OpenBruk, close_idle_session, shut_down_for_quit};
pub use reset::{
    ResetFailure, ResetPlaces, ask_to_reset, cancel_reset, reset_bruk,
    reset_bruk_without_signing_out, reset_checking, reset_confirming, reset_failure, reset_places,
    reset_unavailable, resetting,
};
pub use run_form::{
    run_form_account_rows, run_form_inputs, run_form_issue, run_form_issue_search, run_form_issues,
    run_form_missing, run_form_value, set_run_form_account, set_run_form_issue_search,
    set_run_form_value, start_run_from_form, toggle_run_form_issue, workflow_switched_off,
    workflow_switched_off_message,
};
pub use runs::held_back::{
    BranchHold, QueueWait, WorkflowHold, active_workflow_editor_branch_holds,
    active_workflow_editor_hold, project_auto_starts_work, watch_held_back_work,
    work_queue_item_branch_holds, work_queue_item_wait, workflow_branch_holds, workflow_hold,
};
pub use runs::hold::{
    HeldRunBanner, active_held_run_banner, held_runs_for_project, held_runs_for_workflow,
    keep_held_run_lane_version, keep_held_run_settings, open_held_run, restart_held_run_fresh,
    resume_held_run, stop_held_run, undo_held_run_settings, watch_run_access,
};
pub use runs::overview::{
    DEFAULT_RUNS_PAGE_SIZE, RUNS_PAGE_SIZES, RunsFilters, RunsPage, RunsStatusFilter, RunsWorkflow,
    clear_runs_filters, open_run_history_for_workflow, run_counts_for_project, runs_page,
    runs_search, set_runs_page, set_runs_page_size, set_runs_search, set_runs_status_filter,
    set_runs_workflow_filter,
};
pub use runs::project_runs::{
    InspectedRun, InspectedStep, ProjectRun, ProjectRunKind, WaitingRequest,
};
pub use runs::recovery::actions::{
    RecoveryAction, RecoveryBanner, active_recovery_banner, confirm_uncertain_retry,
    continue_recovered_run, recover_run,
};
pub use runs::removal::{RunDeletion, review_run_deletion, run_deleted, selected_run_deleted};
pub use runs::retry::{
    FailedRunBanner, active_failed_run_banner, queue_failed_run_banner, retry_failed_run,
};
pub use runs::view::{
    RunStartGate, StartGateReason, active_run_start_gate, active_workflow_run,
    active_workflow_run_key, active_workflow_run_state, approve_selected_workflow_run_review_gate,
    approve_workflow_run_review_gate, choose_at_workflow_run_review_gate,
    decide_workflow_run_review_gate, edit_active_workflow, open_workflow_run_by_id,
    select_workflow_run_step, set_workflow_run_tab, start_run_step_without_mcp_server,
    start_run_step_without_mcp_servers, steer_workflow_run_step, stop_workflow_run,
    stop_workflow_run_by_id, toggle_pause_workflow_run, toggle_workflow_run_inspector,
    try_run_step_again, workflow_run_inspector_visible, workflow_run_question_rounds,
    workflow_run_selected_step, workflow_run_tab, workflow_run_waiting_review_steps,
};
pub use secret_picks::SettingChange;
pub use secrets::destinations::{
    StoreKey, affected_secrets, find_secret, open_secret_provider, prefer_secret_store,
    preferred_secret_store, secret_destinations, secret_discovery, secret_projects,
    secret_providers, secret_repair, secret_scope, unidentified_bindings,
};
pub use secrets::edit::{
    SecretInput, abandon_secret_operation, create_app_secret, create_credential,
    create_project_secret, delete_remote_secret, delete_secret_by_id, set_project_github_token,
    switch_secret_to_agent_and_steps, toggle_project_exclude_app_secret, update_app_secret_sharing,
    update_secret,
};
pub use secrets::refresh_secret_destinations;
pub use secrets::{
    InheritedAppSecretView, NeededMcpVarStatus, NeededMcpVarView, active_project_env_secrets,
    active_project_github_sign_in, active_project_inherited_app_secrets,
    active_project_needed_mcp_vars, app_env_secrets, apply_secret_fix, clear_secrets_messages,
    credentials, db_path_change_pending, github_token_credentials, keychain_provider_enabled,
    projects_using_github_token, secrets_error, secrets_feedback, secrets_store_status,
    take_secrets_prefill, var_resolves_to_inherited_app_secret,
};
pub use shell::{
    ActiveView, active_view, close_menubar_popover, menubar_anchor_bounds, menubar_popover_open,
    open_dashboard, open_inbox, open_inbox_for_request, open_machines, open_menubar_popover,
    open_project_workflow, open_register_project, open_run_history, open_run_history_for_project,
    open_work_queue, open_work_queue_for_project, open_workspace, set_status_message,
    sidebar_visible, status_message, toggle_menubar_popover, toggle_sidebar,
};
pub use state::{
    PathLookup, active_profile, init_default, init_with_database_path,
    init_with_database_path_and_path_lookup, init_with_home_environment, replace_secret_store,
};
pub use step_types::{StepTypeInfo, module_step_type, module_step_types};
pub use updater::{
    check_bruk_update, check_for_updates, current_app_version, dismiss_updater_banner,
    download_available_update, finish_staged_update, install_and_restart_update,
    open_update_download_url, restart_for_staged_update, stage_update_for_quit,
    updater_banner_visible, updater_state,
};
pub use work_queue::checks::watch_issue_checks;
pub use work_queue::source::{
    preview_project_intake, sync_work_queue, test_and_sync_project_issue_source,
};
pub use work_queue::{
    active_work_queue, all_issue_sources_syncing, approve_work_queue_review,
    has_queued_work_issues, intake_workflow_problem, open_work_queue_issue_url,
    project_issue_source_syncing, queue_unmatched_work_issue, reassign_work_queue_workflow,
    request_changes_work_queue_review, requeue_work_queue_issue, resume_queued_work_for_project,
    resume_work_queue_issue, select_work_queue_issue, selected_work_queue_issue,
    set_work_queue_view_mode, skip_work_queue_issue, start_next_queued_issue,
    start_work_queue_issue, stop_work_queue_issue, toggle_work_queue_inspector,
    toggle_work_queue_unmatched_expanded, work_queue_for_project, work_queue_inspector_visible,
    work_queue_next_check_timing, work_queue_starts_label, work_queue_syncing,
    work_queue_unmatched_expanded, work_queue_view_mode,
};
pub use workflow_editor::{
    active_workflow_editor_workflow_id, close_workflow_editor, close_workflow_editor_run_form,
    open_workflow_editor_for_selected_overview, open_workflow_editor_from_overview,
    open_workflow_editor_run_form, toggle_workflow_editor_inspector,
    workflow_editor_inspector_visible, workflow_editor_run_open,
};
pub use workflows_overview::{
    active_catalog_agents, active_catalog_composites, active_catalog_skills, active_chart_catalog,
    active_project_unloaded_definitions, active_workflows_overview, close_workflows_run_form,
    create_overview_workflow, create_workflow_from_template, delete_overview_workflow,
    duplicate_overview_workflow, duplicate_selected_overview_workflow, export_overview_workflow,
    export_selected_overview_workflow, import_overview_workflow, open_new_workflow_drawer,
    open_run_form, open_workflow_run_from_overview, open_workflows_for_project,
    open_workflows_run_form, project_builtin_workflows_enabled, reload_active_project_catalog,
    reset_workflows_filters, select_workflow_overview, selected_workflow_overview_id,
    set_project_builtin_workflows, set_workflows_filter, set_workflows_new_drawer_open,
    set_workflows_search, set_workflows_sort, toggle_overview_workflow_draft,
    toggle_workflows_inspector, watch_project_definitions, workflows_filter,
    workflows_inspector_visible, workflows_new_drawer_open, workflows_overview_for_project,
    workflows_run_open, workflows_search, workflows_sort,
};
pub use workspace::{
    WorkspaceHealth, WorkspaceInboxItem, WorkspaceIntake, WorkspaceQueue, WorkspaceRunCounts,
    WorkspaceUsage, WorkspaceWorkflow, WorkspaceWorkflows, approve_selected_workspace_run_step,
    close_workspace_run_form, open_workspace_run, open_workspace_run_form, select_workspace_run,
    select_workspace_workflow, selected_workspace_run_id, stop_selected_workspace_run,
    workspace_health, workspace_inbox_items, workspace_queue, workspace_recent_chats,
    workspace_run_counts, workspace_run_inspector, workspace_run_open, workspace_runs,
    workspace_usage, workspace_workflows,
};
pub use workspace_read::watch_window_for_module_views;
