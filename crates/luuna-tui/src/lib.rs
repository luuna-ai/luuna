pub mod agent_context;
/// The Luuna section and rule R86, shared with Missions, Atlas and Beacon (ADR 0086).
#[path = "../../luuna-missions/src/agent_onboarding.rs"]
#[allow(
    dead_code,
    reason = "the file is shared with Missions, Atlas and Beacon (ADR 0086); the terminal client uses rule R86 only"
)]
mod agent_onboarding;
pub mod app;
pub mod app_agent;
pub mod audit_view;
pub mod bridge;
pub mod builders;
pub mod cli;
pub mod client;
pub mod commands;
pub mod components;
pub mod config;
pub mod copy;
pub mod credentials;
pub mod detect;
pub mod failures;
pub mod form;
pub mod format;
pub mod frame;
pub mod guide;
pub mod harness;
pub mod help;
pub mod input;
pub mod jev;
pub mod js;
pub mod keys;
pub mod layout;
pub mod library;
pub mod map;
pub mod prime;
pub mod projections;
pub mod protocol;
pub mod refs;
pub mod sandbox;
pub mod scope;
pub mod scroll;
pub mod setup;
pub mod sidebar;
pub mod terminal;
pub mod text;
pub mod theme;
pub mod ui;
pub mod views;
pub mod watch;
pub mod workbench;
