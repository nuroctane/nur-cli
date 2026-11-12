use std::sync::Arc;

use super::Entry;
use crate::agent::Session;
use crate::config::Config;
use crate::usage::UsageTracker;

fn save(config: &Config) -> Result<(), String> {
    crate::config_document::update(|document| {
        let table = document.as_table_mut();
        for (name, value) in [
            (
                "max_session_cost_usd",
                config.max_session_cost_usd.map(toml_edit::Value::from),
            ),
            (
                "max_session_tokens",
                config
                    .max_session_tokens
                    .map(i64::try_from)
                    .transpose()
                    .map_err(|_| "token limit is too large to save")?
                    .map(toml_edit::Value::from),
            ),
        ] {
            if let Some(value) = value {
                crate::config_document::set_value(table, name, value)?;
            } else if let Some(existing) = table.get(name) {
                if existing.as_float().is_none() && existing.as_integer().is_none() {
                    return Err(format!("{name} is not a number"));
                }
                table.remove(name);
            }
        }
        crate::config_document::set_value(table, "max_turns", i64::from(config.max_turns).into())
    })
}

pub fn run(
    entry: &Entry,
    turn: &Option<(Session, UsageTracker)>,
    command: &str,
    argument: &str,
) -> String {
    let Ok(mut runner) = entry.runner.lock() else {
        return "Session unavailable.".into();
    };
    let input = if command == "/turns" {
        format!("turns {argument}")
    } else {
        argument.to_string()
    };
    let mut words = input.split_whitespace();
    let action = words.next().unwrap_or("");
    let value = words.next();
    if matches!(action, "" | "show" | "status") || action == "turns" && value.is_none() {
        let config = &runner.config;
        let used = turn.as_ref().map(|(_, usage)| usage.session_usage());
        let cost = config
            .max_session_cost_usd
            .map(|value| format!("${value:.4}"))
            .unwrap_or_else(|| "unlimited".into());
        let tokens = config
            .max_session_tokens
            .map(|value| value.to_string())
            .unwrap_or_else(|| "unlimited".into());
        let turns = if config.max_turns == 0 {
            "unlimited".into()
        } else {
            config.max_turns.to_string()
        };
        return format!("budget · cost {cost} · tokens {tokens} · turns {turns} per prompt\nused: {} tokens · estimated ${:.4}\n/budget cost|tokens|turns <value> · clear · save", used.map_or(0, |value| value.total_tokens), used.map_or(0.0, |value| value.estimated_cost_usd()));
    }
    if action == "save" {
        return match save(&runner.config) {
            Ok(()) => "Budget saved to Nur's configuration.".into(),
            Err(error) => format!("Could not save budget: {error}"),
        };
    }
    let config = &mut Arc::make_mut(&mut *runner).config;
    match action {
        "clear" => {
            config.max_session_cost_usd = None;
            config.max_session_tokens = None;
            config.max_turns = 0;
            "Budget cleared for this session. Use /budget save to persist.".into()
        }
        "cost" => match value.map(crate::session_budget::cost) {
            Some(Ok(value)) => {
                config.max_session_cost_usd = value;
                format!(
                    "Budget cost: {} (this session; /budget save to persist).",
                    value
                        .map(|v| format!("${v:.4}"))
                        .unwrap_or_else(|| "unlimited".into())
                )
            }
            Some(Err(error)) => error.into(),
            None => "Usage: /budget cost <usd|unlimited|0|off>".into(),
        },
        "tokens" => match value.map(crate::session_budget::tokens) {
            Some(Ok(value)) => {
                config.max_session_tokens = value;
                format!(
                    "Budget tokens: {} (this session; /budget save to persist).",
                    value
                        .map(|v| v.to_string())
                        .unwrap_or_else(|| "unlimited".into())
                )
            }
            Some(Err(error)) => error.into(),
            None => "Usage: /budget tokens <n|unlimited|0|off>".into(),
        },
        "turns" => match value.map(crate::session_budget::turns) {
            Some(Ok(value)) => {
                config.max_turns = value;
                format!(
                    "Turns per prompt: {} (this session; /budget save to persist).",
                    if value == 0 {
                        "unlimited".into()
                    } else {
                        value.to_string()
                    }
                )
            }
            Some(Err(error)) => error.into(),
            None => unreachable!(),
        },
        _ => "Usage: /budget [cost|tokens|turns] <n|unlimited|0|off> · clear · save".into(),
    }
}
