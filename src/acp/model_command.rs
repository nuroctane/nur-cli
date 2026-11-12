use std::sync::Arc;

use agent_client_protocol::v1::{schema, ConnectionTo, Responder};
use agent_client_protocol::Client;
use tokio_util::sync::CancellationToken;

use super::{choice_picker, fetch_models, invalid, send_text, session_options, set_model, Entry};
use crate::agent::Session;
use crate::usage::UsageTracker;

struct ActiveCancellation {
    entry: Arc<Entry>,
    token: CancellationToken,
}

impl Drop for ActiveCancellation {
    fn drop(&mut self) {
        self.token.cancel();
        if let Ok(mut active) = self.entry.cancel.lock() {
            *active = None;
        }
    }
}

pub async fn run(
    entry: Arc<Entry>,
    mut guard: tokio::sync::OwnedMutexGuard<Option<(Session, UsageTracker)>>,
    argument: String,
    connection: ConnectionTo<Client>,
    session_id: schema::SessionId,
    responder: Responder<schema::PromptResponse>,
    elicitation: bool,
) -> agent_client_protocol::Result<()> {
    let mut model = argument.trim().to_string();
    if model.is_empty() || model == "list" {
        let cancel = CancellationToken::new();
        if let Ok(mut active) = entry.cancel.lock() {
            *active = Some(cancel.clone());
        }
        let _active = ActiveCancellation {
            entry: entry.clone(),
            token: cancel.clone(),
        };
        let config = entry
            .runner
            .lock()
            .map_err(|_| agent_client_protocol::Error::internal_error())?
            .config
            .clone();
        let result = tokio::select! {
            _ = cancel.cancelled() => return responder.respond(schema::PromptResponse::new(schema::StopReason::Cancelled)),
            result = tokio::task::spawn_blocking(move || fetch_models(&config)) => result,
        };
        let models = match result {
            Ok(Ok(models)) => models,
            Ok(Err(error)) => return responder.respond_with_error(error),
            Err(_) => {
                return responder.respond_with_error(agent_client_protocol::Error::internal_error())
            }
        };
        *entry
            .models
            .lock()
            .map_err(|_| agent_client_protocol::Error::internal_error())? = models.clone();
        if model == "list" || !elicitation {
            send_text(
                &connection,
                &session_id,
                &format!("Models:\n{}\nChoose with /model <id>.", models.join("\n")),
            )?;
            connection.send_notification(schema::SessionNotification::new(
                session_id,
                schema::SessionUpdate::ConfigOptionUpdate(schema::ConfigOptionUpdate::new(
                    session_options(&entry)?,
                )),
            ))?;
            return responder.respond(schema::PromptResponse::new(schema::StopReason::EndTurn));
        }
        let choices = models
            .into_iter()
            .map(|model| schema::EnumOption::new(model.clone(), model))
            .collect();
        let selected = choice_picker::choose(
            &connection,
            &session_id,
            &cancel,
            "model",
            "a model",
            choices,
        )
        .await;
        if cancel.is_cancelled() {
            return responder.respond(schema::PromptResponse::new(schema::StopReason::Cancelled));
        }
        model = match selected {
            Ok(Some(model)) => model,
            Ok(None) => {
                send_text(&connection, &session_id, "Model selection cancelled.")?;
                return responder.respond(schema::PromptResponse::new(schema::StopReason::EndTurn));
            }
            Err(error) => return responder.respond_with_error(error),
        };
    }
    if model.is_empty() {
        return responder.respond_with_error(invalid("model id is empty"));
    }
    let worker_entry = entry.clone();
    let selected = model.clone();
    let result =
        tokio::task::spawn_blocking(move || set_model(&worker_entry, &mut guard, &selected)).await;
    match result {
        Ok(Ok(())) => {}
        Ok(Err(error)) => return responder.respond_with_error(error),
        Err(_) => {
            return responder.respond_with_error(agent_client_protocol::Error::internal_error())
        }
    }
    send_text(
        &connection,
        &session_id,
        &format!("Model switched to {model}."),
    )?;
    connection.send_notification(schema::SessionNotification::new(
        session_id,
        schema::SessionUpdate::ConfigOptionUpdate(schema::ConfigOptionUpdate::new(
            session_options(&entry)?,
        )),
    ))?;
    responder.respond(schema::PromptResponse::new(schema::StopReason::EndTurn))
}
