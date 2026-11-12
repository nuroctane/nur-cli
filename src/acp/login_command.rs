//! `/login` inside an ACP chat: the TUI's provider and method choices, saved the way the TUI saves them.
use std::sync::Arc;

use agent_client_protocol::v1::{schema, ConnectionTo, Responder};
use agent_client_protocol::Client;
use tokio_util::sync::CancellationToken;

use super::{
    choice_picker, invalid, provider_picker, send_text, session_options, switch_provider, Entry,
};
use crate::agent::Session;
use crate::oauth::{BrowserLoginProgress, OAuthTokens};
use crate::usage::UsageTracker;

type Turn = tokio::sync::OwnedMutexGuard<Option<(Session, UsageTracker)>>;
type Chat<'a> = (
    &'a ConnectionTo<Client>,
    &'a schema::SessionId,
    &'a CancellationToken,
);

/// What the client can show: forms at all, and fields it masks and keeps out of its transcript.
#[derive(Clone, Copy)]
pub struct LoginClient {
    pub secret_fields: bool,
}

enum Credential {
    Key(String),
    Tokens(OAuthTokens),
}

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
    guard: Turn,
    argument: String,
    connection: ConnectionTo<Client>,
    session_id: schema::SessionId,
    responder: Responder<schema::PromptResponse>,
    client: LoginClient,
) -> agent_client_protocol::Result<()> {
    let cancel = CancellationToken::new();
    if let Ok(mut active) = entry.cancel.lock() {
        *active = Some(cancel.clone());
    }
    let _active = ActiveCancellation {
        entry: entry.clone(),
        token: cancel.clone(),
    };
    let chat = (&connection, &session_id, &cancel);
    let outcome = sign_in(entry.clone(), guard, argument.trim(), chat, client).await;
    if cancel.is_cancelled() {
        return responder.respond(schema::PromptResponse::new(schema::StopReason::Cancelled));
    }
    match outcome {
        Ok(message) => {
            send_text(
                &connection,
                &session_id,
                message.as_deref().unwrap_or("Sign-in cancelled."),
            )?;
            // A sign-in can move the chat to another provider and model; the pickers follow.
            connection.send_notification(schema::SessionNotification::new(
                session_id,
                schema::SessionUpdate::ConfigOptionUpdate(schema::ConfigOptionUpdate::new(
                    session_options(&entry)?,
                )),
            ))?;
            responder.respond(schema::PromptResponse::new(schema::StopReason::EndTurn))
        }
        Err(error) => responder.respond_with_error(error),
    }
}

async fn sign_in(
    entry: Arc<Entry>,
    guard: Turn,
    argument: &str,
    chat: Chat<'_>,
    client: LoginClient,
) -> agent_client_protocol::Result<Option<String>> {
    let (connection, session_id, cancel) = chat;
    let provider_id = if argument.is_empty() {
        match provider_picker::choose(connection, session_id, cancel).await? {
            Some(id) => id,
            None => return Ok(None),
        }
    } else {
        crate::providers::resolve_provider_alias(argument)
            .ok_or_else(|| invalid("unknown provider"))?
            .id
            .to_string()
    };
    let provider =
        crate::providers::by_id(&provider_id).ok_or_else(|| invalid("unknown provider"))?;
    let sidecar = crate::providers::is_sidecar_provider(provider.id);
    let mut methods = Vec::new();
    if provider.browser_auth && !sidecar {
        methods.push(
            schema::EnumOption::new("browser", "Sign in with the browser")
                .description(format!("Opens {}'s own sign-in page.", provider.name)),
        );
        methods.push(
            schema::EnumOption::new("import", "Reuse the vendor CLI's sign-in").description(
                "Copies its refresh token, so whichever tool refreshes second is signed out."
                    .to_string(),
            ),
        );
    }
    if client.secret_fields {
        methods.push(
            schema::EnumOption::new("key", "Paste an API key").description(
                "Nur stores it in its credential store and the chat never records it.".to_string(),
            ),
        );
    }
    let method = match methods.len() {
        0 => {
            return Ok(Some(format!(
                "{} needs an API key, and this app has no masked field to take one. Run `nur auth \
                 login --provider {}` in a terminal instead.",
                provider.name, provider.id
            )))
        }
        1 => methods[0].value.clone(),
        _ => match choice_picker::choose(
            connection,
            session_id,
            cancel,
            "method",
            "how to sign in",
            methods,
        )
        .await?
        {
            Some(method) => method,
            None => return Ok(None),
        },
    };
    let credential = match method.as_str() {
        "key" => {
            let message = if sidecar {
                format!(
                    "Paste your {} API key. {} reads it from {} too.",
                    crate::providers::sidecar_role(provider.id).label,
                    provider.name,
                    provider.env_key
                )
            } else {
                format!(
                    "Paste your {} API key. {} also works when it is set in the environment.",
                    provider.name, provider.env_key
                )
            };
            match ask_text(chat, "api_key", "API key", &message, true).await? {
                Some(key) => Credential::Key(key),
                None => return Ok(None),
            }
        }
        "browser" => {
            if let Some(identity) = crate::providers::client_identity(provider.id) {
                send_text(
                    connection,
                    session_id,
                    &format!(
                        "On this route Nur presents itself to {} as {identity}. Your subscription \
                         is used under that client identity, and the provider's terms may not \
                         allow it.\n\n",
                        provider.name
                    ),
                )?;
                let consent = choice_picker::choose(
                    connection,
                    session_id,
                    cancel,
                    "consent",
                    "whether to continue",
                    vec![
                        schema::EnumOption::new("continue", format!("Continue as {identity}")),
                        schema::EnumOption::new("cancel", "Cancel"),
                    ],
                )
                .await?;
                if consent.as_deref() != Some("continue") {
                    return Ok(None);
                }
            }
            match browser_tokens(chat, provider.id, provider.name).await? {
                Some(tokens) => Credential::Tokens(tokens),
                None => return Ok(None),
            }
        }
        "import" => {
            let id = provider.id.to_string();
            let imported = tokio::task::spawn_blocking(move || {
                crate::oauth::run_blocking(|| crate::oauth::import_existing_session(&id))
            })
            .await
            .map_err(|_| agent_client_protocol::Error::internal_error())?;
            match imported {
                Ok(Some(tokens)) => Credential::Tokens(tokens),
                Ok(None) => {
                    return Ok(Some(format!(
                        "No signed-in {} CLI session was found to reuse. Sign in with the browser \
                         or paste an API key instead.",
                        provider.name
                    )))
                }
                Err(error) => return Err(failed(provider.name, &error.to_string())),
            }
        }
        _ => return Err(invalid("invalid sign-in method")),
    };
    let id = provider.id;
    let name = provider.name;
    let via = method;
    tokio::task::spawn_blocking(move || {
        save_and_connect(&entry, guard, id, name, &via, sidecar, credential)
    })
    .await
    .map_err(|_| agent_client_protocol::Error::internal_error())?
    .map(Some)
}

fn save_and_connect(
    entry: &Entry,
    mut guard: Turn,
    id: &'static str,
    name: &str,
    via: &str,
    sidecar: bool,
    credential: Credential,
) -> agent_client_protocol::Result<String> {
    let saved = match (&credential, sidecar) {
        (Credential::Key(key), true) => crate::auth::save_provider_key(id, key),
        (Credential::Key(key), false) => crate::auth::save_api_key_for(key, Some(id))
            .and_then(|()| crate::auth::choose_provider_key(id, key)),
        (Credential::Tokens(tokens), _) if crate::oauth::imported_as_oauth_session(tokens) => {
            crate::auth::save_oauth_session(
                id,
                &tokens.access_token,
                tokens.refresh_token.clone(),
                tokens.expires_at,
                tokens.meta.clone(),
            )
        }
        (Credential::Tokens(tokens), _) => {
            crate::auth::save_api_key_for(&tokens.access_token, Some(id))
                .and_then(|()| crate::auth::choose_provider_key(id, &tokens.access_token))
        }
    };
    saved.map_err(|error| failed(name, &error.to_string()))?;
    crate::oauth::omp_bridge::invalidate_omp_token_cache();
    if sidecar {
        return Ok(format!(
            "Saved the {} key. Your chat provider is unchanged.",
            crate::providers::sidecar_role(id).label
        ));
    }
    switch_provider(entry, &mut guard, id, true)?;
    if let Ok(mut signed_out) = entry.signed_out.lock() {
        *signed_out = None;
    }
    let model = entry
        .runner
        .lock()
        .map_err(|_| agent_client_protocol::Error::internal_error())?
        .config
        .model
        .clone();
    let how = match via {
        "key" => "with an API key",
        "import" => "with the vendor CLI's session",
        _ => "in the browser",
    };
    Ok(format!(
        "Signed in to {name} {how}. This chat now uses {model}."
    ))
}

fn failed(name: &str, detail: &str) -> agent_client_protocol::Error {
    agent_client_protocol::Error::auth_required().data(format!(
        "{name} sign-in failed: {}",
        crate::secrets::redact(detail)
    ))
}

/// Runs the provider's own browser flow and narrates it into the chat until it hands back tokens.
async fn browser_tokens(
    chat: Chat<'_>,
    provider_id: &str,
    name: &str,
) -> agent_client_protocol::Result<Option<OAuthTokens>> {
    let (connection, session_id, cancel) = chat;
    let (tx, rx) = std::sync::mpsc::channel();
    let flag = crate::oauth::CancelFlag::new();
    let worker_flag = flag.clone();
    let id = provider_id.to_string();
    std::thread::spawn(move || crate::oauth::login_browser(&id, tx, worker_flag));
    let (events, mut received) = tokio::sync::mpsc::unbounded_channel();
    std::thread::spawn(move || {
        while let Ok(event) = rx.recv() {
            if events.send(event).is_err() {
                break;
            }
        }
    });
    struct StopFlow(crate::oauth::CancelFlag);
    impl Drop for StopFlow {
        fn drop(&mut self) {
            self.0.cancel();
        }
    }
    let _stop = StopFlow(flag.clone());
    loop {
        let event = tokio::select! {
            _ = cancel.cancelled() => return Ok(None),
            event = received.recv() => event,
        };
        match event {
            None => return Err(failed(name, "the sign-in flow ended without an answer")),
            Some(BrowserLoginProgress::Status(status)) => {
                send_text(connection, session_id, &format!("{status}\n"))?
            }
            Some(BrowserLoginProgress::OpenUrl(url)) => send_text(
                connection,
                session_id,
                &format!("Finish signing in in your browser. If it did not open, use {url}\n"),
            )?,
            Some(BrowserLoginProgress::DeviceCode {
                verification_url,
                user_code,
            }) => {
                send_text(
                    connection,
                    session_id,
                    &format!("Open {verification_url} and enter the code {user_code}\n"),
                )?;
                // Claude's manual fallback waits for the `code#state` its page shows.
                if provider_id == "anthropic" {
                    loop {
                        let Some(code) = ask_text(
                            chat,
                            "code",
                            "Code",
                            "Paste the code Claude's page shows after you approve.",
                            true,
                        )
                        .await?
                        else {
                            return Ok(None);
                        };
                        match flag.submit_manual_code(&code) {
                            Ok(()) => break,
                            Err(error) => send_text(
                                connection,
                                session_id,
                                &format!("{error}. Paste the code again.\n"),
                            )?,
                        }
                    }
                }
            }
            Some(BrowserLoginProgress::Done(tokens)) => return Ok(Some(tokens)),
            Some(BrowserLoginProgress::Failed(error)) => return Err(failed(name, &error)),
        }
    }
}

/// One free-text field; a secret one is masked by the client and left out of its transcript.
async fn ask_text(
    chat: Chat<'_>,
    field: &str,
    title: &str,
    message: &str,
    secret: bool,
) -> agent_client_protocol::Result<Option<String>> {
    let (connection, session_id, cancel) = chat;
    let mut property = schema::StringPropertySchema::new().title(title.to_string());
    if secret {
        let mut meta = serde_json::Map::new();
        meta.insert("secret".into(), true.into());
        property = property.meta(meta);
    }
    let form = schema::ElicitationSchema::new().property(field, property, true);
    let request = schema::CreateElicitationRequest::new(
        schema::ElicitationFormMode::new(
            schema::ElicitationSessionScope::new(session_id.clone()),
            form,
        ),
        message.to_string(),
    );
    let answer = tokio::select! {
        _ = cancel.cancelled() => return Ok(None),
        response = connection.send_request(request).block_task() => response?,
    };
    Ok(match answer.action {
        schema::ElicitationAction::Accept(answer) => {
            match answer.content.unwrap_or_default().get(field) {
                Some(schema::ElicitationContentValue::String(value))
                    if !value.trim().is_empty() =>
                {
                    Some(value.trim().to_string())
                }
                _ => None,
            }
        }
        _ => None,
    })
}
