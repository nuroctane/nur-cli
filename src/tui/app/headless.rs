//! Runs a TUI slash command without a terminal, so chat clients get the TUI's own behaviour.
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::{new_app, Cell, HEADLESS_PROCESS};
use crate::agent::{Session, SharedMode};
use crate::api::ApiClient;
use crate::config::Config;
use crate::usage::UsageTracker;

/// Session state a command can change that the next turn's prompt carries.
#[derive(Clone, Default)]
pub struct CommandContext {
    pub bro: bool,
    pub goal: Option<String>,
    pub notes: Vec<String>,
    pub sticky_skills: Vec<String>,
}

pub struct CommandInput {
    pub client: ApiClient,
    pub cfg: Config,
    pub cwd: PathBuf,
    pub permission_mode: SharedMode,
    pub approved_tools: Arc<Mutex<HashSet<String>>>,
    pub approved_domains: Arc<Mutex<HashSet<String>>>,
    pub prewalk_override: Arc<Mutex<Option<String>>>,
    pub session: Session,
    pub usage: UsageTracker,
    pub context: CommandContext,
    pub signed_in: bool,
}

pub struct CommandOutcome {
    pub text: String,
    /// A prompt the command would have sent; the caller runs it as a turn.
    pub turn: Option<String>,
    /// The command opened a picker or form only the terminal can show.
    pub needs_terminal: bool,
    pub timed_out: bool,
    /// False after a command such as /logout removed the credential.
    pub signed_in: bool,
    pub client: ApiClient,
    pub cfg: Config,
    /// None when the command kept the session for background work it never finished.
    pub session: Option<Session>,
    pub usage: Option<UsageTracker>,
    pub context: CommandContext,
}

/// Runs `raw` and waits up to `budget` for the background work it starts.
pub fn run_command(input: CommandInput, raw: &str, budget: Duration) -> CommandOutcome {
    HEADLESS_PROCESS.store(true, std::sync::atomic::Ordering::Relaxed);
    let mut app = new_app(
        input.client,
        input.cfg,
        input.cwd,
        input.permission_mode,
        input.session,
        input.usage,
    );
    app.headless = true;
    app.authed = input.signed_in;
    app.approved_tools = input.approved_tools;
    app.approved_domains = input.approved_domains;
    app.prewalk_override = input.prewalk_override;
    app.bro = input.context.bro;
    app.session_goal = input.context.goal;
    app.pending_btw = input.context.notes;
    app.sticky_skills = input.context.sticky_skills;
    let first = app.cells.len();
    app.run_command(raw);
    let deadline = Instant::now() + budget;
    let mut timed_out = false;
    loop {
        app.poll_startup();
        app.poll_slash_jobs();
        if app.startup.idle() && app.slash_jobs.is_empty() {
            break;
        }
        if Instant::now() >= deadline {
            timed_out = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let text = app.cells[first..]
        .iter()
        .filter_map(|cell| match cell {
            Cell::Info { text, .. } | Cell::Assistant { text, .. } => Some(text.clone()),
            Cell::Tool { name, result, .. } => Some(match result {
                Some(result) => format!("{name}: {result}"),
                None => name.clone(),
            }),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n\n");
    let needs_terminal = app.modal_focus().is_some();
    let session = app.session.take().map(|session| *session);
    let usage = app.usage.take().map(|usage| *usage);
    CommandOutcome {
        text,
        turn: app.headless_turn.take(),
        needs_terminal,
        timed_out,
        signed_in: app.authed,
        context: CommandContext {
            bro: app.bro,
            goal: app.session_goal.take(),
            notes: std::mem::take(&mut app.pending_btw),
            sticky_skills: std::mem::take(&mut app.sticky_skills),
        },
        client: app.client.clone(),
        cfg: app.cfg.clone(),
        session,
        usage,
    }
}
