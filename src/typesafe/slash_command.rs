use crate::config::TypesafeConfig;

pub const USAGE: &str = "typesafe · /typesafe ask <a proposition, e.g. \"the failing test is a timeout\">  ·  pick <state>  ·  risk <state>  ·  status";

pub fn save_enabled(enabled: bool) -> Result<(), String> {
    crate::config_document::update(|document| {
        let section = document
            .as_table_mut()
            .entry("typesafe")
            .or_insert(toml_edit::table())
            .as_table_like_mut()
            .ok_or_else(|| "typesafe configuration is not a table".to_string())?;
        crate::config_document::set_value(section, "enabled", enabled.into())
    })
}

pub enum JevSlashCommand {
    Status,
    SetEnabled(bool),
    Models(String),
    Info(String),
    Tool(serde_json::Value),
    Usage,
}

pub fn parse(argument: &str) -> JevSlashCommand {
    let argument = argument.trim();
    let mut parts = argument.splitn(2, char::is_whitespace);
    let action = parts.next().unwrap_or("").to_ascii_lowercase();
    let rest = parts.next().unwrap_or("").trim();
    match action.as_str() {
        "" | "status" | "doctor" | "help" if rest.is_empty() => JevSlashCommand::Status,
        "on" if rest.is_empty() => JevSlashCommand::SetEnabled(true),
        "off" if rest.is_empty() => JevSlashCommand::SetEnabled(false),
        "models" => JevSlashCommand::Models(rest.to_string()),
        "info" if !rest.is_empty() => JevSlashCommand::Info(rest.to_string()),
        "ask" | "noul" if rest.is_empty() => JevSlashCommand::Usage,
        "ask" | "noul" => {
            JevSlashCommand::Tool(serde_json::json!({"action": "noul", "instructions": rest}))
        }
        "pick" | "risk" if !rest.is_empty() => {
            JevSlashCommand::Tool(serde_json::json!({"action": action, "state": rest}))
        }
        _ => JevSlashCommand::Tool(serde_json::json!({"action": "noul", "instructions": argument})),
    }
}

pub fn status(cfg: &TypesafeConfig) -> String {
    let state = match (cfg.enabled, crate::typesafe::harness::available(cfg)) {
        (false, _) => "OFF (typesafe.enabled = false; /typesafe on to re-enable)",
        (true, true) => "ON · Jev judgments active for this provider and every other",
        (true, false) => "judgment layer unavailable · /jev models lists engines; use a local bridge, an engine credential, or /auth and pick `TypeSafe · Jev`",
    };
    format!(
        "typesafe · {state}\n{}",
        crate::typesafe::doctor_report(cfg)
    )
}
