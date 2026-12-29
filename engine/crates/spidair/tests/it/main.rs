//! Integration tests of the `spidair` crate, one binary (`cargo nextest run -p spidair`): each former
//! `tests/<name>.rs` is module `<name>`, shared helpers are declared once here.
#![cfg_attr(
    not(unix),
    allow(
        dead_code,
        reason = "many tests are unix-only (fake shell tools, file modes, /proc), so their helpers are unused off unix"
    )
)]
mod support;

mod afk_note_pty;
mod archive_workflow;
mod board_pty;
mod browser_exit_pty;
mod browser_idle_pty;
mod browser_setup;
mod browser_tab_pty;
mod build_watch;
mod builtin_agents;
mod cache_idle_pty;
mod cache_switch_pty;
mod chaos_pty;
mod cli;
mod compaction_e2e;
mod config_discovery;
mod conversation_switch_pty;
mod dep_updates;
mod edit_pane_pty;
mod esc_wait_pty;
mod exit_pty;
mod exit_resume_hint_pty;
mod ext_cli;
mod ext_effects;
#[cfg(unix)]
mod ext_herdr;
mod ext_install;
mod ext_line;
mod ext_port;
mod ext_print;
mod ext_rpc;
mod ext_tools_e2e;
mod ext_user;
mod external_provider_e2e;
mod find_bar_pty;
mod finished_run_answer_pty;
mod footer_context;
mod git_tab_pty;
mod golden_path;
mod headless_compaction_e2e;
mod hold_to_speak_pty;
mod hostile_startup_pty;
mod idle_voice;
mod import_panel_e2e;
mod imported_session_folder;
mod install;
mod interactive_commands_pty;
mod interactive_pty;
mod io_cmds_pty;
mod lazy_tools_e2e;
mod leftovers_at_quit;
mod local_core_adapter;
mod login_external_pty;
mod mcp_e2e;
mod models_dev_auto_pty;
mod night_sessions_big;
mod night_sessions_compact;
mod night_sessions_first_turn;
mod night_sessions_kill;
mod night_sessions_truncate;
mod night_sessions_two_panes;
mod night_sessions_writers;
mod night_subagents_hierarchy;
#[cfg(unix)]
mod opening_pty;
mod operator_replay;
mod operator_reply_pty;
mod owed_results_pty;
mod panel_host;
mod panic_pty;
mod paste_file_pty;
mod plan_hooks_budgets;
mod plan_mode_e2e;
#[cfg(unix)]
mod plan_mode_pty;
mod poison_corpus;
mod profile_e2e;
mod prompt_selection_pty;
mod provider_switch_e2e;
mod providers_import;
mod pty_commands_e2e;
mod queue_side_pty;
mod reminders_pty;
mod responses_level_e2e;
mod restart_away_pty;
mod restart_pty;
mod resume_copy_replay;
#[cfg(unix)]
mod resume_folder_pty;
mod resume_keeps_cache;
mod resume_load;
mod resume_rows_pty;
mod rewind_tui;
mod role_bash_e2e;
mod rpc_cli;
mod rpc_context;
mod rpc_pi_compare;
mod rpc_pi_parity;
mod rpc_subagent_e2e;
mod rpc_tools;
mod scenario_big_session_pty;
mod scenario_files_pty;
mod scenario_flows_pty;
mod scenario_keys_pty;
mod scenario_queue_pty;
mod scenario_rename_pty;
mod scenario_restart_pty;
mod scenario_signals_pty;
mod scenario_tabs_pty;
mod scenario_views_pty;
#[cfg(unix)]
mod secret_guard_settings_e2e;
mod session_by_id_pty;
mod session_damage_pty;
mod settings_click_pty;
mod side_focus_pty;
mod side_tabs_pty;
mod slow_subscriber_pty;
mod start_hang_pty;
mod start_hang_windows;
mod start_servers_pty;
mod startup_notice_pty;
mod steer_queue_pty;
mod stop_on_exit;
mod subagent_budget_e2e;
mod subagent_first_request_e2e;
mod subagent_hang_e2e;
mod subagent_model_approval_e2e;
mod subagent_queue_e2e;
mod subagent_restart_e2e;
mod subagent_tools;
mod swarm_depth;
mod swarm_e2e;
mod switch_flows;
mod system_turn_order;
mod tools_e2e;
mod tty_input_pty;
mod ui_tabs_e2e;
mod unattended_pty;
mod untrusted_agent_approval;
mod update_cmd;
mod usage_limit_pty;
mod usage_pty;
mod verify_mutants;
mod web_tools;
mod welcome_recent;
mod windows_conpty;
mod windows_console;
