//! ACP v1 server backed by Nur sessions.
mod budget_command;
mod choice_picker;
mod jev_route;
mod login_command;
mod model_command;
mod provider_picker;
mod session_fresh;
mod tui_command;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use agent_client_protocol::v1::{schema, ConnectionTo, Responder};
use agent_client_protocol::{Agent, Client, Stdio};
use tokio_util::sync::CancellationToken;

use crate::agent::{
    self, AgentEvent, AgentRunner, ApprovalDecision, PermissionMode, Session, SharedMode,
};
use crate::api::ApiClient;
use crate::config::Config;
use crate::usage::UsageTracker;

struct Entry {
    runner: Mutex<Arc<AgentRunner>>,
    cwd: std::path::PathBuf,
    permission_mode: SharedMode,
    models: Mutex<Vec<String>>,
    turn: Arc<tokio::sync::Mutex<Option<(Session, UsageTracker)>>>,
    cancel: Mutex<Option<CancellationToken>>,
    sticky_skills: Mutex<Vec<String>>,
    /// Why turns are refused until `/login` succeeds; None once the chat has a credential.
    signed_out: Mutex<Option<String>>,
    /// Plain-words mode, session goal and one-off notes that TUI commands set for later turns.
    command_context: Mutex<crate::tui::headless::CommandContext>,
}
struct Server {
    client: ApiClient,
    config: Config,
    start_mode: PermissionMode,
    auth_failure: Option<String>,
    sessions: Mutex<HashMap<String, Arc<Entry>>>,
    elicitation: AtomicBool,
    secret_fields: AtomicBool,
}

#[derive(
    Debug, Clone, serde::Serialize, serde::Deserialize, agent_client_protocol::JsonRpcRequest,
)]
#[request(method = "_nur/models", response = serde_json::Value)]
#[serde(rename_all = "camelCase")]
struct ModelCatalogRequest {
    session_id: Option<String>,
    cwd: Option<std::path::PathBuf>,
}

fn invalid(message: &str) -> agent_client_protocol::Error {
    agent_client_protocol::Error::invalid_params().data(message.to_string())
}

fn auth_error(error: crate::error::NurError) -> agent_client_protocol::Error {
    let message = crate::secrets::redact(&error.to_string()).into_owned();
    if matches!(
        error,
        crate::error::NurError::NotAuthenticated
            | crate::error::NurError::NoSignInFor { .. }
            | crate::error::NurError::SignInExpired { .. }
    ) {
        agent_client_protocol::Error::auth_required().data(message)
    } else {
        agent_client_protocol::Error::internal_error().data(message)
    }
}

fn session_options(
    entry: &Entry,
) -> agent_client_protocol::Result<Vec<schema::SessionConfigOption>> {
    let runner = entry
        .runner
        .lock()
        .map_err(|_| agent_client_protocol::Error::internal_error())?;
    let mut models = entry
        .models
        .lock()
        .map_err(|_| agent_client_protocol::Error::internal_error())?
        .clone();
    if !models.contains(&runner.config.model) {
        models.push(runner.config.model.clone());
    }
    let model = schema::SessionConfigOption::select(
        "model",
        "Model",
        runner.config.model.clone(),
        models
            .into_iter()
            .map(|id| schema::SessionConfigSelectOption::new(id.clone(), id))
            .collect::<Vec<_>>(),
    )
    .category(schema::SessionConfigOptionCategory::Model);
    let modes = [
        PermissionMode::Manual,
        PermissionMode::Plan,
        PermissionMode::Auto,
    ]
    .into_iter()
    .map(|mode| {
        schema::SessionConfigSelectOption::new(mode.label(), mode.label())
            .description(mode.description().to_string())
    })
    .collect::<Vec<_>>();
    let mode = schema::SessionConfigOption::select(
        "mode",
        "Permission mode",
        entry.permission_mode.get().label(),
        modes,
    )
    .category(schema::SessionConfigOptionCategory::Mode);
    let providers = crate::providers::PROVIDERS
        .iter()
        .map(|provider| {
            schema::SessionConfigSelectOption::new(provider.id, provider.name)
                .description(provider.note.to_string())
        })
        .collect::<Vec<_>>();
    let provider = schema::SessionConfigOption::select(
        "provider",
        "Provider",
        runner.config.provider.clone(),
        providers,
    );
    // Offer only what this route accepts, and mark the rung it receives, so
    // the client's dropdown never shows a level that would not be sent.
    let cfg = &runner.config;
    let levels = runner.client.effort_levels(&cfg.model);
    let current_effort = crate::providers::effort_display(levels, &cfg.reasoning_effort);
    let mut efforts = crate::providers::effort_menu(levels)
        .iter()
        .map(|level| (*level).to_string())
        .collect::<Vec<_>>();
    if !efforts.contains(&current_effort) {
        efforts.insert(0, current_effort.clone());
    }
    let effort = schema::SessionConfigOption::select(
        "effort",
        "Reasoning effort",
        current_effort,
        efforts
            .into_iter()
            .map(|level| schema::SessionConfigSelectOption::new(level.clone(), level))
            .collect::<Vec<_>>(),
    )
    .category(schema::SessionConfigOptionCategory::ThoughtLevel);
    Ok(vec![provider, model, effort, mode])
}

fn set_effort(entry: &Entry, requested: &str) -> agent_client_protocol::Result<()> {
    let effort = crate::providers::canonical_effort(requested);
    if effort.is_empty() {
        return Err(invalid("effort cannot be empty"));
    }
    // `default` is the dropdown's label for a route that takes no effort
    // field; picking it keeps the saved level for routes that do.
    if effort == "default" {
        return Ok(());
    }
    let mut runner = entry
        .runner
        .lock()
        .map_err(|_| agent_client_protocol::Error::internal_error())?;
    crate::config_document::update(|document| {
        crate::config_document::set_value(
            document.as_table_mut(),
            "reasoning_effort",
            effort.clone().into(),
        )
    })
    .map_err(|error| agent_client_protocol::Error::internal_error().data(error))?;
    Arc::make_mut(&mut *runner).config.reasoning_effort = effort;
    Ok(())
}

fn set_provider(
    entry: &Entry,
    turn: &mut Option<(Session, UsageTracker)>,
    requested: &str,
) -> agent_client_protocol::Result<()> {
    switch_provider(entry, turn, requested, false)
}

/// `reconnect` rebuilds the client even for the current provider, after its credential changed.
fn switch_provider(
    entry: &Entry,
    turn: &mut Option<(Session, UsageTracker)>,
    requested: &str,
    reconnect: bool,
) -> agent_client_protocol::Result<()> {
    let provider = crate::providers::by_id(requested).ok_or_else(|| invalid("unknown provider"))?;
    let mut runner = entry
        .runner
        .lock()
        .map_err(|_| agent_client_protocol::Error::internal_error())?;
    if runner.config.provider == provider.id && !reconnect {
        return Ok(());
    }
    let key = crate::auth::resolve_api_key_for(Some(provider.id)).map_err(auth_error)?;
    let oauth = crate::auth::oauth_request_context(provider.id, &key).is_some();
    let mut config = runner.config.clone();
    crate::config::apply_provider_defaults(&mut config, provider.id, oauth);
    config.route_pinned = true;
    crate::pricing::maybe_apply_context_window(&mut config);
    let (_, style, _) = crate::providers::endpoint_for_credential(provider, oauth);
    let client = ApiClient::for_provider(&config.base_url, &key, provider.id)
        .map_err(|error| {
            agent_client_protocol::Error::internal_error()
                .data(crate::secrets::redact(&error.to_string()).into_owned())
        })?
        .with_style(style);
    let (session, usage) = turn
        .as_mut()
        .ok_or_else(|| invalid("session unavailable"))?;
    crate::config_document::update(|document| {
        let table = document.as_table_mut();
        crate::config_document::set_value(table, "provider", config.provider.as_str().into())?;
        crate::config_document::set_value(table, "base_url", config.base_url.as_str().into())?;
        crate::config_document::set_value(table, "model", config.model.as_str().into())?;
        if runner.config.context_window != config.context_window {
            let size = i64::try_from(config.context_window).map_err(|error| error.to_string())?;
            crate::config_document::set_value(table, "context_window", size.into())?;
        }
        Ok(())
    })
    .map_err(|error| {
        agent_client_protocol::Error::internal_error()
            .data(crate::secrets::redact(&error).into_owned())
    })?;
    *entry
        .models
        .lock()
        .map_err(|_| agent_client_protocol::Error::internal_error())? = vec![config.model.clone()];
    session.provider = config.provider.clone();
    session.model = config.model.clone();
    usage.set_model(config.model.clone());
    usage.set_provider(config.provider.clone());
    let runner = Arc::make_mut(&mut *runner);
    runner.client = client;
    runner.config = config;
    Ok(())
}

fn set_model(
    entry: &Entry,
    turn: &mut Option<(Session, UsageTracker)>,
    requested: &str,
) -> agent_client_protocol::Result<()> {
    let mut runner = entry
        .runner
        .lock()
        .map_err(|_| agent_client_protocol::Error::internal_error())?;
    let before = runner.config.clone();
    let mut after = before.clone();
    let model =
        crate::model_selection::apply(&mut after, requested).map_err(|error| invalid(&error))?;
    let client = if before.base_url == after.base_url {
        runner.client.clone()
    } else {
        let key = crate::auth::resolve_api_key_for(Some(&after.provider)).map_err(auth_error)?;
        let provider =
            crate::providers::by_id(&after.provider).ok_or_else(|| invalid("unknown provider"))?;
        let oauth = crate::auth::oauth_request_context(&after.provider, &key).is_some();
        let (_, style, _) = crate::providers::endpoint_for_credential(provider, oauth);
        ApiClient::for_provider(&after.base_url, &key, &after.provider)
            .map_err(|error| {
                agent_client_protocol::Error::internal_error()
                    .data(crate::secrets::redact(&error.to_string()).into_owned())
            })?
            .with_style(style)
    };
    let (session, usage) = turn
        .as_mut()
        .ok_or_else(|| invalid("session unavailable"))?;
    crate::model_selection::save(&before, &after).map_err(|error| {
        agent_client_protocol::Error::internal_error()
            .data(crate::secrets::redact(&error).into_owned())
    })?;
    let runner = Arc::make_mut(&mut *runner);
    runner.client = client;
    runner.config = after;
    session.model = model.clone();
    usage.set_model(model);
    usage.set_provider(runner.config.provider.clone());
    Ok(())
}

fn fetch_models(config: &Config) -> agent_client_protocol::Result<Vec<String>> {
    let key = crate::auth::resolve_api_key_for(Some(&config.provider)).map_err(auth_error)?;
    crate::api::fetch_model_ids(&config.base_url, &key, Some(&config.provider)).map_err(|error| {
        agent_client_protocol::Error::internal_error()
            .data(crate::secrets::redact(&error).into_owned())
    })
}

impl Server {
    fn new_session(
        &self,
        request: schema::NewSessionRequest,
    ) -> agent_client_protocol::Result<String> {
        if !request.cwd.is_absolute() || !request.cwd.is_dir() {
            return Err(invalid(
                "session cwd must be an existing absolute directory",
            ));
        }
        if !request.additional_directories.is_empty() {
            return Err(invalid("additional directories are not supported"));
        }
        let cwd = request.cwd;
        let mut scoped_servers = std::collections::BTreeMap::new();
        for server in request.mcp_servers {
            let schema::McpServer::Stdio(server) = server else {
                return Err(invalid("only stdio client MCP servers are supported"));
            };
            if server.name.trim().is_empty()
                || server.name.starts_with("__nur_acp_")
                || !server.command.is_absolute()
                || server.command.to_str().is_none()
            {
                return Err(invalid(
                    "client MCP servers need a name and an absolute executable path",
                ));
            }
            let mut env = std::collections::BTreeMap::new();
            for variable in server.env {
                if variable.name.is_empty()
                    || variable.name.contains(['=', '\0'])
                    || variable.value.contains('\0')
                    || env.insert(variable.name, variable.value).is_some()
                {
                    return Err(invalid(
                        "invalid or duplicate client MCP environment variable",
                    ));
                }
            }
            let spec = crate::mcp_stdio::McpServerConfig {
                command: server.command.to_string_lossy().into_owned(),
                args: server.args,
                env,
                session_cwd: Some(cwd.clone()),
                ..Default::default()
            };
            if scoped_servers.insert(server.name, spec).is_some() {
                return Err(invalid("duplicate client MCP server name"));
            }
        }
        let mut config = self.config.clone();
        config.scope_to(&cwd);
        // A signed-out chat still opens so `/login` can run inside it; its turns are refused until then.
        let mut signed_out = None;
        let client =
            if config.provider == self.config.provider && config.base_url == self.config.base_url {
                if let Some(message) = &self.auth_failure {
                    signed_out = Some(crate::secrets::redact(message).into_owned());
                }
                self.client.clone()
            } else {
                match crate::auth::resolve_api_key_for(Some(&config.provider)) {
                    Err(
                        error @ (crate::error::NurError::NotAuthenticated
                        | crate::error::NurError::NoSignInFor { .. }
                        | crate::error::NurError::SignInExpired { .. }),
                    ) => {
                        signed_out =
                            Some(crate::secrets::redact(&error.to_string()).into_owned());
                        self.client.clone()
                    }
                    Err(error) => {
                        return Err(agent_client_protocol::Error::internal_error()
                            .data(crate::secrets::redact(&error.to_string()).into_owned()))
                    }
                    Ok(key) => {
                        let style = crate::providers::by_id(&config.provider)
                            .map(|provider| provider.style)
                            .unwrap_or(crate::providers::ApiStyle::Responses);
                        ApiClient::for_provider(&config.base_url, &key, &config.provider)
                            .map_err(|error| {
                                agent_client_protocol::Error::internal_error()
                                    .data(crate::secrets::redact(&error.to_string()).into_owned())
                            })?
                            .with_style(style)
                    }
                }
            };
        let session =
            Session::new_for_provider(&config.model, &config.provider, &cwd.to_string_lossy());
        let id = session.id.clone();
        crate::mcp_stdio::register_scoped(&id, scoped_servers)
            .map_err(|_| agent_client_protocol::Error::internal_error())?;
        let mut usage = UsageTracker::new(id.clone(), config.model.clone(), cwd.clone());
        usage.set_provider(config.provider.clone());
        let runner = Arc::new(AgentRunner {
            client,
            config: config.clone(),
            cwd: cwd.clone(),
            permission_mode: SharedMode::new(self.start_mode),
            approved_tools: Arc::new(Mutex::new(HashSet::new())),
            tools: crate::tools::ToolHost::default(),
            permissions: agent::SharedPermissions::load(&cwd),
            hooks: agent::hooks::HooksConfig::load(),
            is_subagent: false,
            interactive_children: true,
            prewalk_override: Arc::new(Mutex::new(None)),
            approved_domains: Arc::new(Mutex::new(HashSet::new())),
            subagent_depth: 0,
        });
        agent::prompt::prefetch_slow_sources(&cwd, &config);
        let entry = Arc::new(Entry {
            permission_mode: runner.permission_mode.clone(),
            models: Mutex::new(vec![runner.config.model.clone()]),
            runner: Mutex::new(runner),
            cwd,
            turn: Arc::new(tokio::sync::Mutex::new(Some((session, usage)))),
            cancel: Mutex::new(None),
            sticky_skills: Mutex::new(Vec::new()),
            signed_out: Mutex::new(signed_out),
            command_context: Mutex::new(Default::default()),
        });
        self.sessions
            .lock()
            .map_err(|_| agent_client_protocol::Error::internal_error())?
            .insert(id.clone(), entry);
        Ok(id)
    }
    fn get(&self, id: &str) -> Option<Arc<Entry>> {
        self.sessions.lock().ok()?.get(id).cloned()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        if let Ok(sessions) = self.sessions.lock() {
            for (id, entry) in sessions.iter() {
                if let Ok(active) = entry.cancel.lock() {
                    if let Some(cancel) = active.as_ref() {
                        cancel.cancel();
                    }
                }
                crate::mcp_stdio::remove_scoped(id);
                crate::tools::debug_tool::clear_session(id);
            }
        }
    }
}

struct SelectedSkill {
    name: String,
    path: String,
}

fn prompt_text(
    blocks: &[schema::ContentBlock],
) -> agent_client_protocol::Result<(String, Vec<SelectedSkill>)> {
    let mut parts = Vec::new();
    let mut skills = Vec::new();
    for block in blocks {
        match block {
            schema::ContentBlock::Text(text) => parts.push(text.text.clone()),
            schema::ContentBlock::ResourceLink(link) => {
                let marker = link.meta.as_ref().and_then(|meta| meta.get("nur"));
                if marker
                    .and_then(|value| value.get("kind"))
                    .and_then(|value| value.as_str())
                    == Some("skill")
                {
                    if skills.len() >= 16 {
                        return Err(invalid("too many selected skills"));
                    }
                    let path = marker
                        .and_then(|value| value.get("path"))
                        .and_then(|value| value.as_str())
                        .ok_or_else(|| invalid("selected skill path is missing"))?;
                    skills.push(SelectedSkill {
                        name: link.name.clone(),
                        path: path.to_string(),
                    });
                    continue;
                }
                parts.push(format!("{}: {}", link.name, link.uri))
            }
            _ => return Err(invalid("unsupported prompt content")),
        }
    }
    Ok((parts.join("\n"), skills))
}

fn selected_skill_sections(
    entry: &Entry,
    selected: &[SelectedSkill],
    prompt: &str,
) -> agent_client_protocol::Result<Vec<String>> {
    if selected.is_empty() {
        return Ok(Vec::new());
    }
    let leading = prompt.trim_start().split_whitespace().next().unwrap_or("");
    let mut sections = Vec::new();
    let mut seen = HashSet::new();
    let available = agent::skills::load_skills(&entry.cwd);
    for selected in selected {
        let skill = available
            .iter()
            .find(|skill| {
                skill.user_invocable
                    && skill.name.eq_ignore_ascii_case(&selected.name)
                    && skill.path.to_string_lossy().as_ref() == selected.path.as_str()
            })
            .ok_or_else(|| invalid("selected skill is unavailable or changed"))?;
        if !seen.insert(&skill.path) {
            continue;
        }
        if !leading
            .strip_prefix('/')
            .is_some_and(|name| name.eq_ignore_ascii_case(&skill.name))
        {
            sections.push(agent::skills::slash_activation_section(skill));
        }
    }
    Ok(sections)
}

enum SkillPrompt {
    Turn(String),
    Notice(String),
}

const ACP_BUILTIN_COMMANDS: &[&str] = &[
    "/help",
    "/commands",
    "/status",
    "/usage",
    "/cost",
    "/mode",
    "/plan",
    "/manual",
    "/auto",
    "/pwd",
    "/jev",
    "/typesafe",
    "/provider",
    "/login",
    "/auth",
    "/skills",
    "/model",
    "/models",
    "/effort",
    "/todos",
    "/memory",
    "/hooks",
    "/context",
    "/compact",
    "/fresh",
    "/budget",
    "/turns",
];

fn local_command(
    entry: &Entry,
    prompt: &str,
    turn: &Option<(Session, UsageTracker)>,
) -> Option<String> {
    let mut words = prompt.trim().splitn(2, char::is_whitespace);
    let command = words.next().unwrap_or("");
    let argument = words.next().unwrap_or("").trim();
    if command == "/pwd" {
        return Some(format!("cwd  {}", entry.cwd.display()));
    }
    if matches!(command, "/budget" | "/turns") {
        return Some(budget_command::run(entry, turn, command, argument));
    }
    if command == "/memory" {
        let text = agent::memory::read_memory();
        let excerpt = text
            .chars()
            .rev()
            .take(2000)
            .collect::<String>()
            .chars()
            .rev()
            .collect::<String>();
        return Some(format!("memory\n{excerpt}"));
    }
    if matches!(command, "/todos" | "/hooks" | "/context") {
        let Ok(runner) = entry.runner.lock() else {
            return Some("Session unavailable.".into());
        };
        if command == "/todos" {
            return Some(format!("todos\n{}", runner.tools.todos_snapshot().render()));
        }
        if command == "/hooks" {
            return Some(agent::hooks::HooksConfig::load().summary());
        }
        let Some((_, usage)) = turn.as_ref() else {
            return Some("Session unavailable.".into());
        };
        let last = usage.last_usage();
        let used = last.input_tokens.saturating_add(last.output_tokens);
        let window = runner.config.context_window;
        let percent = if window == 0 {
            0.0
        } else {
            (used as f64 / window as f64 * 100.0).min(100.0)
        };
        let loaded = agent::instructions::load(&entry.cwd, runner.config.instructions.max_chars);
        let mut sections = loaded
            .sections()
            .map(|section| format!("{}: {} chars", section.label, section.text.chars().count()))
            .collect::<Vec<_>>();
        sections.extend(loaded.notices.iter().map(|notice| format!("! {notice}")));
        return Some(format!("context window: {used} / {window} tokens ({percent:.0}%) · {} cached\ninstructions\n{}", last.cached_tokens, if sections.is_empty() { "none".into() } else { sections.join("\n") }));
    }
    if command == "/effort" {
        if !argument.is_empty() {
            if let Err(error) = set_effort(entry, argument) {
                return Some(format!("Could not save reasoning effort: {error}"));
            }
        }
        let Ok(runner) = entry.runner.lock() else {
            return Some("Session unavailable.".into());
        };
        let cfg = &runner.config;
        let effort = crate::providers::canonical_effort(&cfg.reasoning_effort);
        let levels = runner.client.effort_levels(&cfg.model);
        let sent = if !levels.is_empty() {
            crate::providers::nearest_in(levels, &effort)
                .map(|value| format!("this route receives {value}"))
                .unwrap_or_else(|| "this route has no effort control".to_string())
        } else {
            "this route has no effort control".to_string()
        };
        return Some(format!(
            "reasoning effort: {effort} · {sent}\n/effort {}",
            crate::providers::effort_menu(levels).join(" | ")
        ));
    }
    if matches!(command, "/help" | "/commands") {
        let commands = crate::tui::COMMANDS
            .iter()
            .filter(|(name, _)| chat_command(name, &entry.cwd))
            .map(|(name, description)| format!("{name} — {description}"))
            .collect::<Vec<_>>()
            .join("\n");
        return Some(format!(
            "Nur chat commands:\n{commands}\nUse /skills to list installed skills."
        ));
    }
    if matches!(command, "/status" | "/usage" | "/cost") {
        let Ok(runner) = entry.runner.lock() else {
            return Some("Session unavailable.".into());
        };
        let Some((_, usage)) = turn.as_ref() else {
            return Some("Session unavailable.".into());
        };
        let usage = usage.session_usage();
        let cost = if usage.cost_known {
            format!("${:.6}", usage.cost_usd)
        } else {
            "unknown".to_string()
        };
        let tokens = format!(
            "tokens: {} input · {} output · {} total · cost {cost}",
            usage.input_tokens, usage.output_tokens, usage.total_tokens
        );
        return Some(if command == "/status" {
            format!(
                "provider: {} · model: {} · mode: {}\ncwd: {}\n{tokens}",
                runner.config.provider,
                runner.config.model,
                entry.permission_mode.get().label(),
                entry.cwd.display()
            )
        } else {
            tokens
        });
    }
    let mode = match command {
        "/plan" => Some(PermissionMode::Plan),
        "/manual" => Some(PermissionMode::Manual),
        "/auto" => Some(PermissionMode::Auto),
        "/mode" if argument.is_empty() => None,
        "/mode" => match PermissionMode::parse(argument) {
            Some(mode) => Some(mode),
            None => {
                return Some(format!(
                    "unknown mode '{argument}' — use manual, plan, or auto"
                ))
            }
        },
        _ => return None,
    };
    if let Some(mode) = mode {
        entry.permission_mode.set(mode);
    }
    let mode = entry.permission_mode.get();
    Some(format!("mode · {} — {}", mode.label(), mode.description()))
}

fn jev_argument(prompt: &str) -> Option<&str> {
    let mut parts = prompt.trim().splitn(2, char::is_whitespace);
    match parts.next().unwrap_or("") {
        "/jev" | "/typesafe" => Some(parts.next().unwrap_or("").trim()),
        _ => None,
    }
}

fn run_jev(
    entry: &Entry,
    session_id: &str,
    argument: &str,
    cancel: CancellationToken,
) -> Result<String, String> {
    use crate::typesafe::slash_command::{self, JevSlashCommand};
    if cancel.is_cancelled() {
        return Err("cancelled".into());
    }
    let verb = argument.split_whitespace().next().unwrap_or("");
    if matches!(
        verb,
        "login" | "start" | "stop" | "probe" | "selftest" | "eval"
    ) {
        return Ok("This Jev management command needs Nur's terminal interface. Run `nur jev --help` there for the available commands; credentials are entered there, not in chat.".into());
    }
    if verb == "use" {
        let mut runner = entry.runner.lock().map_err(|_| "session unavailable")?;
        if cancel.is_cancelled() {
            return Err("cancelled".into());
        }
        return jev_route::select(argument, &mut Arc::make_mut(&mut *runner).config.typesafe);
    }
    match slash_command::parse(argument) {
        JevSlashCommand::Status => {
            let runner = entry.runner.lock().map_err(|_| "session unavailable")?;
            Ok(slash_command::status(&runner.config.typesafe))
        }
        JevSlashCommand::SetEnabled(enabled) => {
            let mut runner = entry.runner.lock().map_err(|_| "session unavailable")?;
            if cancel.is_cancelled() {
                return Err("cancelled".into());
            }
            slash_command::save_enabled(enabled)?;
            let runner = Arc::make_mut(&mut *runner);
            runner.config.typesafe.enabled = enabled;
            Ok(slash_command::status(&runner.config.typesafe))
        }
        JevSlashCommand::Models(query) => Ok(crate::jev_catalog::list(Some(&query), false)),
        JevSlashCommand::Info(id) => {
            crate::jev_catalog::info(&id).map_err(|error| error.to_string())
        }
        JevSlashCommand::Usage => Ok(slash_command::USAGE.to_string()),
        JevSlashCommand::Tool(arguments) => {
            let context = crate::tools::ToolContext {
                cwd: entry.cwd.clone(),
                cancel,
                session_id: session_id.to_string(),
            };
            crate::tools::ToolHost::default()
                .dispatch("typesafe", &arguments.to_string(), &context)
                .map_err(|error| error.to_string())
        }
    }
}

fn tui_command_takes_precedence(command: &str) -> bool {
    let skill_routes = [
        "/adhd",
        "/fable-method",
        "/fable-loop",
        "/fable-judge",
        "/site-cli",
        "/tech-spec",
        "/design-eng",
        "/test-driven-development",
        "/systematic-debugging",
        "/dialkit",
        "/factory-overnight",
        "/excalidraw",
        "/how-to-illustrate",
    ];
    !skill_routes.contains(&command)
        && crate::tui::COMMANDS
            .iter()
            .any(|(name, _)| *name == command)
}

fn skill_prompt(entry: &Entry, prompt: &str) -> agent_client_protocol::Result<SkillPrompt> {
    let trimmed = prompt.trim_start();
    let mut words = trimmed.splitn(2, char::is_whitespace);
    let command = words.next().unwrap_or("");
    let argument = words.next().unwrap_or("").trim();
    let mut turn_prompt = prompt.to_string();
    let mut sticky = entry
        .sticky_skills
        .lock()
        .map_err(|_| agent_client_protocol::Error::internal_error())?;
    if let Some(name) = command.strip_prefix('/') {
        let builtin = tui_command_takes_precedence(command);
        if !builtin {
            if let Some(skill) = agent::skills::skill_by_name(&entry.cwd, name) {
                let force = match argument.to_ascii_lowercase().as_str() {
                    "on" | "yes" | "1" | "enable" => Some(true),
                    "off" | "no" | "0" | "disable" | "clear" => Some(false),
                    "" => None,
                    _ => {
                        let section = agent::skills::slash_activation_section(&skill);
                        turn_prompt = format!(
                            "{section}\n# User request (via /{})\n{argument}\n",
                            skill.name
                        );
                        let sections = sticky
                            .iter()
                            .filter_map(|name| agent::skills::skill_by_name(&entry.cwd, name))
                            .map(|skill| agent::skills::slash_activation_section(&skill))
                            .collect::<Vec<_>>();
                        return Ok(SkillPrompt::Turn(format!(
                            "{}\n{turn_prompt}",
                            sections.join("\n")
                        )));
                    }
                };
                let active = sticky
                    .iter()
                    .any(|name| name.eq_ignore_ascii_case(&skill.name));
                let enable = force.unwrap_or(!active);
                if enable && !active {
                    sticky.push(skill.name.clone());
                } else if !enable {
                    sticky.retain(|name| !name.eq_ignore_ascii_case(&skill.name));
                }
                return Ok(SkillPrompt::Notice(format!(
                    "/{} {} for this session",
                    skill.name,
                    if enable { "on" } else { "off" }
                )));
            }
        }
    }
    let sections = sticky
        .iter()
        .filter_map(|name| agent::skills::skill_by_name(&entry.cwd, name))
        .map(|skill| agent::skills::slash_activation_section(&skill))
        .collect::<Vec<_>>();
    if sections.is_empty() {
        Ok(SkillPrompt::Turn(turn_prompt))
    } else {
        Ok(SkillPrompt::Turn(format!(
            "{}\n{turn_prompt}",
            sections.join("\n")
        )))
    }
}

/// A command chat answers itself or through the TUI bridge; app-owned ones point elsewhere.
fn chat_command(command: &str, cwd: &std::path::Path) -> bool {
    ACP_BUILTIN_COMMANDS.contains(&command)
        || (tui_command_takes_precedence(command) && tui_command::app_owned(command, cwd).is_none())
}

fn session_commands(cwd: &std::path::Path) -> Vec<schema::AvailableCommand> {
    let mut commands: Vec<_> = crate::tui::COMMANDS
        .iter()
        .filter(|(command, _)| chat_command(command, cwd))
        .map(|(command, description)| {
            schema::AvailableCommand::new(command.trim_start_matches('/'), *description)
        })
        .collect();
    commands.extend(
        agent::skills::load_skills(cwd)
            .into_iter()
            .filter(|skill| skill.user_invocable)
            .filter(|skill| !tui_command_takes_precedence(&format!("/{}", skill.name)))
            .map(|skill| {
                let mut meta = serde_json::Map::new();
                meta.insert(
                    "nur".into(),
                    serde_json::json!({ "kind": "skill", "path": skill.path.to_string_lossy() }),
                );
                schema::AvailableCommand::new(skill.name, skill.description).meta(meta)
            }),
    );
    commands
}

fn send_text(
    cx: &ConnectionTo<Client>,
    session_id: &schema::SessionId,
    text: &str,
) -> agent_client_protocol::Result<()> {
    if !text.is_empty() {
        let chunk = schema::ContentChunk::new(schema::ContentBlock::Text(
            schema::TextContent::new(crate::secrets::redact(text)),
        ));
        cx.send_notification(schema::SessionNotification::new(
            session_id.clone(),
            schema::SessionUpdate::AgentMessageChunk(chunk),
        ))?;
    }
    Ok(())
}

struct TurnClient {
    session_id: schema::SessionId,
    cx: ConnectionTo<Client>,
    elicitation: bool,
}

async fn serve_turn(
    entry: Arc<Entry>,
    mut guard: tokio::sync::OwnedMutexGuard<Option<(Session, UsageTracker)>>,
    prompt: String,
    cancel: CancellationToken,
    responder: Responder<schema::PromptResponse>,
    client: TurnClient,
) -> agent_client_protocol::Result<()> {
    let TurnClient {
        session_id,
        cx,
        elicitation,
    } = client;
    let runner = entry
        .runner
        .lock()
        .map_err(|_| agent_client_protocol::Error::internal_error())?
        .clone();
    let (session, usage) = guard.take().ok_or_else(|| invalid("session unavailable"))?;
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let handle = agent::spawn_turn(runner, session, usage, prompt, tx, cancel.clone());
    // A connection closing must not leave a detached Nur turn behind.
    struct CancelOnDrop(CancellationToken);
    impl Drop for CancelOnDrop {
        fn drop(&mut self) {
            self.0.cancel();
        }
    }
    let _cancel_on_drop = CancelOnDrop(cancel.clone());
    let turn_id = uuid::Uuid::new_v4();
    let mut calls: Vec<(u64, String, String)> = Vec::new();
    // ACP v1 cannot retract a chunk. Buffer until a model response is known to
    // be complete so a stream retry cannot leave partial text on the client.
    let mut pending_text = String::new();
    let mut done = None;
    while let Some(event) = rx.recv().await {
        match event {
            AgentEvent::TextDelta(text) => pending_text.push_str(&text),
            AgentEvent::StreamRestart { discard } => {
                agent::r#loop::discard_streamed_tail(&mut pending_text, discard)
            }
            AgentEvent::AssistantMessage(text) if pending_text.is_empty() => pending_text = text,
            AgentEvent::ToolStart { id, name, args } => {
                send_text(&cx, &session_id, &pending_text)?;
                pending_text.clear();
                let input = serde_json::from_str(&crate::secrets::redact(&args))
                    .unwrap_or(serde_json::Value::Null);
                let call =
                    schema::ToolCall::new(format!("{turn_id}:{id}"), name.clone()).raw_input(input);
                calls.push((id, name, args));
                cx.send_notification(schema::SessionNotification::new(
                    session_id.clone(),
                    schema::SessionUpdate::ToolCall(call),
                ))?;
            }
            AgentEvent::ToolEnd { id, result, ok, .. } => {
                let status = if ok {
                    schema::ToolCallStatus::Completed
                } else {
                    schema::ToolCallStatus::Failed
                };
                let fields = schema::ToolCallUpdateFields::new()
                    .status(status)
                    .raw_output(serde_json::Value::String(
                        crate::secrets::redact(&result).into_owned(),
                    ));
                cx.send_notification(schema::SessionNotification::new(
                    session_id.clone(),
                    schema::SessionUpdate::ToolCallUpdate(schema::ToolCallUpdate::new(
                        format!("{turn_id}:{id}"),
                        fields,
                    )),
                ))?;
            }
            AgentEvent::ApprovalRequest {
                name,
                args,
                respond,
                ..
            } => {
                let id = if let Some((id, _, _)) = calls
                    .iter()
                    .rev()
                    .find(|(_, n, a)| *n == name && *a == args)
                {
                    format!("{turn_id}:{id}")
                } else {
                    let id = uuid::Uuid::new_v4().to_string();
                    let call = schema::ToolCall::new(id.clone(), name.clone());
                    cx.send_notification(schema::SessionNotification::new(
                        session_id.clone(),
                        schema::SessionUpdate::ToolCall(call),
                    ))?;
                    id
                };
                let fields = schema::ToolCallUpdateFields::new().title(name).raw_input(
                    serde_json::from_str(&crate::secrets::redact(&args))
                        .unwrap_or(serde_json::Value::Null),
                );
                let options = vec![
                    schema::PermissionOption::new(
                        "allow",
                        "Allow once",
                        schema::PermissionOptionKind::AllowOnce,
                    ),
                    schema::PermissionOption::new(
                        "reject",
                        "Reject",
                        schema::PermissionOptionKind::RejectOnce,
                    ),
                ];
                let request = schema::RequestPermissionRequest::new(
                    session_id.clone(),
                    schema::ToolCallUpdate::new(id, fields),
                    options,
                );
                let response = tokio::select! { _ = cancel.cancelled() => None, result = cx.send_request(request).block_task() => result.ok() };
                let decision = match response.map(|r| r.outcome) {
                    Some(schema::RequestPermissionOutcome::Selected(selected))
                        if selected.option_id.0.as_ref() == "allow" =>
                    {
                        ApprovalDecision::Approve
                    }
                    _ => ApprovalDecision::Deny,
                };
                let _ = respond.send(decision);
            }
            AgentEvent::QuestionRequest {
                question,
                header,
                options,
                multi_select,
                respond,
                ..
            } => {
                let answer = if !elicitation {
                    agent::QuestionAnswer::unavailable()
                } else {
                    let labels: Vec<String> =
                        options.iter().map(|(label, _)| label.clone()).collect();
                    let mut form = schema::ElicitationSchema::new().title(header);
                    if labels.is_empty() {
                        form = form.property("answer", schema::StringPropertySchema::new(), false);
                    } else if multi_select {
                        form = form
                            .property(
                                "choices",
                                schema::MultiSelectPropertySchema::new(labels.clone()),
                                false,
                            )
                            .property("choices_custom", schema::StringPropertySchema::new(), false);
                    } else {
                        let choices = options
                            .iter()
                            .map(|(label, description)| {
                                schema::EnumOption::new(label, label)
                                    .description(description.clone())
                            })
                            .collect::<Vec<_>>();
                        form = form
                            .property(
                                "answer",
                                schema::StringPropertySchema::new().one_of(choices),
                                false,
                            )
                            .property("answer_custom", schema::StringPropertySchema::new(), false);
                    }
                    let scope = schema::ElicitationSessionScope::new(session_id.clone());
                    let request = schema::CreateElicitationRequest::new(
                        schema::ElicitationFormMode::new(scope, form),
                        question,
                    );
                    let response = tokio::select! { _ = cancel.cancelled() => None, result = cx.send_request(request).block_task() => result.ok() };
                    match response.map(|r| r.action) {
                        Some(schema::ElicitationAction::Accept(answer)) => {
                            let content = answer.content.unwrap_or_default();
                            let custom = content.get(if multi_select {
                                "choices_custom"
                            } else {
                                "answer_custom"
                            });
                            match (content.get("choices"), content.get("answer"), custom) {
                                (
                                    Some(schema::ElicitationContentValue::StringArray(selected)),
                                    _,
                                    Some(schema::ElicitationContentValue::String(text)),
                                ) if multi_select
                                    && !text.trim().is_empty()
                                    && selected.iter().all(|s| labels.contains(s)) =>
                                {
                                    agent::QuestionAnswer::typed(format!(
                                        "{}{}{}",
                                        selected.join(", "),
                                        if selected.is_empty() { "" } else { ", " },
                                        text
                                    ))
                                }
                                (
                                    Some(schema::ElicitationContentValue::StringArray(selected)),
                                    _,
                                    _,
                                ) if multi_select
                                    && !selected.is_empty()
                                    && selected.iter().all(|s| labels.contains(s)) =>
                                {
                                    agent::QuestionAnswer::picked(selected.clone())
                                }
                                (_, _, Some(schema::ElicitationContentValue::String(text)))
                                    if !text.trim().is_empty() =>
                                {
                                    agent::QuestionAnswer::typed(text.clone())
                                }
                                (_, Some(schema::ElicitationContentValue::String(text)), _)
                                    if labels.contains(text) =>
                                {
                                    agent::QuestionAnswer::picked(vec![text.clone()])
                                }
                                (_, Some(schema::ElicitationContentValue::String(text)), _)
                                    if !text.trim().is_empty() =>
                                {
                                    agent::QuestionAnswer::typed(text.clone())
                                }
                                _ => agent::QuestionAnswer::dismissed(),
                            }
                        }
                        _ => agent::QuestionAnswer::dismissed(),
                    }
                };
                let _ = respond.send(answer);
            }
            AgentEvent::SecretRequest { respond, .. } => {
                let _ = respond.send(None);
            }
            AgentEvent::Done {
                session,
                usage,
                result,
                interrupted,
                ..
            } => {
                *guard = Some((*session, *usage));
                done = Some((result, interrupted));
                break;
            }
            _ => {}
        }
    }
    if let Ok(mut active) = entry.cancel.lock() {
        *active = None;
    }
    let _ = handle.await;
    let (result, interrupted) = done.ok_or_else(agent_client_protocol::Error::internal_error)?;
    if interrupted || cancel.is_cancelled() {
        return responder.respond(schema::PromptResponse::new(schema::StopReason::Cancelled));
    }
    match result {
        Ok(text) => {
            send_text(&cx, &session_id, &text)?;
            responder.respond(schema::PromptResponse::new(schema::StopReason::EndTurn))
        }
        Err(error) => responder.respond_with_error(
            agent_client_protocol::Error::internal_error().data(crate::secrets::redact(&error)),
        ),
    }
}

pub async fn serve(
    client: ApiClient,
    config: Config,
    start_mode: PermissionMode,
    auth_failure: Option<String>,
) -> agent_client_protocol::Result<()> {
    let state = Arc::new(Server {
        client,
        config,
        start_mode,
        auth_failure,
        sessions: Mutex::new(HashMap::new()),
        elicitation: AtomicBool::new(false),
        secret_fields: AtomicBool::new(false),
    });
    Agent
        .v1()
        .name("nur")
        .on_receive_request(
            {
                let state = state.clone();
                async move |request: schema::InitializeRequest,
                            responder: Responder<schema::InitializeResponse>,
                            _cx: ConnectionTo<Client>| {
                    state.elicitation.store(
                        request
                            .client_capabilities
                            .elicitation
                            .as_ref()
                            .is_some_and(|caps| caps.supports_form()),
                        Ordering::Relaxed,
                    );
                    // A client that masks secret fields and keeps them out of its transcript may take API keys.
                    state.secret_fields.store(
                        request
                            .client_capabilities
                            .meta
                            .as_ref()
                            .and_then(|meta| meta.get("nur"))
                            .and_then(|nur| nur.get("secretFields"))
                            .and_then(serde_json::Value::as_bool)
                            .unwrap_or(false),
                        Ordering::Relaxed,
                    );
                    let mut meta = serde_json::Map::new();
                    meta.insert(
                        "nur".into(),
                        serde_json::json!({ "selectedSkills": true, "modelCatalog": true, "signIn": true }),
                    );
                    responder.respond(
                        schema::InitializeResponse::new(request.protocol_version)
                            .agent_info(schema::Implementation::new(
                                "nur",
                                env!("CARGO_PKG_VERSION"),
                            ))
                            .meta(meta),
                    )
                }
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            {
                let state = state.clone();
                async move |request: ModelCatalogRequest,
                            responder: Responder<serde_json::Value>,
                            cx: ConnectionTo<Client>| {
                    if request.session_id.is_some() && request.cwd.is_some() {
                        return responder
                            .respond_with_error(invalid("provide either sessionId or cwd"));
                    }
                    let entry = match &request.session_id {
                        Some(id) => match state.get(id) {
                            Some(entry) => Some(entry),
                            None => {
                                return responder.respond_with_error(invalid("unknown session"))
                            }
                        },
                        None => None,
                    };
                    let config = if let Some(entry) = &entry {
                        match entry.runner.lock() {
                            Ok(runner) => runner.config.clone(),
                            Err(_) => {
                                return responder.respond_with_error(
                                    agent_client_protocol::Error::internal_error(),
                                )
                            }
                        }
                    } else {
                        let mut config = state.config.clone();
                        if let Some(cwd) = request.cwd {
                            if !cwd.is_absolute() || !cwd.is_dir() {
                                return responder.respond_with_error(invalid(
                                    "cwd must be an existing absolute directory",
                                ));
                            }
                            config.scope_to(&cwd);
                        }
                        config
                    };
                    let provider = config.provider.clone();
                    let base_url = config.base_url.clone();
                    let connection = cx.clone();
                    cx.spawn(async move {
                        let models = match tokio::task::spawn_blocking(move || {
                            fetch_models(&config)
                        })
                        .await
                        {
                            Ok(Ok(models)) => models,
                            Ok(Err(error)) => return responder.respond_with_error(error),
                            Err(_) => {
                                return responder.respond_with_error(
                                    agent_client_protocol::Error::internal_error(),
                                )
                            }
                        };
                        if let (Some(entry), Some(id)) = (entry, request.session_id) {
                            {
                                let runner = entry
                                    .runner
                                    .lock()
                                    .map_err(|_| agent_client_protocol::Error::internal_error())?;
                                if runner.config.provider != provider
                                    || runner.config.base_url != base_url
                                {
                                    return responder.respond_with_error(invalid(
                                        "provider changed during model discovery",
                                    ));
                                }
                                *entry.models.lock().map_err(|_| {
                                    agent_client_protocol::Error::internal_error()
                                })? = models.clone();
                            }
                            connection.send_notification(schema::SessionNotification::new(
                                schema::SessionId::new(id),
                                schema::SessionUpdate::ConfigOptionUpdate(
                                    schema::ConfigOptionUpdate::new(session_options(&entry)?),
                                ),
                            ))?;
                        }
                        responder.respond(serde_json::json!({ "models": models }))
                    })
                }
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            {
                let state = state.clone();
                async move |request: schema::NewSessionRequest,
                            responder: Responder<schema::NewSessionResponse>,
                            cx: ConnectionTo<Client>| {
                    let server = state.clone();
                    let session_state = state.clone();
                    let connection = cx.clone();
                    cx.spawn(async move {
                        match tokio::task::spawn_blocking(move || server.new_session(request)).await
                        {
                            Ok(Ok(id)) => {
                                let session_id = schema::SessionId::new(id.clone());
                                let Some(entry) = session_state.get(&id) else {
                                    return responder.respond_with_error(
                                        agent_client_protocol::Error::internal_error(),
                                    );
                                };
                                let options = match session_options(&entry) {
                                    Ok(options) => options,
                                    Err(error) => return responder.respond_with_error(error),
                                };
                                responder.respond(
                                    schema::NewSessionResponse::new(id.clone())
                                        .config_options(options),
                                )?;
                                let cwd = entry.cwd.clone();
                                let commands =
                                    tokio::task::spawn_blocking(move || session_commands(&cwd))
                                        .await
                                        .map_err(|_| {
                                            agent_client_protocol::Error::internal_error()
                                        })?;
                                connection.send_notification(schema::SessionNotification::new(
                                    session_id,
                                    schema::SessionUpdate::AvailableCommandsUpdate(
                                        schema::AvailableCommandsUpdate::new(commands),
                                    ),
                                ))?;
                                Ok(())
                            }
                            Ok(Err(error)) => responder.respond_with_error(error),
                            Err(_) => responder
                                .respond_with_error(agent_client_protocol::Error::internal_error()),
                        }
                    })
                }
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            {
                let state = state.clone();
                async move |request: schema::SetSessionConfigOptionRequest,
                            responder: Responder<schema::SetSessionConfigOptionResponse>,
                            cx: ConnectionTo<Client>| {
                    let Some(entry) = state.get(&request.session_id.to_string()) else {
                        return responder.respond_with_error(invalid("unknown session"));
                    };
                    let Some(value) = request.value.as_value_id().map(ToString::to_string) else {
                        return responder
                            .respond_with_error(invalid("option needs a string value"));
                    };
                    let guard = match entry.turn.clone().try_lock_owned() {
                        Ok(guard) => guard,
                        Err(_) => {
                            return responder
                                .respond_with_error(invalid("session already has a running turn"))
                        }
                    };
                    match request.config_id.to_string().as_str() {
                        "mode" => {
                            let Some(mode) = PermissionMode::parse(&value) else {
                                return responder
                                    .respond_with_error(invalid("unknown permission mode"));
                            };
                            entry.permission_mode.set(mode);
                            match session_options(&entry) {
                                Ok(options) => responder
                                    .respond(schema::SetSessionConfigOptionResponse::new(options)),
                                Err(error) => responder.respond_with_error(error),
                            }
                        }
                        "model" | "provider" | "effort" => cx.spawn(async move {
                            let option = request.config_id.to_string();
                            let result = tokio::task::spawn_blocking(move || {
                                let mut guard = guard;
                                match option.as_str() {
                                    "provider" => set_provider(&entry, &mut guard, &value)?,
                                    "effort" => set_effort(&entry, &value)?,
                                    _ => set_model(&entry, &mut guard, &value)?,
                                }
                                session_options(&entry)
                            })
                            .await;
                            match result {
                                Ok(Ok(options)) => responder
                                    .respond(schema::SetSessionConfigOptionResponse::new(options)),
                                Ok(Err(error)) => responder.respond_with_error(error),
                                Err(_) => responder.respond_with_error(
                                    agent_client_protocol::Error::internal_error(),
                                ),
                            }
                        }),
                        _ => responder.respond_with_error(invalid("unknown session option")),
                    }
                }
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            {
                let state = state.clone();
                async move |request: schema::PromptRequest,
                            responder: Responder<schema::PromptResponse>,
                            cx: ConnectionTo<Client>| {
                    let Some(entry) = state.get(&request.session_id.to_string()) else {
                        return responder.respond_with_error(invalid("unknown session"));
                    };
                    let (prompt, selected) = match prompt_text(&request.prompt) {
                        Ok(prompt) => prompt,
                        Err(error) => return responder.respond_with_error(error),
                    };
                    let guard = match entry.turn.clone().try_lock_owned() {
                        Ok(guard) => guard,
                        Err(_) => {
                            return responder
                                .respond_with_error(invalid("session already has a running turn"))
                        }
                    };
                    let selected_sections =
                        match selected_skill_sections(&entry, &selected, &prompt) {
                            Ok(sections) => sections,
                            Err(error) => return responder.respond_with_error(error),
                        };
                    let mut command = prompt.trim().splitn(2, char::is_whitespace);
                    let command_name = command.next();
                    if matches!(command_name, Some("/login" | "/auth")) {
                        if !state.elicitation.load(Ordering::Relaxed) {
                            return responder.respond_with_error(
                                agent_client_protocol::Error::auth_required().data(
                                    "This app cannot show Nur's sign-in choices. Run `nur auth login` in a terminal."
                                )
                            );
                        }
                        let argument = command.next().unwrap_or("").trim().to_string();
                        let connection = cx.clone();
                        let session_id = request.session_id.clone();
                        let client = login_command::LoginClient {
                            secret_fields: state.secret_fields.load(Ordering::Relaxed),
                        };
                        return cx.spawn(login_command::run(entry, guard, argument, connection, session_id, responder, client));
                    }
                    if command_name == Some("/fresh") {
                        let connection = cx.clone();
                        let session_id = request.session_id.clone();
                        return cx.spawn(async move {
                            let result = tokio::task::spawn_blocking(move || {
                                let mut guard = guard;
                                session_fresh::renew(&entry, &mut guard)
                            }).await;
                            let message = match result {
                                Ok(Ok(message)) => message,
                                Ok(Err(error)) => format!("Could not start a fresh provider session: {}", crate::secrets::redact(&error)),
                                Err(_) => return responder.respond_with_error(agent_client_protocol::Error::internal_error()),
                            };
                            send_text(&connection, &session_id, &message)?;
                            responder.respond(schema::PromptResponse::new(schema::StopReason::EndTurn))
                        });
                    }
                    if command_name == Some("/compact") {
                        let cancel = CancellationToken::new();
                        if let Ok(mut active) = entry.cancel.lock() { *active = Some(cancel.clone()); }
                        let connection = cx.clone();
                        let session_id = request.session_id.clone();
                        return cx.spawn(async move {
                            let mut guard = guard;
                            let runner = match entry.runner.lock() {
                                Ok(runner) => runner.clone(),
                                Err(_) => {
                                    if let Ok(mut active) = entry.cancel.lock() { *active = None; }
                                    return responder.respond_with_error(agent_client_protocol::Error::internal_error());
                                }
                            };
                            let Some((session, usage)) = guard.as_mut() else {
                                if let Ok(mut active) = entry.cancel.lock() { *active = None; }
                                return responder.respond_with_error(invalid("session unavailable"));
                            };
                            let result = tokio::select! {
                                _ = cancel.cancelled() => Err(crate::error::NurError::Interrupted),
                                result = crate::typesafe::context::scope(session.id.clone(), cancel.clone(), agent::compact_session(&runner, session, usage)) => result,
                            };
                            if let Ok(mut active) = entry.cancel.lock() { *active = None; }
                            if cancel.is_cancelled() {
                                return responder.respond(schema::PromptResponse::new(schema::StopReason::Cancelled));
                            }
                            let message = match result {
                                Ok(report) => match session.save() {
                                    Ok(()) => report,
                                    Err(error) => format!("{report}\nCould not save the compacted session: {}", crate::secrets::redact(&error.to_string())),
                                },
                                Err(error) => format!("Compaction failed: {}", crate::secrets::redact(&error.to_string())),
                            };
                            send_text(&connection, &session_id, &message)?;
                            responder.respond(schema::PromptResponse::new(schema::StopReason::EndTurn))
                        });
                    }
                    if matches!(command_name, Some("/model" | "/models")) {
                        let argument = command.next().unwrap_or("").trim().to_string();
                        let connection = cx.clone();
                        let session_id = request.session_id.clone();
                        let elicitation = state.elicitation.load(Ordering::Relaxed);
                        return cx.spawn(model_command::run(entry, guard, argument, connection, session_id, responder, elicitation));
                    }
                    if command_name == Some("/skills") {
                        let argument = command.next().unwrap_or("").trim().to_string();
                        let connection = cx.clone();
                        let session_id = request.session_id.clone();
                        return cx.spawn(async move {
                            let result = tokio::task::spawn_blocking(move || {
                                let _guard = guard;
                                let message = if argument == "trust" {
                                    match agent::skill_trust::trust(&entry.cwd) {
                                        Ok(0) => "No project-local skills found.".to_string(),
                                        Ok(count) => {
                                            agent::skill_cache::invalidate_cache();
                                            format!("Trusted {count} project skill(s) as they stand now; edits require trusting them again.")
                                        }
                                        Err(error) => format!("Skills trust failed: {}", crate::secrets::redact(&error.to_string())),
                                    }
                                } else if argument.is_empty() || argument == "list" {
                                    let skills = agent::skills::load_skills(&entry.cwd).into_iter()
                                        .filter(|skill| skill.user_invocable)
                                        .map(|skill| format!("/{} — {}", skill.name, skill.description))
                                        .collect::<Vec<_>>();
                                    let pending = agent::skill_trust::pending_count(&entry.cwd);
                                    format!("Skills:\n{}\nProject skills awaiting trust: {pending}. Use /skills trust to approve the current files.", skills.join("\n"))
                                } else {
                                    "Use /skills to list available skills or /skills trust to trust this project's current skill files.".to_string()
                                };
                                (message, session_commands(&entry.cwd))
                            }).await;
                            let (message, commands) = result.map_err(|_| agent_client_protocol::Error::internal_error())?;
                            send_text(&connection, &session_id, &message)?;
                            connection.send_notification(schema::SessionNotification::new(
                                session_id,
                                schema::SessionUpdate::AvailableCommandsUpdate(schema::AvailableCommandsUpdate::new(commands)),
                            ))?;
                            responder.respond(schema::PromptResponse::new(schema::StopReason::EndTurn))
                        });
                    }
                    if command_name == Some("/provider") {
                        let requested = command.next().unwrap_or("").trim().to_string();
                        let connection = cx.clone();
                        let session_id = request.session_id.clone();
                        let elicitation = state.elicitation.load(Ordering::Relaxed);
                        return cx.spawn(async move {
                            let requested = if requested.is_empty() && elicitation {
                                let cancel = CancellationToken::new();
                                if let Ok(mut active) = entry.cancel.lock() {
                                    *active = Some(cancel.clone());
                                }
                                let answer = provider_picker::choose(&connection, &session_id, &cancel).await;
                                if let Ok(mut active) = entry.cancel.lock() {
                                    *active = None;
                                }
                                if cancel.is_cancelled() {
                                    return responder.respond(schema::PromptResponse::new(schema::StopReason::Cancelled));
                                }
                                match answer {
                                    Ok(Some(value)) => value,
                                    Ok(None) => {
                                        send_text(&connection, &session_id, "Provider selection cancelled.")?;
                                        return responder.respond(schema::PromptResponse::new(schema::StopReason::EndTurn));
                                    }
                                    Err(error) => return responder.respond_with_error(error),
                                }
                            } else {
                                requested
                            };
                            let worker_entry = entry.clone();
                            let result = tokio::task::spawn_blocking(move || -> agent_client_protocol::Result<String> {
                                if requested.is_empty() || requested == "list" {
                                    let current = worker_entry.runner.lock().map_err(|_| agent_client_protocol::Error::internal_error())?.config.provider.clone();
                                    let providers = crate::providers::PROVIDERS.iter()
                                        .map(|provider| format!("{} — {}", provider.id, provider.name))
                                        .collect::<Vec<_>>().join("\n");
                                    return Ok(format!("Current provider: {current}\nChoose with /provider <id>:\n{providers}"));
                                }
                                let mut guard = guard;
                                let provider = crate::providers::resolve_provider_alias(&requested)
                                    .ok_or_else(|| invalid("unknown provider"))?;
                                set_provider(&worker_entry, &mut guard, provider.id)?;
                                Ok(format!("Provider switched to {}.", provider.id))
                            }).await;
                            let message = match result {
                                Ok(Ok(message)) => message,
                                Ok(Err(error)) if error.code == agent_client_protocol::ErrorCode::AUTH_REQUIRED => {
                                    return responder.respond_with_error(error);
                                }
                                Ok(Err(error)) => format!("Provider change failed: {error}. Sign in to the provider first if credentials are required."),
                                Err(_) => return responder.respond_with_error(agent_client_protocol::Error::internal_error()),
                            };
                            send_text(&connection, &session_id, &message)?;
                            connection.send_notification(schema::SessionNotification::new(
                                session_id,
                                schema::SessionUpdate::ConfigOptionUpdate(schema::ConfigOptionUpdate::new(session_options(&entry)?)),
                            ))?;
                            responder.respond(schema::PromptResponse::new(schema::StopReason::EndTurn))
                        });
                    }
                    if let Some(argument) = jev_argument(&prompt) {
                        let argument = argument.to_string();
                        let cancel = CancellationToken::new();
                        if let Ok(mut active) = entry.cancel.lock() {
                            *active = Some(cancel.clone());
                        }
                        let connection = cx.clone();
                        let session_id = request.session_id.clone();
                        let elicitation = state.elicitation.load(Ordering::Relaxed);
                        return cx.spawn(async move {
                            struct CancelOnDrop(CancellationToken);
                            impl Drop for CancelOnDrop {
                                fn drop(&mut self) {
                                    self.0.cancel();
                                }
                            }
                            let _cancel_on_drop = CancelOnDrop(cancel.clone());
                            let _guard = guard;
                            let argument = if argument == "use" && elicitation {
                                let selection = jev_route::choose(&connection, &session_id, &cancel).await;
                                if !matches!(selection, Ok(Some(_))) {
                                    if let Ok(mut active) = entry.cancel.lock() { *active = None; }
                                }
                                match selection {
                                    Ok(Some(value)) => value,
                                    Ok(None) if cancel.is_cancelled() => return responder.respond(schema::PromptResponse::new(schema::StopReason::Cancelled)),
                                    Ok(None) => {
                                        send_text(&connection, &session_id, "Jev engine selection cancelled.")?;
                                        return responder.respond(schema::PromptResponse::new(schema::StopReason::EndTurn));
                                    }
                                    Err(error) => return responder.respond_with_error(error),
                                }
                            } else { argument };
                            let worker_entry = entry.clone();
                            let worker_id = session_id.to_string();
                            let worker_cancel = cancel.clone();
                            let result = tokio::task::spawn_blocking(move || {
                                run_jev(&worker_entry, &worker_id, &argument, worker_cancel)
                            })
                            .await;
                            if let Ok(mut active) = entry.cancel.lock() {
                                *active = None;
                            }
                            if cancel.is_cancelled() {
                                return responder.respond(schema::PromptResponse::new(
                                    schema::StopReason::Cancelled,
                                ));
                            }
                            let message = match result {
                                Ok(Ok(message)) => message,
                                Ok(Err(error)) => format!("Jev: {error}"),
                                Err(_) => {
                                    return responder.respond_with_error(
                                        agent_client_protocol::Error::internal_error(),
                                    )
                                }
                            };
                            send_text(&connection, &session_id, &message)?;
                            responder
                                .respond(schema::PromptResponse::new(schema::StopReason::EndTurn))
                        });
                    }
                    if let Some(message) = local_command(&entry, &prompt, &guard) {
                        send_text(&cx, &request.session_id, &message)?;
                        let options = session_options(&entry)?;
                        cx.send_notification(schema::SessionNotification::new(
                            request.session_id.clone(),
                            schema::SessionUpdate::ConfigOptionUpdate(
                                schema::ConfigOptionUpdate::new(options),
                            ),
                        ))?;
                        return responder
                            .respond(schema::PromptResponse::new(schema::StopReason::EndTurn));
                    }
                    if let Some(name) = command_name.filter(|name| tui_command_takes_precedence(name)) {
                        if let Some(message) = tui_command::app_owned(name, &entry.cwd) {
                            send_text(&cx, &request.session_id, &message)?;
                            return responder.respond(schema::PromptResponse::new(schema::StopReason::EndTurn));
                        }
                        let raw = prompt.trim().to_string();
                        let connection = cx.clone();
                        let session_id = request.session_id.clone();
                        let elicitation = state.elicitation.load(Ordering::Relaxed);
                        return cx.spawn(tui_command::run(entry, guard, raw, connection, session_id, responder, elicitation));
                    }
                    // Commands answer signed out; only a turn needs the provider.
                    let refusal = entry.signed_out.lock().ok().and_then(|reason| reason.clone());
                    if let Some(reason) = refusal {
                        return responder.respond_with_error(
                            agent_client_protocol::Error::auth_required()
                                .data(format!("{reason}\nSign in with /login to use this chat."))
                        );
                    }
                    let prompt = match skill_prompt(&entry, &prompt) {
                        Ok(SkillPrompt::Turn(prompt)) if selected_sections.is_empty() => prompt,
                        Ok(SkillPrompt::Turn(prompt)) => {
                            format!("{}\n{prompt}", selected_sections.join("\n"))
                        }
                        Ok(SkillPrompt::Notice(message)) => {
                            send_text(&cx, &request.session_id, &message)?;
                            return responder
                                .respond(schema::PromptResponse::new(schema::StopReason::EndTurn));
                        }
                        Err(error) => return responder.respond_with_error(error),
                    };
                    let prompt = tui_command::with_command_context(&entry, prompt);
                    let cancel = CancellationToken::new();
                    if let Ok(mut active) = entry.cancel.lock() {
                        *active = Some(cancel.clone());
                    }
                    let connection = cx.clone();
                    let elicitation = state.elicitation.load(Ordering::Relaxed);
                    cx.spawn(async move {
                        serve_turn(
                            entry,
                            guard,
                            prompt,
                            cancel,
                            responder,
                            TurnClient {
                                session_id: request.session_id,
                                cx: connection,
                                elicitation,
                            },
                        )
                        .await
                    })
                }
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_notification(
            {
                let state = state.clone();
                async move |request: schema::CancelNotification, _cx: ConnectionTo<Client>| {
                    if let Some(entry) = state.get(&request.session_id.to_string()) {
                        if let Ok(active) = entry.cancel.lock() {
                            if let Some(token) = active.as_ref() {
                                token.cancel();
                            }
                        }
                    }
                    Ok(())
                }
            },
            agent_client_protocol::on_receive_notification!(),
        )
        .connect_to(Stdio::new())
        .await
}
