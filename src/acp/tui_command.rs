//! TUI slash commands in chat: the TUI's own code runs headlessly and its output becomes chat text.
use std::sync::Arc;
use std::time::Duration;

use agent_client_protocol::v1::{schema, ConnectionTo, Responder};
use agent_client_protocol::Client;
use tokio_util::sync::CancellationToken;

use super::{send_text, serve_turn, session_options, Entry, TurnClient};
use crate::agent::Session;
use crate::tui::headless::{self, CommandContext, CommandInput};
use crate::usage::UsageTracker;

type Turn = tokio::sync::OwnedMutexGuard<Option<(Session, UsageTracker)>>;

const BUDGET: Duration = Duration::from_secs(90);

/// Commands whose job belongs to the chat app itself, answered with where to find it there.
pub fn app_owned(command: &str, cwd: &std::path::Path) -> Option<String> {
    Some(match command {
        "/exit" | "/quit" => "Close this chat's tab to end it.".into(),
        "/clear" => "Use the chat's own clear or new-chat action; Nur keeps the full context until then.".into(),
        "/new" => "Start a new chat to begin a fresh Nur session.".into(),
        "/sessions" | "/resume" => "Past chats are in the chat history list; open one there to resume it.".into(),
        "/takeover" | "/hijack" => "Importing another agent's session runs in Nur's terminal: `nur` then /takeover.".into(),
        "/cd" => format!("This chat runs in {}. Open a chat in another folder to work there.", cwd.display()),
        "/theme" | "/tips" => "Themes and keyboard tips belong to Nur's terminal interface; the chat follows the app's theme.".into(),
        "/loop" | "/fusion" => "This runs its own repeating or multi-model turns, which only Nur's terminal hosts. Run it there.".into(),
        "/image" => "Attach images with the composer's attach button or by pasting them.".into(),
        "/steer" => "Send a message while a turn runs and the chat steers or queues it.".into(),
        "/graph" | "/sidegraph" | "/swarm" | "/subagents" | "/agents" => {
            "Live graph and subagent panes draw only in Nur's terminal; the chat shows each tool and subagent as it runs.".into()
        }
        _ => return None,
    })
}

pub async fn run(
    entry: Arc<Entry>,
    mut guard: Turn,
    raw: String,
    connection: ConnectionTo<Client>,
    session_id: schema::SessionId,
    responder: Responder<schema::PromptResponse>,
    elicitation: bool,
) -> agent_client_protocol::Result<()> {
    let worker = entry.clone();
    let command = raw.clone();
    let result = tokio::task::spawn_blocking(move || {
        let outcome = execute(&worker, &mut guard, &command);
        (guard, outcome)
    })
    .await;
    let (guard, outcome) = match result {
        Ok((guard, Ok(outcome))) => (guard, outcome),
        Ok((_, Err(error))) => return responder.respond_with_error(error),
        Err(_) => {
            return responder.respond_with_error(agent_client_protocol::Error::internal_error())
        }
    };
    let mut text = outcome.text;
    if outcome.needs_terminal {
        text.push_str("\n\nThe next step is a picker that only Nur's terminal shows. Run the command there to finish it.");
    }
    if outcome.timed_out {
        text.push_str(
            "\n\nThis is still running in the background; its result was not ready in time.",
        );
    }
    send_text(&connection, &session_id, text.trim())?;
    connection.send_notification(schema::SessionNotification::new(
        session_id.clone(),
        schema::SessionUpdate::ConfigOptionUpdate(schema::ConfigOptionUpdate::new(
            session_options(&entry)?,
        )),
    ))?;
    let Some(prompt) = outcome.turn else {
        return responder.respond(schema::PromptResponse::new(schema::StopReason::EndTurn));
    };
    let refusal = entry
        .signed_out
        .lock()
        .ok()
        .and_then(|reason| reason.clone());
    if let Some(reason) = refusal {
        return responder.respond_with_error(
            agent_client_protocol::Error::auth_required()
                .data(format!("{reason}\nSign in with /login to use this chat.")),
        );
    }
    let prompt = with_command_context(&entry, prompt);
    let cancel = CancellationToken::new();
    if let Ok(mut active) = entry.cancel.lock() {
        *active = Some(cancel.clone());
    }
    serve_turn(
        entry,
        guard,
        prompt,
        cancel,
        responder,
        TurnClient {
            session_id,
            cx: connection,
            elicitation,
        },
    )
    .await
}

struct Executed {
    text: String,
    turn: Option<String>,
    needs_terminal: bool,
    timed_out: bool,
}

fn execute(entry: &Entry, guard: &mut Turn, raw: &str) -> agent_client_protocol::Result<Executed> {
    let internal = || agent_client_protocol::Error::internal_error();
    let (session, usage) = guard
        .take()
        .ok_or_else(|| super::invalid("session unavailable"))?;
    let kept = session.clone();
    let runner = entry.runner.lock().map_err(|_| internal())?.clone();
    let mut context = entry
        .command_context
        .lock()
        .map_err(|_| internal())?
        .clone();
    context.sticky_skills = entry.sticky_skills.lock().map_err(|_| internal())?.clone();
    let signed_in = entry
        .signed_out
        .lock()
        .map(|reason| reason.is_none())
        .unwrap_or(false);
    let outcome = headless::run_command(
        CommandInput {
            client: runner.client.clone(),
            cfg: runner.config.clone(),
            cwd: entry.cwd.clone(),
            permission_mode: entry.permission_mode.clone(),
            approved_tools: runner.approved_tools.clone(),
            approved_domains: runner.approved_domains.clone(),
            prewalk_override: runner.prewalk_override.clone(),
            session,
            usage,
            context,
            signed_in,
        },
        raw,
        BUDGET,
    );
    let session = outcome.session.unwrap_or(kept);
    let usage = outcome.usage.unwrap_or_else(|| {
        let mut usage = UsageTracker::new(
            session.id.clone(),
            outcome.cfg.model.clone(),
            entry.cwd.clone(),
        );
        usage.set_provider(outcome.cfg.provider.clone());
        usage
    });
    **guard = Some((session, usage));
    if outcome.signed_in != signed_in {
        *entry.signed_out.lock().map_err(|_| internal())? =
            (!outcome.signed_in).then(|| "Nur is signed out.".to_string());
    }
    {
        let mut runner = entry.runner.lock().map_err(|_| internal())?;
        let runner = Arc::make_mut(&mut *runner);
        runner.client = outcome.client;
        runner.config = outcome.cfg;
    }
    let CommandContext {
        bro,
        goal,
        notes,
        sticky_skills,
    } = outcome.context;
    *entry.sticky_skills.lock().map_err(|_| internal())? = sticky_skills;
    *entry.command_context.lock().map_err(|_| internal())? = CommandContext {
        bro,
        goal,
        notes,
        sticky_skills: Vec::new(),
    };
    Ok(Executed {
        text: outcome.text,
        turn: outcome.turn,
        needs_terminal: outcome.needs_terminal,
        timed_out: outcome.timed_out,
    })
}

/// The TUI's turn framing for state commands set: plain-words mode, the session goal, one-off notes.
pub fn with_command_context(entry: &Entry, prompt: String) -> String {
    let Ok(mut context) = entry.command_context.lock() else {
        return prompt;
    };
    if !context.bro && context.goal.is_none() && context.notes.is_empty() {
        return prompt;
    }
    let notes = std::mem::take(&mut context.notes);
    crate::tui::compose_turn_prompt(context.bro, &[], context.goal.as_deref(), &notes, &prompt)
}
