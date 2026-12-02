//! Antigravity through Google's own ACP server (`agy acp`).
//!
//! Google lets a third-party client use an Antigravity subscription only by
//! running the unmodified binary over ACP (or `agy -p`), signed in through the
//! binary's own `oauth-personal` flow. Extracting or proxying the OAuth token
//! and calling Cloud Code's internal API are grounds for account suspension
//! (Antigravity ToS clarification, discuss.ai.google.dev 2026-10-26; Google
//! DevRel, 2026-12-01). So nur never touches the Google credential here: it
//! launches `agy acp`, speaks ACP JSON-RPC over stdio, and agy runs its own
//! tools in the workspace. agy's permission requests go through nur's approval
//! flow, and its tool activity shows as reasoning lines.
//!
//! One agy process and one ACP session serve one nur conversation (the state
//! lives on the `ApiClient`, like the Cursor chat chain), so agy keeps its own
//! history and nur sends only the new user messages each turn.

use crate::api::types::{
    ApiResponse, ApiUsage, InputTokensDetails, OutputTokensDetails, ResponseRequest,
};
use crate::api::StreamEvent;
use crate::error::{NurError, Result};
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Stored in `auth.json` for an Antigravity sign-in. Not a token: agy holds
/// the Google session, and requests go through `agy acp`.
pub const AGY_ACP_SESSION_TOKEN: &str = "agy-acp-session";

pub fn is_cli_session_token(token: &str) -> bool {
    token.trim() == AGY_ACP_SESSION_TOKEN
}

/// ACP error code for "Authentication required".
const AUTH_REQUIRED: i64 = -32000;

/// Environment agy must not see: it signs in with its own Google session, so a
/// Gemini key or cloud project nur happens to hold must not switch its auth.
const SCRUBBED_ENV: &[&str] = &[
    "GEMINI_API_KEY",
    "GOOGLE_API_KEY",
    "GOOGLE_APPLICATION_CREDENTIALS",
    "GOOGLE_CLOUD_PROJECT",
    "GOOGLE_CLOUD_LOCATION",
    "GOOGLE_GENAI_USE_VERTEXAI",
    "NUR_GOOGLE_CLIENT_ID",
    "NUR_GOOGLE_CLIENT_SECRET",
];

/// Tool kinds agy may run without asking: they only look.
const READ_ONLY_KINDS: &[&str] = &["read", "search", "fetch", "think"];

/// The `agy` binary: `NUR_AGY_BIN`, then PATH, then the installer's default
/// per-user locations.
pub fn resolve_bin() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("NUR_AGY_BIN").map(PathBuf::from) {
        // Windows runs only `.exe`/`.cmd` launchers, so an extensionless path
        // takes its launcher sibling first, the way PATH lookup does.
        if cfg!(windows) && path.extension().is_none() {
            for ext in ["exe", "cmd"] {
                let launcher = path.with_extension(ext);
                if launcher.is_file() {
                    return Some(launcher);
                }
            }
        }
        if path.is_file() {
            return Some(path);
        }
    }
    let names: &[&str] = if cfg!(windows) {
        &["agy.exe", "agy.cmd", "agy"]
    } else {
        &["agy"]
    };
    if let Some(path) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path) {
            for name in names {
                let candidate = dir.join(name);
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
    }
    let mut fallbacks = Vec::new();
    if let Some(local) = dirs::data_local_dir() {
        fallbacks.push(local.join("agy").join("bin").join(names[0]));
    }
    if let Some(home) = crate::config::home_dir() {
        fallbacks.push(home.join(".local").join("bin").join(names[0]));
    }
    fallbacks.into_iter().find(|p| p.is_file())
}

/// What nur records for an Antigravity sign-in: a marker, never a credential.
pub fn session_tokens_from_cli() -> Option<crate::oauth::OAuthTokens> {
    resolve_bin()?;
    Some(crate::oauth::OAuthTokens {
        access_token: AGY_ACP_SESSION_TOKEN.into(),
        refresh_token: Some("agy".into()),
        expires_at: None,
        meta: Some(crate::auth::OauthMeta {
            issuer: "antigravity".into(),
            client_id: "agy-acp".into(),
            extra: json!({ "cli_session": true, "via": "agy acp" }),
        }),
    })
}

pub const INSTALL_HINT: &str = "Antigravity runs through Google's agy CLI. Install it from \
https://antigravity.google/docs/cli, sign in once by running `agy`, then retry.";

/// Per-conversation state held by the `ApiClient`.
#[derive(Default)]
pub(crate) struct AgyState {
    conn: Option<Conn>,
    /// How many `input` items the live ACP session has already seen.
    items_sent: usize,
}

struct Conn {
    child: Child,
    tree: crate::process_tree::ProcessTree,
    stdin: ChildStdin,
    rx: Receiver<Value>,
    stderr_tail: Arc<Mutex<String>>,
    next_id: u64,
    session_id: String,
    cwd: PathBuf,
    /// `configOptions` from `session/new`, kept current by
    /// `config_option_update` notifications.
    config: Vec<Value>,
}

impl Drop for Conn {
    fn drop(&mut self) {
        self.tree.terminate(&mut self.child);
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// What an agent-to-client request or notification turned into for a turn.
struct Turn<'a> {
    on_event: &'a mut dyn FnMut(StreamEvent),
    text: String,
    /// Tool calls already announced, so updates do not repeat the line.
    announced: std::collections::HashSet<String>,
    /// Refuse every permission (one-shot side calls: nobody is there to ask).
    refuse_all: bool,
}

impl Conn {
    fn spawn(bin: &Path, cwd: &Path) -> Result<Self> {
        let mut cmd = Command::new(bin);
        cmd.arg("acp")
            .current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for key in SCRUBBED_ENV {
            cmd.env_remove(key);
        }
        let (mut child, tree) = crate::process_tree::ProcessTree::spawn_with_flags(
            &mut cmd,
            crate::process_tree::CREATE_NO_WINDOW,
        )
        .map_err(|e| NurError::Other(format!("could not start `agy acp` ({e}). {INSTALL_HINT}")))?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| NurError::Other("agy acp: no stdin".into()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| NurError::Other("agy acp: no stdout".into()))?;
        let stderr = child.stderr.take();
        let stderr_tail = Arc::new(Mutex::new(String::new()));
        let (tx, rx) = std::sync::mpsc::channel::<Value>();
        let tail = stderr_tail.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout)
                .lines()
                .map_while(std::result::Result::ok)
            {
                let line = line.trim();
                if line.starts_with('{') {
                    if let Ok(v) = serde_json::from_str::<Value>(line) {
                        if tx.send(v).is_err() {
                            break;
                        }
                        continue;
                    }
                }
                push_tail(&tail, line);
            }
        });
        if let Some(stderr) = stderr {
            let tail = stderr_tail.clone();
            std::thread::spawn(move || {
                for line in BufReader::new(stderr)
                    .lines()
                    .map_while(std::result::Result::ok)
                {
                    push_tail(&tail, &line);
                }
            });
        }
        Ok(Self {
            child,
            tree,
            stdin,
            rx,
            stderr_tail,
            next_id: 0,
            session_id: String::new(),
            cwd: cwd.to_path_buf(),
            config: Vec::new(),
        })
    }

    /// Start agy, initialize, and open a session (signing in through agy's own
    /// browser flow when it has no session yet).
    fn open(cwd: &Path, cancel: &tokio_util::sync::CancellationToken) -> Result<Self> {
        let bin = resolve_bin().ok_or_else(|| NurError::Other(INSTALL_HINT.into()))?;
        let mut conn = Self::spawn(&bin, cwd)?;
        let mut sink = |_: StreamEvent| {};
        let mut turn = Turn::quiet(&mut sink);
        conn.call(
            "initialize",
            json!({
                "protocolVersion": 1,
                "clientCapabilities": {
                    "fs": { "readTextFile": false, "writeTextFile": false },
                    "terminal": false
                },
                "clientInfo": {
                    "name": "nur",
                    "title": "NurCLI",
                    "version": env!("CARGO_PKG_VERSION")
                }
            }),
            Duration::from_secs(60),
            cancel,
            &mut turn,
        )?;
        let params = json!({ "cwd": cwd.display().to_string(), "mcpServers": [] });
        let opened = match conn.call(
            "session/new",
            params.clone(),
            Duration::from_secs(90),
            cancel,
            &mut turn,
        ) {
            Err(NurError::Api { status: 401, .. }) => {
                // agy opens the Google sign-in in the browser itself.
                conn.call(
                    "authenticate",
                    json!({ "methodId": "oauth-personal" }),
                    Duration::from_secs(600),
                    cancel,
                    &mut turn,
                )?;
                conn.call(
                    "session/new",
                    params,
                    Duration::from_secs(90),
                    cancel,
                    &mut turn,
                )?
            }
            other => other?,
        };
        conn.session_id = opened
            .get("sessionId")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        if conn.session_id.is_empty() {
            return Err(NurError::Other("agy acp opened no session".into()));
        }
        conn.config = opened
            .get("configOptions")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        conn.publish_efforts();
        Ok(conn)
    }

    fn write(&mut self, message: &Value) -> Result<()> {
        let mut line = message.to_string();
        line.push('\n');
        self.stdin
            .write_all(line.as_bytes())
            .and_then(|()| self.stdin.flush())
            .map_err(|e| NurError::Other(format!("agy acp stopped ({e}){}", self.tail_note())))
    }

    fn tail_note(&self) -> String {
        let tail = self
            .stderr_tail
            .lock()
            .map(|t| t.clone())
            .unwrap_or_default();
        let tail = tail.trim();
        if tail.is_empty() {
            String::new()
        } else {
            format!(": {}", last_lines(tail, 6))
        }
    }

    /// Send a request and wait for its answer, serving agent requests and
    /// notifications that arrive meanwhile. `idle` bounds the silence between
    /// messages, not the whole call: a long agy turn keeps talking.
    fn call(
        &mut self,
        method: &str,
        params: Value,
        idle: Duration,
        cancel: &tokio_util::sync::CancellationToken,
        turn: &mut Turn<'_>,
    ) -> Result<Value> {
        self.next_id += 1;
        let id = self.next_id;
        self.write(&json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }))?;
        let mut last = Instant::now();
        let mut cancel_sent: Option<Instant> = None;
        loop {
            if cancel.is_cancelled() {
                match cancel_sent {
                    None if method == "session/prompt" => {
                        let note = json!({
                            "jsonrpc": "2.0",
                            "method": "session/cancel",
                            "params": { "sessionId": self.session_id }
                        });
                        let _ = self.write(&note);
                        cancel_sent = Some(Instant::now());
                    }
                    None => return Err(NurError::Interrupted),
                    Some(at) if at.elapsed() > Duration::from_secs(5) => {
                        return Err(NurError::Interrupted)
                    }
                    Some(_) => {}
                }
            }
            let message = match self.rx.recv_timeout(Duration::from_millis(200)) {
                Ok(message) => message,
                Err(RecvTimeoutError::Timeout) => {
                    if last.elapsed() > idle {
                        return Err(NurError::Other(format!(
                            "agy acp went quiet for {}s during {method}{}",
                            idle.as_secs(),
                            self.tail_note()
                        )));
                    }
                    continue;
                }
                Err(RecvTimeoutError::Disconnected) => {
                    return Err(NurError::Other(format!(
                        "agy acp exited{}",
                        self.tail_note()
                    )));
                }
            };
            last = Instant::now();
            if let Some(name) = message.get("method").and_then(Value::as_str) {
                let params = message.get("params").cloned().unwrap_or(Value::Null);
                match message.get("id").cloned() {
                    Some(request_id) => {
                        let reply = self.answer(name, &params, turn, cancel);
                        let envelope = match reply {
                            Ok(result) => {
                                json!({ "jsonrpc": "2.0", "id": request_id, "result": result })
                            }
                            Err(msg) => json!({
                                "jsonrpc": "2.0",
                                "id": request_id,
                                "error": { "code": -32601, "message": msg }
                            }),
                        };
                        self.write(&envelope)?;
                    }
                    None => self.notify(name, &params, turn),
                }
                continue;
            }
            if message.get("id").and_then(Value::as_u64) != Some(id) {
                continue;
            }
            if let Some(error) = message.get("error") {
                let code = error.get("code").and_then(Value::as_i64).unwrap_or(0);
                let text = error
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("error")
                    .to_string();
                if code == AUTH_REQUIRED {
                    // A 401 so nur reports it as a sign-in problem.
                    return Err(NurError::Api {
                        status: 401,
                        message: format!("Antigravity sign-in required: {text}"),
                    });
                }
                return Err(NurError::Other(format!("agy acp {method}: {text}")));
            }
            if cancel_sent.is_some() {
                return Err(NurError::Interrupted);
            }
            return Ok(message.get("result").cloned().unwrap_or(Value::Null));
        }
    }

    /// Answer a request agy sent to nur.
    fn answer(
        &mut self,
        method: &str,
        params: &Value,
        turn: &mut Turn<'_>,
        cancel: &tokio_util::sync::CancellationToken,
    ) -> std::result::Result<Value, String> {
        if method != "session/request_permission" {
            // nur advertises no fs or terminal capability; agy uses its own.
            return Err(format!("nur does not serve {method}"));
        }
        let call = params.get("toolCall").cloned().unwrap_or(Value::Null);
        let options = params
            .get("options")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let kind = call.get("kind").and_then(Value::as_str).unwrap_or("other");
        let call_id = call.get("toolCallId").and_then(Value::as_str).unwrap_or("");
        // `interaction_*` ids are agy asking the user a question, which this
        // relay cannot show; declining lets agy continue without it.
        let allow = if turn.refuse_all || call_id.starts_with("interaction_") {
            false
        } else if READ_ONLY_KINDS.contains(&kind) {
            true
        } else {
            let (respond, decided) = std::sync::mpsc::channel::<bool>();
            (turn.on_event)(StreamEvent::ApprovalRequest {
                name: format!("antigravity {kind}"),
                args: approval_summary(&call),
                respond,
            });
            loop {
                if cancel.is_cancelled() {
                    break false;
                }
                match decided.recv_timeout(Duration::from_millis(200)) {
                    Ok(answer) => break answer,
                    Err(RecvTimeoutError::Timeout) => continue,
                    // Nobody handles approvals on this path: never assume yes.
                    Err(RecvTimeoutError::Disconnected) => break false,
                }
            }
        };
        Ok(permission_outcome(&options, allow))
    }

    fn notify(&mut self, method: &str, params: &Value, turn: &mut Turn<'_>) {
        if method != "session/update" {
            return;
        }
        let Some(update) = params.get("update") else {
            return;
        };
        match update
            .get("sessionUpdate")
            .and_then(Value::as_str)
            .unwrap_or("")
        {
            "agent_message_chunk" => {
                if let Some(text) = content_text(update) {
                    turn.text.push_str(&text);
                    (turn.on_event)(StreamEvent::TextDelta(text));
                }
            }
            "agent_thought_chunk" => {
                if let Some(text) = content_text(update) {
                    (turn.on_event)(StreamEvent::ReasoningDelta(text));
                }
            }
            "tool_call" | "tool_call_update" => {
                let id = update
                    .get("toolCallId")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let status = update.get("status").and_then(Value::as_str).unwrap_or("");
                let line = tool_line(update);
                if status == "failed" {
                    (turn.on_event)(StreamEvent::ReasoningDelta(format!("\n✗ {line} failed\n")));
                } else if turn.announced.insert(id) {
                    (turn.on_event)(StreamEvent::ReasoningDelta(format!("\n▸ {line}\n")));
                }
            }
            "plan" => {
                let steps = update
                    .get("entries")
                    .and_then(Value::as_array)
                    .map(|entries| {
                        entries
                            .iter()
                            .filter_map(|e| e.get("content").and_then(Value::as_str))
                            .map(|s| format!("- {s}"))
                            .collect::<Vec<_>>()
                            .join("\n")
                    })
                    .unwrap_or_default();
                if !steps.is_empty() {
                    (turn.on_event)(StreamEvent::ReasoningDelta(format!("\n{steps}\n")));
                }
            }
            "config_option_update" => {
                if let Some(options) = update.get("configOptions").and_then(Value::as_array) {
                    self.config = options.clone();
                }
            }
            _ => {}
        }
    }

    /// agy's `thought_level` choices are the effort rungs for every model it
    /// offers; record them so nur shows and sends exactly those.
    fn publish_efforts(&self) {
        let levels = self.option_values("thought_level");
        if levels.is_empty() {
            return;
        }
        for model in self.option_values("model") {
            crate::providers::record_live_efforts("antigravity", &model, &levels);
        }
    }

    fn option_values(&self, id: &str) -> Vec<String> {
        self.config
            .iter()
            .find(|o| o.get("id").and_then(Value::as_str) == Some(id))
            .and_then(|o| o.get("options").and_then(Value::as_array))
            .map(|opts| {
                opts.iter()
                    .filter_map(|o| o.get("value").and_then(Value::as_str))
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default()
    }

    fn current_value(&self, id: &str) -> Option<String> {
        self.config
            .iter()
            .find(|o| o.get("id").and_then(Value::as_str) == Some(id))
            .and_then(|o| o.get("currentValue").and_then(Value::as_str))
            .map(str::to_string)
    }

    fn set_option(
        &mut self,
        id: &str,
        value: &str,
        cancel: &tokio_util::sync::CancellationToken,
    ) -> Result<()> {
        if self.current_value(id).as_deref() == Some(value) {
            return Ok(());
        }
        let mut sink = |_: StreamEvent| {};
        let mut turn = Turn::quiet(&mut sink);
        let params = json!({ "sessionId": self.session_id, "configId": id, "value": value });
        let result = self.call(
            "session/set_config_option",
            params,
            Duration::from_secs(60),
            cancel,
            &mut turn,
        )?;
        if let Some(options) = result.get("configOptions").and_then(Value::as_array) {
            self.config = options.clone();
            self.publish_efforts();
        }
        Ok(())
    }

    /// Mirror nur's permission mode in agy's own modes, when agy offers the
    /// match: plan plans first, auto accepts edits without asking (commands
    /// still come to nur), manual is agy's default.
    fn apply_mode(
        &mut self,
        mode: Option<crate::agent::PermissionMode>,
        cancel: &tokio_util::sync::CancellationToken,
    ) -> Result<()> {
        use crate::agent::PermissionMode;
        let Some(mode) = mode else {
            return Ok(());
        };
        let wanted = match mode {
            PermissionMode::Plan => "plan",
            PermissionMode::Auto => "accept-edits",
            PermissionMode::Manual => "default",
        };
        if self.option_values("mode").iter().any(|m| m == wanted) {
            self.set_option("mode", wanted, cancel)?;
        }
        Ok(())
    }

    /// Point the session at `model` and `effort` (both already in nur's terms).
    fn apply_route(
        &mut self,
        model: &str,
        effort: Option<&str>,
        cancel: &tokio_util::sync::CancellationToken,
    ) -> Result<()> {
        let offered = self.option_values("model");
        if !offered.is_empty() {
            let (value, tier) = match_model(model, &offered).ok_or_else(|| {
                NurError::Other(format!(
                    "Antigravity does not offer '{model}' to this Google account; it offers {}",
                    offered.join(", ")
                ))
            })?;
            self.set_option("model", &value, cancel)?;
            let levels = self.option_values("thought_level");
            if let Some(level) = effort
                .map(str::to_string)
                .or(tier)
                .filter(|l| levels.iter().any(|v| v == l))
            {
                self.set_option("thought_level", &level, cancel)?;
            }
        }
        Ok(())
    }
}

impl<'a> Turn<'a> {
    fn quiet(sink: &'a mut dyn FnMut(StreamEvent)) -> Self {
        Self {
            on_event: sink,
            text: String::new(),
            announced: Default::default(),
            refuse_all: true,
        }
    }
}

fn push_tail(tail: &Mutex<String>, line: &str) {
    if let Ok(mut t) = tail.lock() {
        t.push_str(line);
        t.push('\n');
        if t.len() > 4000 {
            let cut = t.len() - 4000;
            let cut = (cut..t.len()).find(|i| t.is_char_boundary(*i)).unwrap_or(0);
            t.drain(..cut);
        }
    }
}

fn last_lines(text: &str, n: usize) -> String {
    let lines: Vec<&str> = text.lines().collect();
    lines[lines.len().saturating_sub(n)..].join(" | ")
}

fn content_text(update: &Value) -> Option<String> {
    let content = update.get("content")?;
    if content.get("type").and_then(Value::as_str) != Some("text") {
        return None;
    }
    content
        .get("text")
        .and_then(Value::as_str)
        .filter(|t| !t.is_empty())
        .map(str::to_string)
}

/// One line for an agy tool call: its kind and title (`edit: File main.rs`).
fn tool_line(update: &Value) -> String {
    let kind = update.get("kind").and_then(Value::as_str).unwrap_or("tool");
    let title = update
        .get("title")
        .and_then(Value::as_str)
        .or_else(|| update.get("name").and_then(Value::as_str))
        .unwrap_or("");
    if title.is_empty() {
        kind.to_string()
    } else {
        format!("{kind}: {title}")
    }
}

/// What the approval prompt shows for an agy tool call: its title, then the
/// raw input agy will run with.
fn approval_summary(call: &Value) -> String {
    let line = tool_line(call);
    let input = call
        .get("rawInput")
        .map(|v| serde_json::to_string_pretty(v).unwrap_or_default())
        .unwrap_or_default();
    if input.is_empty() || input == "null" {
        line
    } else {
        format!("{line}\n{input}")
    }
}

/// The ACP outcome for a permission answer: the first option of the wanted
/// kind (once before always), or `cancelled` when agy offered none.
pub(crate) fn permission_outcome(options: &[Value], allow: bool) -> Value {
    let wanted: &[&str] = if allow {
        &["allow_once", "allow_always"]
    } else {
        &["reject_once", "reject_always"]
    };
    for kind in wanted {
        if let Some(id) = options
            .iter()
            .find(|o| o.get("kind").and_then(Value::as_str) == Some(kind))
            .and_then(|o| o.get("optionId").and_then(Value::as_str))
        {
            return json!({ "outcome": { "outcome": "selected", "optionId": id } });
        }
    }
    json!({ "outcome": { "outcome": "cancelled" } })
}

/// Map nur's model id onto an offered `model` value, plus the thinking tier a
/// legacy tiered id carried (`gemini-4-hydrogen-high` → (`gemini-4-hydrogen`,
/// `high`)).
pub(crate) fn match_model(model: &str, offered: &[String]) -> Option<(String, Option<String>)> {
    let bare = model.trim().trim_start_matches("models/");
    if let Some(hit) = offered.iter().find(|v| v.eq_ignore_ascii_case(bare)) {
        return Some((hit.clone(), None));
    }
    for tier in ["xhigh", "high", "medium", "low"] {
        if let Some(base) = bare.strip_suffix(&format!("-{tier}")) {
            if let Some(hit) = offered.iter().find(|v| v.eq_ignore_ascii_case(base)) {
                return Some((hit.clone(), Some(tier.to_string())));
            }
        }
    }
    None
}

/// The user's new messages for this turn, or the whole conversation replayed
/// when agy's session is fresh (a new process, `/model`, or a resumed nur
/// session). nur's own system prompt is not sent: agy brings its own, and it
/// describes tools agy does not have.
pub(crate) fn prompt_text(items: &[Value], already_sent: usize) -> String {
    const REPLAY_CAP: usize = 400_000;
    // nur's own notes to its model (`[nur turn state]`: nur's permission mode
    // and tools) describe a harness agy is not running in.
    let message = |item: &Value| -> Option<(String, String)> {
        if item
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or("message")
            != "message"
        {
            return None;
        }
        let role = item
            .get("role")
            .and_then(Value::as_str)
            .unwrap_or("user")
            .to_string();
        let text = super::cursor_cli::message_text(item);
        let text = text.trim();
        let internal = text.starts_with(crate::agent::prompt::TURN_STATE_MARKER);
        (!text.is_empty() && !internal).then(|| (role, text.to_string()))
    };
    let users = |slice: &[(String, String)]| -> String {
        slice
            .iter()
            .filter(|(role, _)| role == "user")
            .map(|(_, text)| text.as_str())
            .collect::<Vec<_>>()
            .join("\n\n")
    };
    if already_sent > 0 && already_sent <= items.len() {
        let fresh: Vec<(String, String)> =
            items[already_sent..].iter().filter_map(message).collect();
        let text = users(&fresh);
        if !text.is_empty() {
            return text;
        }
    }
    let all: Vec<(String, String)> = items.iter().filter_map(message).collect();
    // Everything after nur's last answer is this turn; before it, history.
    let Some(last_answer) = all.iter().rposition(|(role, _)| role == "assistant") else {
        let text = users(&all);
        return if text.is_empty() {
            "Continue.".into()
        } else {
            text
        };
    };
    let mut history = String::new();
    for (role, text) in &all[..=last_answer] {
        let who = if role == "user" { "User" } else { "Assistant" };
        history.push_str(&format!("{who}:\n{text}\n\n"));
    }
    if history.len() > REPLAY_CAP {
        let cut = history.len() - REPLAY_CAP;
        let cut = (cut..history.len())
            .find(|i| history.is_char_boundary(*i))
            .unwrap_or(0);
        history.drain(..cut);
    }
    let latest = users(&all[last_answer + 1..]);
    format!(
        "Earlier in this conversation (replayed by nur; you have not seen it):\n\n{history}\
         ---\n\n{}",
        if latest.is_empty() {
            "Continue."
        } else {
            latest.as_str()
        }
    )
}

fn usage_from(result: &Value) -> Option<ApiUsage> {
    let u = result.get("usage")?;
    let n = |k: &str| u.get(k).and_then(Value::as_u64).unwrap_or(0);
    let input = n("inputTokens");
    let output = n("outputTokens");
    Some(ApiUsage {
        input_tokens: input,
        output_tokens: output,
        total_tokens: n("totalTokens").max(input + output),
        output_tokens_details: Some(OutputTokensDetails {
            reasoning_tokens: n("thoughtTokens"),
        }),
        input_tokens_details: Some(InputTokensDetails {
            cached_tokens: n("cachedReadTokens"),
        }),
        cache_write_tokens: n("cachedWriteTokens"),
    })
}

fn workspace() -> PathBuf {
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

/// One conversation turn through the session in `state`.
pub(crate) fn complete_stream(
    req: &ResponseRequest,
    mut on_event: impl FnMut(StreamEvent),
    cancel: &tokio_util::sync::CancellationToken,
    state: &Mutex<AgyState>,
    mode: Option<crate::agent::PermissionMode>,
) -> Result<ApiResponse> {
    let mut state = state.lock().unwrap_or_else(|e| e.into_inner());
    let cwd = workspace();
    if state
        .conn
        .as_mut()
        .is_some_and(|c| c.cwd != cwd || c.child_exited())
    {
        state.conn = None;
    }
    if state.conn.is_none() {
        state.conn = Some(Conn::open(&cwd, cancel)?);
        state.items_sent = 0;
    }
    let items = req.input.as_array().cloned().unwrap_or_default();
    let text = prompt_text(&items, state.items_sent);
    let effort = req.reasoning.as_ref().and_then(|r| r.effort.as_deref());
    let result = {
        let conn = state.conn.as_mut().expect("opened above");
        conn.apply_route(&req.model, effort, cancel)?;
        conn.apply_mode(mode, cancel)?;
        let mut turn = Turn {
            on_event: &mut on_event,
            text: String::new(),
            announced: Default::default(),
            refuse_all: false,
        };
        let params = json!({
            "sessionId": conn.session_id,
            "prompt": [{ "type": "text", "text": text }]
        });
        let outcome = conn.call(
            "session/prompt",
            params,
            Duration::from_secs(900),
            cancel,
            &mut turn,
        );
        outcome.map(|result| (result, turn.text))
    };
    let (result, text) = match result {
        Ok(ok) => ok,
        Err(e) => {
            // A broken or cancelled exchange leaves agy's session in an
            // unknown state; the next turn starts a fresh one with a replay.
            if !matches!(e, NurError::Interrupted) {
                state.conn = None;
            }
            return Err(e);
        }
    };
    state.items_sent = items.len();
    let response = super::cursor_cli::response_from_agent_cli_text(
        "antigravity",
        &req.model,
        &text,
        false,
        usage_from(&result),
    );
    on_event(StreamEvent::Completed(response.clone()));
    Ok(response)
}

/// A side call (compaction, memory, titles): its own short-lived session,
/// every tool refused, the process closed afterwards.
pub(crate) fn complete(
    req: &ResponseRequest,
    cancel: &tokio_util::sync::CancellationToken,
) -> Result<ApiResponse> {
    let mut conn = Conn::open(&workspace(), cancel)?;
    let items = req.input.as_array().cloned().unwrap_or_default();
    let mut text = prompt_text(&items, 0);
    if let Some(instructions) = req.instructions.as_deref().filter(|s| !s.trim().is_empty()) {
        text = format!("{instructions}\n\n---\n\n{text}");
    }
    let effort = req.reasoning.as_ref().and_then(|r| r.effort.as_deref());
    conn.apply_route(&req.model, effort, cancel)?;
    let mut sink = |_: StreamEvent| {};
    let mut turn = Turn::quiet(&mut sink);
    let params = json!({
        "sessionId": conn.session_id,
        "prompt": [{ "type": "text", "text": text }]
    });
    let result = conn.call(
        "session/prompt",
        params,
        Duration::from_secs(600),
        cancel,
        &mut turn,
    )?;
    Ok(super::cursor_cli::response_from_agent_cli_text(
        "antigravity",
        &req.model,
        &turn.text,
        false,
        usage_from(&result),
    ))
}

/// Models agy offers this account, as nur ids.
pub fn list_models() -> Result<Vec<String>> {
    let cancel = tokio_util::sync::CancellationToken::new();
    let conn = Conn::open(&workspace(), &cancel)?;
    let models = conn.option_values("model");
    if models.is_empty() {
        return Err(NurError::Other("agy acp offered no models".into()));
    }
    Ok(models)
}

impl Conn {
    fn child_exited(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(Some(_)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opts() -> Vec<Value> {
        vec![
            json!({"optionId": "a1", "kind": "allow_once"}),
            json!({"optionId": "a2", "kind": "allow_always"}),
            json!({"optionId": "r1", "kind": "reject_once"}),
        ]
    }

    /// Failure modes: allowing when nur refused, an always-grant agy would
    /// remember beyond this call, answering with an option agy never offered.
    #[test]
    fn permission_answers_pick_the_once_option_of_the_right_kind() {
        assert_eq!(
            permission_outcome(&opts(), true)["outcome"]["optionId"],
            "a1"
        );
        assert_eq!(
            permission_outcome(&opts(), false)["outcome"]["optionId"],
            "r1"
        );
        let only_allow = vec![json!({"optionId": "a1", "kind": "allow_once"})];
        assert_eq!(
            permission_outcome(&only_allow, false)["outcome"]["outcome"],
            "cancelled"
        );
    }

    /// Failure modes: a tiered legacy id that matches nothing, the tier lost,
    /// a different model silently substituted.
    #[test]
    fn model_ids_map_onto_offered_values() {
        let offered = vec!["gemini-4-hydrogen".to_string()];
        assert_eq!(
            match_model("gemini-4-hydrogen", &offered),
            Some(("gemini-4-hydrogen".into(), None))
        );
        assert_eq!(
            match_model("models/gemini-4-hydrogen-xhigh", &offered),
            Some(("gemini-4-hydrogen".into(), Some("xhigh".into())))
        );
        assert_eq!(match_model("gemini-3.8-flash", &offered), None);
    }

    /// Failure modes: the whole history re-sent every turn (agy keeps its
    /// own), a fresh session losing earlier turns, nur's assistant text sent
    /// back as if the user wrote it.
    #[test]
    fn prompts_send_new_user_text_or_replay_a_fresh_session() {
        let msg =
            |role: &str, text: &str| json!({"type": "message", "role": role, "content": text});
        let items = vec![
            msg("user", "first"),
            msg("assistant", "answer"),
            msg("user", "second"),
        ];
        assert_eq!(prompt_text(&items[..1], 0), "first");
        // nur's own turn-state note never reaches agy.
        let noted = vec![
            msg("user", "first"),
            msg("user", "[nur turn state]\nPermission mode: AUTO"),
        ];
        assert_eq!(prompt_text(&noted, 0), "first");
        assert_eq!(prompt_text(&items, 2), "second");
        let replay = prompt_text(&items, 0);
        assert!(replay.contains("User:\nfirst") && replay.contains("Assistant:\nanswer"));
        assert!(replay.ends_with("second"));
    }
}
