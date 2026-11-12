use std::sync::Arc;

use super::Entry;
use crate::agent::Session;
use crate::usage::UsageTracker;

pub fn renew(entry: &Entry, turn: &mut Option<(Session, UsageTracker)>) -> Result<String, String> {
    let mut runner = entry.runner.lock().map_err(|_| "session unavailable")?;
    let (session, _) = turn.as_mut().ok_or("session unavailable")?;
    let id = uuid::Uuid::new_v4().to_string();
    let (client, dropped) = runner
        .client
        .fresh(&id)
        .map_err(|error| error.to_string())?;
    let mut updated = session.clone();
    updated.provider_session = Some(id.clone());
    let save_error = updated.save().err();
    *session = updated;
    Arc::make_mut(&mut *runner).client = client;
    let mut message = format!("Fresh provider session {} · new cache key and connections · {dropped} resume chains cleared. The conversation is unchanged.", &id[..8]);
    if let Some(error) = save_error {
        message.push_str(&format!(
            " The session is fresh now, but saving it failed: {}",
            crate::secrets::redact(&error.to_string())
        ));
    }
    Ok(message)
}
