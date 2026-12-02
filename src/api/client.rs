use super::types::{ApiResponse, ResponseAccounting, ResponseRequest};
use crate::error::{NurError, Result};
use crate::providers::ApiStyle;
use futures_util::StreamExt;
use reqwest::Client;
use reqwest::RequestBuilder;

/// Meta's Model API is the only backend that accepts inline `input_video`
/// content parts on the Responses API. Every other Responses provider (OpenAI
/// `sol`/`gpt-*`, and the OpenAI-compatible gateways) rejects the whole request
/// with `400 Invalid value: 'input_video'`. That poisons not just the turn that
/// attached the clip but every later turn, because the video part lives on in
/// the replayed history.
///
/// Rewrite any `input_video` part into a plain `input_text` placeholder for
/// non-Meta providers, so a clip attached under Meta (or before a `/login`
/// switch) never 400s a later OpenAI/sol turn. The model still learns a video
/// was attached and can fall back to `extract_frames`.
fn sanitize_media_for_provider(input: &mut serde_json::Value, provider_id: &str) {
    if provider_id == "meta" {
        return;
    }
    let items = match input.as_array_mut() {
        Some(items) => items,
        None => return,
    };
    for item in items {
        let Some(parts) = item.get_mut("content").and_then(|c| c.as_array_mut()) else {
            continue;
        };
        for part in parts {
            if part.get("type").and_then(|t| t.as_str()) == Some("input_video") {
                *part = serde_json::json!({
                    "type": "input_text",
                    "text": "[video attachment omitted — this backend cannot accept inline \
                             video; run extract_frames on it and look at the JPEG stills]",
                });
            }
        }
    }
}

fn effective_base_url(base_url: &str, provider_id: &str, is_oauth: bool) -> String {
    if is_oauth {
        if let Some(fixed) = crate::providers::oauth_base_url(provider_id) {
            return fixed.to_string();
        }
    }
    base_url.trim_end_matches('/').to_string()
}

/// Exact Chat Completions endpoint for providers whose response schema is
/// OpenAI-compatible but whose path is not `/chat/completions`.
fn chat_completions_url(base_url: &str, provider_id: &str) -> String {
    let base = base_url.trim_end_matches('/');
    if provider_id == "writer" {
        // Writer Palmyra's first-party chat endpoint is POST /v1/chat.
        format!("{base}/chat")
    } else {
        format!("{base}/chat/completions")
    }
}

/// OpenCode documents a model-specific protocol surface rather than one
/// universal OpenAI-compatible endpoint: GPT models use `/responses`, Claude
/// models use `/messages`, and the remaining compatible families use
/// `/chat/completions`. Keep this routing at the wire boundary so selecting a
/// different Zen/Go model cannot silently send the wrong request schema.
fn opencode_style_for_model(model: &str) -> ApiStyle {
    let model = model
        .strip_prefix("opencode-go/")
        .unwrap_or(model)
        .to_ascii_lowercase();
    if model.starts_with("claude-")
        || model.starts_with("qwen3.7-")
        || model.starts_with("qwen3.6-")
        || model.starts_with("qwen3.5-")
    {
        ApiStyle::AnthropicMessages
    } else if model.starts_with("gpt-")
        || model.starts_with("grok-")
        || matches!(model.as_str(), "o1" | "o3" | "o3-mini" | "o4-mini")
    {
        ApiStyle::Responses
    } else {
        ApiStyle::ChatCompletions
    }
}

fn is_opencode_gemini_model(provider_id: &str, model: &str) -> bool {
    provider_id == "opencode"
        && model
            .strip_prefix("opencode-go/")
            .unwrap_or(model)
            .to_ascii_lowercase()
            .starts_with("gemini-")
}

/// Command Code serves open/frontier models as Chat Completions at
/// `/provider/v1/chat/completions` and Claude as the Anthropic Messages shape
/// at `/provider/v1/messages` — it 400s any Claude model sent to
/// /chat/completions ("Send a Claude model to /chat/completions and you get a
/// 400 pointing you to /messages"). Keep the split at the wire boundary so
/// picking a Claude id from the live /models list cannot send the wrong
/// schema. `contains` (not prefix) so both the bare (`claude-sonnet-4-6`) and
/// vendor-namespaced (`anthropic/claude-…`) spellings route correctly.
fn commandcode_style_for_model(model: &str) -> ApiStyle {
    if model.to_ascii_lowercase().contains("claude") {
        ApiStyle::AnthropicMessages
    } else {
        ApiStyle::ChatCompletions
    }
}

/// GitHub Copilot serves its GPT-5 and later models (and `mai-code-1.1`) on
/// `/responses` only; its `/models` lists them with no `/chat/completions`
/// endpoint, and Chat Completions answers "The requested model is not
/// supported". Claude, Gemini, Kimi and the GPT-4 line stay on Chat
/// Completions, which every one of them lists (observed 2026-10-29).
fn copilot_style_for_model(model: &str) -> ApiStyle {
    let m = model.trim().to_ascii_lowercase();
    let gpt_major = m
        .strip_prefix("gpt-")
        .and_then(|rest| rest.split(['.', '-']).next())
        .and_then(|major| major.parse::<u32>().ok());
    if gpt_major.is_some_and(|major| major >= 5)
        || m.starts_with("mai-code-1.1")
        || ["o1", "o3", "o4"]
            .iter()
            .any(|family| m == *family || m.starts_with(&format!("{family}-")))
    {
        ApiStyle::Responses
    } else {
        ApiStyle::ChatCompletions
    }
}

/// Rough JWT shape check (`eyJ…`.`…`.`…`) used only to decide whether a Grok
/// bearer should carry the CLI-proxy fingerprint headers.
fn looks_like_jwt_bearer(token: &str) -> bool {
    let t = token.trim();
    if !t.starts_with("eyJ") {
        return false;
    }
    let mut parts = t.split('.');
    matches!(
        (parts.next(), parts.next(), parts.next(), parts.next()),
        (Some(h), Some(p), Some(s), None) if !h.is_empty() && !p.is_empty() && !s.is_empty()
    )
}

/// Provider endpoints that have told us they cannot accept images.
///
/// Learned at runtime from the first rejected request and remembered for the
/// process, so a session carrying an old screenshot keeps working after the
/// user switches to a text-only local model instead of failing every turn.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct EndpointKey {
    provider_id: String,
    base_url: String,
    model: String,
}

fn text_only_endpoints() -> &'static std::sync::Mutex<std::collections::HashSet<EndpointKey>> {
    static SEEN: std::sync::OnceLock<std::sync::Mutex<std::collections::HashSet<EndpointKey>>> =
        std::sync::OnceLock::new();
    SEEN.get_or_init(Default::default)
}

fn endpoints_without_output_limit(
) -> &'static std::sync::Mutex<std::collections::HashSet<EndpointKey>> {
    static SEEN: std::sync::OnceLock<std::sync::Mutex<std::collections::HashSet<EndpointKey>>> =
        std::sync::OnceLock::new();
    SEEN.get_or_init(Default::default)
}

fn endpoint_key(provider_id: &str, base_url: &str, model: &str) -> EndpointKey {
    EndpointKey {
        provider_id: provider_id.to_string(),
        base_url: base_url.trim_end_matches('/').to_string(),
        model: model.to_string(),
    }
}

/// Has this endpoint already refused images this process?
pub fn endpoint_is_text_only(provider_id: &str, base_url: &str, model: &str) -> bool {
    text_only_endpoints()
        .lock()
        .map(|s| s.contains(&endpoint_key(provider_id, base_url, model)))
        .unwrap_or(false)
}

fn mark_text_only(provider_id: &str, base_url: &str, model: &str) {
    if let Ok(mut s) = text_only_endpoints().lock() {
        s.insert(endpoint_key(provider_id, base_url, model));
    }
    tracing::warn!(
        provider = provider_id,
        endpoint = base_url,
        model,
        "endpoint has no vision support - replaying attachments as text placeholders"
    );
}

fn mark_output_limit_unsupported(provider_id: &str, base_url: &str, model: &str) {
    if let Ok(mut seen) = endpoints_without_output_limit().lock() {
        seen.insert(endpoint_key(provider_id, base_url, model));
    }
    tracing::warn!(
        provider = provider_id,
        endpoint = base_url,
        model,
        "endpoint rejected its output-limit parameter - using its provider default"
    );
}

fn rejects_output_limit_parameter(message: &str) -> bool {
    let message = message.to_ascii_lowercase();
    [
        "max_output_tokens",
        "max_completion_tokens",
        "maxoutputtokens",
        "max_tokens",
    ]
    .iter()
    .any(|field| message.contains(field))
        && [
            "unsupported",
            "not supported",
            "unknown parameter",
            "unknown field",
            "unrecognized",
            "not permitted",
        ]
        .iter()
        .any(|needle| message.contains(needle))
}

/// A Responses server refusing replayed encrypted reasoning: made on another
/// account or org ("could not be verified"), or referenced by an id it never
/// stored. Origin tags keep most of these off the wire; this catches the rest
/// (history from before tagging, a rotated key on another org).
fn rejects_replayed_reasoning(message: &str) -> bool {
    let message = message.to_ascii_lowercase();
    message.contains("encrypted_content")
        || message.contains("encrypted content")
        || (message.contains("item with id 'rs_") && message.contains("not found"))
}

/// Drop every `reasoning` item from a Responses `input`; whether any was there.
fn strip_reasoning_items(input: &mut serde_json::Value) -> bool {
    let Some(items) = input.as_array_mut() else {
        return false;
    };
    let before = items.len();
    items.retain(|item| item.get("type").and_then(|t| t.as_str()) != Some("reasoning"));
    items.len() != before
}

fn body_has_output_limit(body: &serde_json::Value) -> bool {
    body.get("max_output_tokens").is_some()
        || body.get("max_completion_tokens").is_some()
        || body.get("max_tokens").is_some()
        || body.pointer("/generationConfig/maxOutputTokens").is_some()
}

fn remove_optional_output_limit(body: &mut serde_json::Value) {
    if let Some(object) = body.as_object_mut() {
        object.remove("max_output_tokens");
        object.remove("max_completion_tokens");
        object.remove("max_tokens");
    }
    if let Some(generation_config) = body
        .get_mut("generationConfig")
        .and_then(serde_json::Value::as_object_mut)
    {
        generation_config.remove("maxOutputTokens");
    }
}

/// Does this body carry any reasoning-effort field on the Chat Completions
/// shape (`reasoning_effort`, `reasoning.effort`, or Kimi's `thinking`)?
fn body_has_chat_effort(body: &serde_json::Value) -> bool {
    body.get("reasoning_effort").is_some()
        || body.pointer("/reasoning/effort").is_some()
        || body.get("thinking").is_some()
}

/// Strip every Chat Completions effort field for the once-only retry after a
/// 400 that names the effort value (aggregators route by model id and the
/// model behind it is not known in advance). Never downgrades silently — the
/// caller records which value was dropped.
fn remove_chat_effort(body: &mut serde_json::Value) {
    if let Some(object) = body.as_object_mut() {
        object.remove("reasoning_effort");
        object.remove("thinking");
        if let Some(reasoning) = object.get_mut("reasoning") {
            if let Some(obj) = reasoning.as_object_mut() {
                obj.remove("effort");
                if obj.is_empty() {
                    object.remove("reasoning");
                }
            } else {
                object.remove("reasoning");
            }
        }
    }
}

/// True when a 400 names the effort parameter: the route rejected the value,
/// not the request. Matched narrowly so unrelated 400s fail fast as before.
fn rejects_effort_parameter(message: &str) -> bool {
    let message = message.to_ascii_lowercase();
    [
        "reasoning_effort",
        "reasoning.effort",
        "reasoning effort",
        "thinkinglevel",
        "thinking_config",
        "thinkingconfig",
        "thinking",
        "effort",
    ]
    .iter()
    .any(|field| message.contains(field))
        && [
            "unsupported",
            "not supported",
            "unknown parameter",
            "unknown field",
            "unrecognized",
            "not permitted",
            "invalid",
            "not allowed",
        ]
        .iter()
        .any(|needle| message.contains(needle))
}

fn oauth_blocking<T: Send>(operation: impl FnOnce() -> T + Send) -> T {
    match tokio::runtime::Handle::try_current() {
        Ok(handle) if handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread => {
            tokio::task::block_in_place(operation)
        }
        Ok(_) => std::thread::scope(|scope| {
            scope
                .spawn(operation)
                .join()
                .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
        }),
        Err(_) => operation(),
    }
}

#[derive(Clone)]
pub struct ApiClient {
    http: Client,
    base_url: String,
    api_key: String,
    provider_id: String,
    oauth: Option<crate::auth::OAuthRequestContext>,
    refresh_oauth: bool,
    /// Extra API keys to rotate through when the one in use is rate-limited,
    /// out of quota or refused (see [`super::key_pool`]). Shared by clones, so
    /// a blocked key stays blocked for the routed and subagent copies too.
    key_pool: Option<std::sync::Arc<super::key_pool::KeyPool>>,
    /// Wire format for this client (Responses / Chat Completions / Anthropic Messages).
    style: ApiStyle,
    /// Cursor CLI chat chain (`--resume` session id + items already sent).
    ///
    /// The client persists across rounds and turns for one runner - the TUI's
    /// main conversation; each subagent gets its own client - so the chat id
    /// scopes correctly. `/model` or `/provider` rebuilds the client, which
    /// resets the chain, and the next round full-flattens fresh.
    cursor_chat: std::sync::Arc<std::sync::Mutex<super::cursor_cli::CursorChatState>>,
    /// The `agy acp` process and ACP session behind this conversation, for
    /// Antigravity (see [`super::agy_acp`]). Same lifetime as `cursor_chat`.
    agy: std::sync::Arc<std::sync::Mutex<super::agy_acp::AgyState>>,
    /// The session's permission mode, for an agent CLI that has modes of its
    /// own (agy's plan / accept-edits); set by the agent loop per request.
    permission_mode: Option<crate::agent::SharedMode>,
    /// Stable per-conversation id, sent as whichever affinity header the route
    /// understands (`x-opencode-session`, Codex `session_id`, Fireworks
    /// `x-session-affinity`). Backends shard prompt caches per session, so an
    /// id that changes on a model switch, a resume or a failover lands the next
    /// request on a different backend and re-reads the whole prefix. It is
    /// derived from the nur session id for exactly that reason, and falls back
    /// to a random id when there is no session (one-shot CLI calls).
    ///
    /// Arc so `routed_for_model` clones keep the same id within a conversation;
    /// each subagent client gets its own (they are separate conversations).
    session_affinity: std::sync::Arc<String>,
}

/// Incremental events surfaced while a response streams in.
#[derive(Debug)]
#[allow(clippy::large_enum_variant)] // events stay allocation-free on the streaming hot path
pub enum StreamEvent {
    /// Assistant output text delta.
    TextDelta(String),
    /// Reasoning summary text delta (model "thinking" summary).
    ReasoningDelta(String),
    /// Terminal event carrying the full final response object.
    Completed(ApiResponse),
    /// An agent CLI that runs its own tools (Antigravity) asks before one
    /// that writes or runs. The handler answers through `respond`; dropping
    /// it unanswered means no.
    ApprovalRequest {
        name: String,
        args: String,
        respond: std::sync::mpsc::Sender<bool>,
    },
}

/// The id every affinity header carries. Prefer the nur session id so the id
/// survives a `/model` switch, a `/resume` and a failover - all three rebuild
/// the client, and a fresh random id there would send the next request to a
/// backend that has never seen the prefix.
pub(crate) fn session_affinity_id() -> String {
    affinity_from(std::env::var("NUR_SESSION_ID").ok().as_deref())
}

/// The `[protocols]` override for this request, read from the config file
/// once per process. The client has no `Config` in hand (subagents, failover
/// and one-shot CLI calls build it directly), so the raw table is parsed here
/// instead of plumbing the struct through every construction site.
fn configured_protocol_override(
    provider_id: &str,
    model: &str,
) -> Option<crate::providers::ApiStyle> {
    static PROTOCOLS: std::sync::OnceLock<Option<std::collections::HashMap<String, String>>> =
        std::sync::OnceLock::new();
    let table = PROTOCOLS.get_or_init(|| {
        let text = std::fs::read_to_string(crate::config::config_path()).ok()?;
        toml::from_str::<toml::Value>(&text)
            .ok()?
            .get("protocols")?
            .clone()
            .try_into()
            .ok()
    });
    crate::config::protocol_override(table.as_ref()?, provider_id, model)
}

/// Pure half of [`session_affinity_id`], so the fallback is testable without
/// touching the process environment.
fn affinity_from(session_id: Option<&str>) -> String {
    session_id
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| crate::oauth::random_urlsafe(16))
}

/// Env var for the idle window: how long a provider connection may stay
/// silent (no bytes at all) before it is treated as dead and replayed.
pub const IDLE_TIMEOUT_ENV: &str = "NUR_PROVIDER_IDLE_TIMEOUT_SECS";

/// Env var for the opt-in hard cap on one provider request. Unset means no
/// cap: a response that keeps streaming is never cut off by the clock.
pub const TURN_TIMEOUT_ENV: &str = "NUR_PROVIDER_TURN_TIMEOUT_SECS";

fn positive_secs(value: Option<&str>) -> Option<std::time::Duration> {
    value
        .and_then(|value| value.trim().parse::<u64>().ok())
        .filter(|secs| *secs > 0)
        .map(std::time::Duration::from_secs)
}

/// Idle window (default 300s). Resets on every byte, response headers
/// included, so a long answer or a slow prefill that is still sending is
/// never cut off; only a connection that has gone silent is.
pub fn provider_idle_timeout() -> std::time::Duration {
    positive_secs(std::env::var(IDLE_TIMEOUT_ENV).ok().as_deref())
        .unwrap_or(std::time::Duration::from_secs(300))
}

/// The user's explicit cap on one provider request, if they set one.
pub fn provider_turn_cap() -> Option<std::time::Duration> {
    positive_secs(std::env::var(TURN_TIMEOUT_ENV).ok().as_deref())
}

impl ApiClient {
    pub fn new(base_url: impl Into<String>, api_key: impl Into<String>) -> Result<Self> {
        // No total timeout: reqwest's `timeout` is a deadline on the whole
        // response, which cut every answer still streaming at 300s. A silent
        // connection is caught by `read_timeout` (resets per read) and a dead
        // peer by TCP keepalive (reqwest default 15s); both surface as
        // transport errors the agent loop reconnects from.
        //
        // Pooled sockets are dropped after 30s idle. Servers close keep-alive
        // connections on their own clock (Node's default is 5s), and a request
        // written onto a socket the server just closed fails at once with
        // "connection closed before message completed". That raced every
        // request that followed a long tool run.
        let mut http = Client::builder()
            .user_agent(format!("nur-cli/{}", env!("CARGO_PKG_VERSION")))
            .connect_timeout(std::time::Duration::from_secs(30))
            .read_timeout(provider_idle_timeout())
            .pool_idle_timeout(std::time::Duration::from_secs(30));
        if let Some(cap) = provider_turn_cap() {
            http = http.timeout(cap);
        }
        let http = http.build()?;
        Ok(Self {
            http,
            base_url: base_url.into().trim_end_matches('/').to_string(),
            api_key: api_key.into(),
            provider_id: String::new(),
            oauth: None,
            refresh_oauth: false,
            key_pool: None,
            style: ApiStyle::Responses,
            cursor_chat: std::sync::Arc::new(std::sync::Mutex::new(Default::default())),
            agy: std::sync::Arc::new(std::sync::Mutex::new(Default::default())),
            permission_mode: None,
            session_affinity: std::sync::Arc::new(session_affinity_id()),
        })
    }

    /// Build a provider-aware client, preserving OAuth routing and metadata.
    pub fn for_provider(
        base_url: impl Into<String>,
        api_key: impl Into<String>,
        provider_id: impl Into<String>,
    ) -> Result<Self> {
        let api_key = api_key.into();
        let provider_id = provider_id.into();
        let oauth = crate::auth::oauth_request_context(&provider_id, &api_key);
        let requested_base = base_url.into();
        let effective_base = effective_base_url(&requested_base, &provider_id, oauth.is_some());
        let mut client = Self::new(effective_base, api_key)?;
        // API-key routes rotate through the provider's extra keys; an OAuth
        // session is one account and never does.
        if oauth.is_none() && !client.api_key.trim().is_empty() {
            let env_key = crate::providers::by_id(&provider_id)
                .map(|p| p.env_key)
                .unwrap_or_default();
            let mut keys = vec![client.api_key.clone()];
            keys.extend(super::key_pool::env_keys(env_key));
            keys.extend(crate::auth::load_pool_keys(&provider_id));
            client.key_pool = super::key_pool::KeyPool::new(keys, &client.session_affinity)
                .map(std::sync::Arc::new);
        }
        client.provider_id = provider_id;
        client.refresh_oauth = oauth.is_some();
        client.oauth = oauth;
        Ok(client)
    }

    /// Set the wire format from the provider catalog (`ApiStyle`).
    pub fn with_style(mut self, style: ApiStyle) -> Self {
        // Grok Build session tokens target xAI's Responses-based CLI proxy;
        // API-key xAI requests retain the catalog's Chat Completions style.
        if self.provider_id == "xai" && self.oauth.is_some() {
            self.style = ApiStyle::Responses;
            return self;
        }
        // A gcloud sign-in on `google` is a Google access token, which the
        // Gemini API's OpenAI-compatible host refuses. Vertex's
        // OpenAI-compatible endpoint takes it, billed to the user's project.
        // An explicit `[protocols]` Cloud Code choice is left alone.
        if style != ApiStyle::GeminiCloudCode {
            if let Some(project) = self.vertex_project() {
                self.style = ApiStyle::ChatCompletions;
                self.base_url = crate::providers::vertex_openai_base(&project);
                return self;
            }
        }
        // A zhipu OAuth session carries the route its credential was minted
        // for (z.ai Coding Plan vs China bigmodel). The catalog default is the
        // z.ai host; a bigmodel-active session must override it or every
        // request 401s against a host that never saw the token.
        if self.provider_id == "zhipu" {
            if let Some(base) = self
                .oauth
                .as_ref()
                .and_then(|o| o.base_url.as_deref())
                .filter(|b| b.starts_with("https://"))
            {
                self.base_url = base.trim_end_matches('/').to_string();
            }
        }
        self.style = style;
        self
    }

    /// The effort rungs this route accepts for `model`, as sent: empty when it
    /// takes no effort field. Every effort display reads this.
    pub fn effort_levels(&self, model: &str) -> &'static [&'static str] {
        if !self.sends_effort(model) {
            return &[];
        }
        // Vertex documents `reasoning_effort` only up to `high`.
        if crate::providers::is_vertex_openai(&self.base_url) {
            return crate::providers::EFFORT_GEMINI;
        }
        crate::providers::effort_levels(&self.provider_id, model)
    }

    /// The Cloud project a gcloud sign-in on `google` bills to, which picks
    /// the Vertex route: the one saved with the sign-in, else
    /// `GOOGLE_CLOUD_PROJECT`.
    fn vertex_project(&self) -> Option<String> {
        if !matches!(self.provider_id.as_str(), "google" | "google-oauth") {
            return None;
        }
        self.oauth
            .as_ref()?
            .project_id
            .clone()
            .filter(|p| !p.trim().is_empty())
            .or_else(crate::providers::explicit_google_cloud_project_from_env)
    }

    /// A gcloud sign-in on `google` with no Cloud project to bill. Older
    /// builds sent it to Cloud Code's internal API, which Google does not
    /// allow third-party tools to call, and the Gemini API host refuses the
    /// token, so stop with what does work.
    fn gemini_oauth_unsupported(&self) -> Option<NurError> {
        let google = matches!(self.provider_id.as_str(), "google" | "google-oauth");
        let unrouted = google
            && self.oauth.is_some()
            && self.style != ApiStyle::GeminiCloudCode
            && !crate::providers::is_vertex_openai(&self.base_url);
        unrouted.then(|| {
            NurError::Config(
                "a gcloud sign-in reaches Gemini through Vertex AI, which needs a Cloud \
                 project: run `gcloud config set project PROJECT_ID` (or set \
                 GOOGLE_CLOUD_PROJECT) and sign in again. Or use an API key from \
                 https://aistudio.google.com/apikey, or your Google AI plan through the \
                 antigravity provider (Google's agy CLI)."
                    .into(),
            )
        })
    }

    /// Should the Anthropic Messages body present first-party Claude Code
    /// identity (system block + OAuth betas)? True only for Anthropic's own
    /// OAuth sessions. Command Code's `/messages` is a *gateway* route — its
    /// bearer key identifies a Studio account, and injecting Claude Code
    /// identity into the system prompt there would corrupt the prompt.
    fn anthropic_body_is_claude_oauth(&self) -> bool {
        if self.provider_id == "commandcode" {
            return false;
        }
        self.oauth.is_some() || super::anthropic::is_oauth_token(&self.api_key)
    }

    /// Messages body for this route. `output_config.effort` goes to Anthropic
    /// itself only: the gateways that also serve Claude over this protocol
    /// (OpenCode Zen, Command Code) are not documented to accept it.
    fn anthropic_body(
        &self,
        req: &ResponseRequest,
        stream: bool,
        oauth: bool,
    ) -> serde_json::Value {
        let mut body = super::anthropic::build_body_with_oauth(req, stream, oauth);
        if self.provider_id != "anthropic" {
            if let Some(fields) = body.as_object_mut() {
                fields.remove("output_config");
            }
        }
        body
    }

    /// Does a request for `model` on this route carry a reasoning-effort field?
    /// Responses sends `reasoning.effort` and Anthropic's own API sends
    /// `output_config.effort` (see `anthropic_body`); Chat Completions routes
    /// carry their native field via `apply_chat_effort` where the route has
    /// a rung table (see `supports_effort`). Gemini Cloud Code carries
    /// `thinkingConfig.thinkingLevel` on the same rung table.
    pub fn sends_effort(&self, model: &str) -> bool {
        match self.routed_for_model(model).style {
            ApiStyle::Responses => true,
            ApiStyle::AnthropicMessages => self.provider_id == "anthropic",
            ApiStyle::ChatCompletions | ApiStyle::GeminiCloudCode => {
                crate::providers::supports_effort(&self.provider_id, model)
            }
        }
    }

    fn is_retryable_status(status: u16) -> bool {
        matches!(status, 429 | 500 | 502 | 503 | 504)
    }

    /// With a spare key free, a rate limit or overload is answered by the
    /// next key, not by retrying the one that drew it: the error goes back to
    /// the agent loop at once, which rotates and replays (`rotate_key_after`).
    fn defer_to_key_rotation(&self, status: u16) -> bool {
        matches!(status, 429 | 503 | 529)
            && self.key_pool.as_ref().is_some_and(|pool| pool.has_spare())
    }

    /// Only send an idempotency key to routes which document support for it.
    /// Reusing this key across a connection/status retry lets the provider
    /// de-duplicate an ambiguous POST without imposing an unknown header on
    /// every OpenAI-compatible server.
    fn idempotency_key(&self) -> Option<String> {
        matches!(
            self.provider_id.as_str(),
            "openai" | "openai-cc" | "openrouter"
        )
        .then(|| format!("nur-{}", uuid_simple()))
    }

    fn with_idempotency(&self, request: RequestBuilder, key: Option<&str>) -> RequestBuilder {
        match key {
            Some(key) => request.header("Idempotency-Key", key),
            None => request,
        }
    }

    fn attach_openrouter_accounting(
        &self,
        mut response: ApiResponse,
        raw: &serde_json::Value,
    ) -> ApiResponse {
        if self.provider_id != "openrouter" {
            return response;
        }
        let native_cost_usd = super::chat::native_cost(raw);
        let upstream_provider = super::chat::upstream_provider(raw);
        if native_cost_usd.is_some() || upstream_provider.is_some() {
            response.accounting = Some(ResponseAccounting {
                estimated_usage: crate::usage::TokenUsage::default(),
                native_cost_usd,
                upstream_provider,
            });
        }
        response
    }

    #[allow(clippy::too_many_arguments)] // mirrors the durable transport-attempt schema
    fn record_attempt(
        &self,
        req: &ResponseRequest,
        attempt_id: &str,
        attempt: u32,
        outcome: &str,
        status: Option<u16>,
        reason: Option<&str>,
        response_id: Option<&str>,
    ) {
        crate::usage::record_transport_attempt(
            attempt_id,
            req.prompt_cache_key.as_deref(),
            &self.provider_id,
            &req.model,
            attempt,
            outcome,
            super::types::estimate_request_input_tokens(req),
            response_id,
            status,
            reason,
        );
    }

    /// For local providers, `local-model` is a 400 on real servers. Group C
    /// proved `POST {"model":"local-model"}` → 400 on a live llama.cpp instance
    /// while a real id from `GET /v1/models` → 200. Lazily resolve by hitting
    /// `/models` first; on failure keep the original so the error is still
    /// surfaced. Parsing is shared via `crate::api::local` so sync/async paths
    /// don't duplicate `/models` logic.
    pub async fn resolve_local_model(&self, model: &str) -> String {
        if !crate::api::local::is_placeholder(model) {
            return model.to_string();
        }
        if !crate::api::local::is_local_provider_id(&self.provider_id) {
            // Also allow localhost base_urls even when provider_id is custom
            let is_localhost = self.base_url.contains("localhost")
                || self.base_url.contains("127.0.0.1")
                || self.base_url.contains("::1");
            if !is_localhost {
                return model.to_string();
            }
        }
        let url = format!("{}/models", self.base_url.trim_end_matches('/'));
        // Local servers are expected to answer quickly; keep it short.
        let req = self
            .http
            .get(&url)
            .timeout(std::time::Duration::from_secs(5));
        // Apply auth if any — most local servers allow empty bearer.
        let req = if self.api_key.trim().is_empty() {
            req
        } else {
            self.auth_headers(req)
        };
        let res = match req.send().await {
            Ok(r) => r,
            Err(_) => return model.to_string(),
        };
        if !res.status().is_success() {
            return model.to_string();
        }
        let body = match res.text().await {
            Ok(b) => b,
            Err(_) => return model.to_string(),
        };
        if let Some(first) = crate::api::local::parse_first_id(&body) {
            tracing::info!(
                provider = %self.provider_id,
                placeholder = %model,
                resolved = %first,
                "resolved local placeholder model via /models"
            );
            return first;
        }
        model.to_string()
    }

    /// Live model ids available to this exact credential and effective route.
    /// Used by the agent loop only to heal a catalog default that a provider
    /// retired after this Nur build. User-selected exact ids still fail closed.
    pub async fn live_model_ids(&self) -> std::result::Result<Vec<String>, String> {
        if self.uses_cursor_cli() {
            return tokio::task::spawn_blocking(super::cursor_cli::list_models)
                .await
                .map_err(|error| format!("model discovery task failed: {error}"))?
                .map_err(|e| e.to_string());
        }
        if self.uses_agy_acp() {
            return tokio::task::spawn_blocking(super::agy_acp::list_models)
                .await
                .map_err(|error| format!("model discovery task failed: {error}"))?
                .map_err(|e| e.to_string());
        }
        if self.uses_droid_cli() {
            return tokio::task::spawn_blocking(super::droid_cli::list_models)
                .await
                .map_err(|error| format!("model discovery task failed: {error}"))?
                .map_err(|e| e.to_string());
        }
        let base_url = self.base_url.clone();
        let api_key = self.api_key_for_request();
        let provider_id = self.provider_id.clone();
        tokio::task::spawn_blocking(move || {
            super::models::fetch_model_ids(&base_url, &api_key, Some(&provider_id))
        })
        .await
        .map_err(|error| format!("model discovery task failed: {error}"))?
    }

    /// Cursor catalog endpoint is Agent RPC; chat goes through `cursor-agent`.
    pub(crate) fn uses_cursor_cli(&self) -> bool {
        self.provider_id == "cursor"
            && (super::cursor_cli::is_cli_session_token(&self.api_key)
                || crate::providers::cursor_endpoint_is_agent_rpc(&self.base_url))
    }

    /// Factory has no HTTP chat endpoint; every request runs `droid exec`.
    pub(crate) fn uses_droid_cli(&self) -> bool {
        self.provider_id == "factory"
    }

    /// Any provider served by a local agent CLI rather than HTTP. These must
    /// always take the streaming path so the cancel token reaches the child.
    pub(crate) fn uses_agent_cli(&self) -> bool {
        self.uses_cursor_cli() || self.uses_droid_cli() || self.uses_agy_acp()
    }

    /// This client with the session's permission mode attached, for agent CLIs
    /// that mirror it in modes of their own. Clones share the agy session.
    pub(crate) fn with_permission_mode(&self, mode: crate::agent::SharedMode) -> Self {
        let mut client = self.clone();
        client.permission_mode = Some(mode);
        client
    }

    /// Antigravity runs through Google's `agy acp`, never Cloud Code directly
    /// (see [`super::agy_acp`]).
    pub(crate) fn uses_agy_acp(&self) -> bool {
        self.provider_id == "antigravity"
    }

    /// Whether this request should persist/resume the Cursor CLI chat chain.
    ///
    /// The same `ApiClient` also serves auxiliary one-shots (compaction, native
    /// memory extract, fusion, gepa). Those must not overwrite the conversation
    /// `--resume` session id. Conversation traffic always streams (or sets
    /// `stream: true`, as the live resume test does). Aux callers set
    /// `stream: false` and use `create_response`.
    fn cursor_chat_chain(
        chat: &std::sync::Arc<std::sync::Mutex<super::cursor_cli::CursorChatState>>,
        req: &ResponseRequest,
        streaming: bool,
    ) -> Option<std::sync::Arc<std::sync::Mutex<super::cursor_cli::CursorChatState>>> {
        if streaming || req.stream == Some(true) {
            Some(std::sync::Arc::clone(chat))
        } else {
            None
        }
    }

    /// Test-only view of the Cursor chat chain (resume session id + items
    /// already sent) for the live resume round-trip test.
    #[cfg(test)]
    pub(crate) fn cursor_chat_for_test(
        &self,
    ) -> &std::sync::Arc<std::sync::Mutex<super::cursor_cli::CursorChatState>> {
        &self.cursor_chat
    }

    /// ChatGPT/Codex OAuth's Responses endpoint requires `stream: true` and
    /// rejects native subagent requests that send `stream: false` with HTTP 400.
    /// API-key OpenAI remains configurable; only the OAuth Responses route is
    /// forced to stream.
    pub(crate) fn requires_streaming_responses(&self) -> bool {
        self.oauth.is_some()
            && matches!(self.provider_id.as_str(), "openai" | "openai-cc")
            && self.style == ApiStyle::Responses
    }

    pub(crate) fn uses_oauth_session(&self) -> bool {
        self.oauth.is_some()
    }

    /// Whether this exact credential-backed route accepts an output ceiling.
    ///
    /// The public OpenAI Responses API supports `max_output_tokens`, but the
    /// ChatGPT/Codex OAuth inference surface does not. Learned compatibility
    /// failures are also retained for the process so later turns do not repeat
    /// a validation request against a stricter Responses-compatible endpoint.
    pub(crate) fn supports_output_limit(&self, model: &str) -> bool {
        if self.style == ApiStyle::GeminiCloudCode {
            return false;
        }
        if self.style == ApiStyle::Responses && self.provider_id == "openai" && self.oauth.is_some()
        {
            return false;
        }
        endpoints_without_output_limit()
            .lock()
            .map(|seen| !seen.contains(&endpoint_key(&self.provider_id, &self.base_url, model)))
            .unwrap_or(true)
    }

    fn request_for_route<'a>(
        &self,
        req: &'a ResponseRequest,
    ) -> std::borrow::Cow<'a, ResponseRequest> {
        let mut model = req.model.clone();
        if self.provider_id == "opencode" {
            model = crate::providers::normalize_opencode_selection(&req.model).0;
        }
        let drop_limit = req.max_output_tokens.is_some() && !self.supports_output_limit(&model);
        if model == req.model && !drop_limit {
            return std::borrow::Cow::Borrowed(req);
        }
        let mut wire = req.clone();
        wire.model = model;
        if drop_limit {
            wire.max_output_tokens = None;
        }
        std::borrow::Cow::Owned(wire)
    }

    fn response_request_for_wire(&self, req: &ResponseRequest) -> ResponseRequest {
        let mut wire = req.clone();
        if self.requires_streaming_responses() {
            // Central enforcement covers background Responses calls too
            // (compaction, memory extraction), not only AgentRunner's main loop.
            wire.stream = Some(true);
        }
        if !self.supports_output_limit(&wire.model) {
            wire.max_output_tokens = None;
        }
        sanitize_media_for_provider(&mut wire.input, &self.provider_id);
        // One shaper per Responses dialect: each rebuilds every history item,
        // so a field another protocol keeps can never reach this wire.
        if self.is_perplexity_route() {
            super::perplexity::shape_request(&mut wire);
        } else {
            let origin = self.reasoning_origin();
            super::responses_wire::shape_input(
                &mut wire.input,
                &super::responses_wire::Route::new(&origin, &self.provider_id, &self.base_url),
            );
        }
        wire
    }

    /// Perplexity's Agent API, under its catalog id or a custom provider
    /// pointed at its host.
    fn is_perplexity_route(&self) -> bool {
        self.provider_id == "perplexity" || self.base_url.contains("api.perplexity.ai")
    }

    /// Is this client pointed at an OpenCode gateway (Zen or Go)?
    ///
    /// Only that route opts into the message-based retries below: OpenCode
    /// reports a failing *upstream* provider as a client error
    /// (`400 {"error":{"message":"Error from provider (Console Go): Upstream
    /// request failed"}}`) even though the request itself was valid. Every
    /// other provider keeps plain status-based retries — a 400 there is a real
    /// bad request and retrying it just burns the turn.
    fn is_opencode_route(&self) -> bool {
        self.provider_id == "opencode" || self.base_url.contains("opencode.ai")
    }

    fn routed_for_model(&self, model: &str) -> Self {
        let mut routed = self.clone();
        if self.provider_id == "opencode" {
            routed.style = opencode_style_for_model(model);
            let (_, base) = crate::providers::opencode_request_route(model, &self.base_url);
            routed.base_url = base.trim_end_matches('/').to_string();
            if is_opencode_gemini_model(&self.provider_id, model)
                && crate::providers::opencode_host_split_applies(&self.base_url)
            {
                routed.base_url = if crate::providers::is_opencode_go_base(&routed.base_url) {
                    crate::providers::OPENCODE_GO_GOOGLE_BASE_URL
                } else {
                    crate::providers::OPENCODE_ZEN_GOOGLE_BASE_URL
                }
                .to_string();
            }
            // Go takes API keys only. Signed in to the Console (which covers
            // Zen), an OPENCODE_API_KEY in the environment carries Go.
            if routed.oauth.is_some() && crate::providers::is_opencode_go_base(&routed.base_url) {
                if let Some(key) = std::env::var("OPENCODE_API_KEY")
                    .ok()
                    .map(|k| k.trim().to_string())
                    .filter(|k| !k.is_empty())
                {
                    routed.api_key = key;
                    routed.oauth = None;
                    routed.refresh_oauth = false;
                }
            }
        }
        if self.provider_id == "commandcode" {
            // Same host for every model — only the request shape flips.
            routed.style = commandcode_style_for_model(model);
        }
        if crate::providers::is_copilot_route(&self.provider_id) {
            routed.style = copilot_style_for_model(model);
        }
        // A `[protocols]` entry settles the wire format when the family table
        // guesses wrong ("400 Model does not support this protocol"); it works
        // for every provider, including a custom id pointed at a gateway.
        if let Some(style) = configured_protocol_override(&self.provider_id, model) {
            routed.style = style;
        }
        routed
    }

    /// Route this conversation as `id` (affinity headers such as
    /// `x-session-id`), e.g. the provider session `/fresh` minted.
    pub fn with_affinity(mut self, id: &str) -> Self {
        if self.session_affinity.as_str() != id {
            self.session_affinity = std::sync::Arc::new(id.to_string());
        }
        self
    }

    /// The same route with a clean provider-side slate, for `/fresh`: a new
    /// connection pool (a wedged keep-alive stream goes with the old one), the
    /// affinity id `affinity`, and no Cursor / Droid `--resume` chain, so the
    /// next request rebuilds from the local conversation. Provider, keys
    /// (and their rotation state), OAuth and wire style are kept. Returns the
    /// client and how many server-side chat handles were dropped.
    pub fn fresh(&self, affinity: &str) -> Result<(Self, usize)> {
        let mut next = Self::new(self.base_url.clone(), self.api_key.clone())?;
        next.provider_id = self.provider_id.clone();
        next.oauth = self.oauth.clone();
        next.refresh_oauth = self.refresh_oauth;
        next.key_pool = self.key_pool.clone();
        next.style = self.style;
        next.session_affinity = std::sync::Arc::new(affinity.to_string());
        let dropped = self
            .cursor_chat
            .lock()
            .map(|chat| usize::from(chat.session_id.is_some()))
            .unwrap_or(0);
        Ok((next, dropped))
    }

    /// After a provider error, take the key in use out of rotation and move to
    /// the next free one. Returns a status line when it switched, `None` when
    /// there is no pool, the error is about the request rather than the key,
    /// or every other key is blocked too.
    pub fn rotate_key_after(&self, error: &NurError) -> Option<String> {
        let pool = self.key_pool.as_ref()?;
        let block = super::key_pool::block_for(error)?;
        let (from, to) = pool.rotate(block)?;
        let reason = match error {
            NurError::Api {
                status: 401 | 403, ..
            } => "was refused",
            _ if block >= super::key_pool::QUOTA_BLOCK => "is out of quota",
            _ => "is rate-limited",
        };
        Some(format!(
            "{} key {from}/{n} {reason} - switching to key {to}/{n}",
            self.provider_id,
            n = pool.len()
        ))
    }

    fn api_key_for_request(&self) -> String {
        if !self.refresh_oauth {
            if let Some(pool) = &self.key_pool {
                return pool.current();
            }
        }
        if self.refresh_oauth {
            let provider_id = self.provider_id.as_str();
            if let Ok(Some(token)) =
                oauth_blocking(|| crate::auth::resolve_oauth_access_token(provider_id))
            {
                return token;
            }
        }
        self.api_key.clone()
    }

    fn refresh_after_unauthorized(&self) -> bool {
        if !self.refresh_oauth {
            return false;
        }
        let provider_id = self.provider_id.as_str();
        oauth_blocking(|| crate::auth::force_refresh_oauth(provider_id)).unwrap_or(false)
    }

    fn oauth_context_for_request(&self, api_key: &str) -> Option<crate::auth::OAuthRequestContext> {
        if self.refresh_oauth {
            crate::auth::oauth_request_context(&self.provider_id, api_key)
                .or_else(|| self.oauth.clone())
        } else {
            self.oauth.clone()
        }
    }

    async fn send_with_oauth_retry(
        &self,
        build: impl Fn() -> RequestBuilder,
    ) -> reqwest::Result<reqwest::Response> {
        let response = self.auth_headers(build()).send().await?;
        if response.status().as_u16() == 401 && self.refresh_after_unauthorized() {
            return self.auth_headers(build()).send().await;
        }
        Ok(response)
    }

    /// Apply auth headers for the active style. Anthropic needs `x-api-key` for
    /// console keys and Bearer + beta for Claude OAuth tokens — never treat
    /// Anthropic as plain Bearer-only Chat Completions.
    fn auth_headers(&self, mut req: RequestBuilder) -> RequestBuilder {
        let api_key = self.api_key_for_request();
        let oauth = self.oauth_context_for_request(&api_key);
        let is_claude_oauth = oauth.is_some() || super::anthropic::is_oauth_token(&api_key);
        req = match self.style {
            ApiStyle::AnthropicMessages => {
                req = req.header("anthropic-version", "2023-06-01");
                if self.provider_id == "opencode" && oauth.is_some() {
                    // A Console sign-in is a bearer token on the OpenAI routes,
                    // but Zen's `/messages` reads `x-api-key` only: bearer alone
                    // answers "Missing API key" there (observed 2026-12-01,
                    // while the same token reached billing on `/responses`).
                    // Send both so either reader finds it.
                    req = req.bearer_auth(&api_key).header("x-api-key", &api_key);
                } else if self.provider_id == "opencode" {
                    // Zen's Claude endpoint (`/messages`) reads an API key from
                    // `x-api-key` only, Anthropic style; a Bearer key there is
                    // "Missing API key" (observed 2026-10-25), which also hid
                    // the real answer for an expired key.
                    req = req.header("x-api-key", &api_key);
                } else if self.provider_id == "commandcode" {
                    // Command Code's primary auth is Bearer on *every* route;
                    // x-api-key on /messages is only the Anthropic-SDK
                    // alternative.
                    req = req.bearer_auth(&api_key);
                } else if self.provider_id == "minimax" {
                    // MiniMax's Anthropic-compatible gateway documents the
                    // bearer token (their Claude Code config maps
                    // ANTHROPIC_AUTH_TOKEN), not x-api-key.
                    req = req.bearer_auth(&api_key);
                } else if is_claude_oauth {
                    // Claude Code sends oauth + claude-code betas and a cli User-Agent.
                    // Bare `nur-cli/…` + only oauth-2025 often surfaces as HTTP 429.
                    req = req
                        .bearer_auth(&api_key)
                        .header("anthropic-beta", super::anthropic::OAUTH_BETAS)
                        .header("x-app", "cli")
                        .header(
                            "User-Agent",
                            format!("claude-cli/{}", env!("CARGO_PKG_VERSION")),
                        );
                } else {
                    req = req.header("x-api-key", &api_key);
                }
                req
            }
            ApiStyle::Responses | ApiStyle::ChatCompletions | ApiStyle::GeminiCloudCode => {
                req.bearer_auth(&api_key)
            }
        };
        if self.is_opencode_route() {
            // OpenCode Go 400s without a stable session id
            // (https://opencode.ai/docs/go/#where-can-i-use-it); it keys
            // routing and prompt-cache affinity on it. Gated on the *route*,
            // not the provider id: a custom provider pointed at the Go base URL
            // is the same backend and 400s the same way.
            req = req.header("x-opencode-session", self.session_affinity.as_str());
        }
        if self.base_url.contains("fireworks.ai") {
            // Fireworks pins a session to one replica, and only a replica that
            // already holds the prefix can serve it from cache.
            req = req.header("x-session-affinity", self.session_affinity.as_str());
        }
        if self.provider_id == "morph" || self.base_url.contains("api.morphllm.com") {
            // Morph's prefix cache routes a conversation back to the worker
            // that holds its prefix when the same id arrives on every turn
            // (docs: sdk/components/caching).
            req = req.header("x-session-id", self.session_affinity.as_str());
        }
        if self.provider_id == "paperinstruments"
            || self.base_url.contains("api.paperinstruments.com")
        {
            // Paper Instruments' gateway keeps a conversation on one deployment
            // and forwards a replica-affinity hint when the same id arrives on
            // every turn (docs: ultramarine/sticky-sessions). The provider id
            // counts too, so a proxy in front of the gateway still passes it on.
            req = req.header("x-session-id", self.session_affinity.as_str());
        }
        if self.provider_id == "openai" {
            if let Some(oauth) = &oauth {
                // Codex backend requires a known originator (`codex_cli_rs`) +
                // account id + OpenAI-Beta; unknown originators are rejected.
                const OPENAI_ORIGINATOR: &str = "codex_cli_rs";
                req = req
                    .header("originator", OPENAI_ORIGINATOR)
                    .header("OpenAI-Beta", "responses_websockets=2026-02-06")
                    .header(
                        "User-Agent",
                        format!("{OPENAI_ORIGINATOR}/{}", env!("CARGO_PKG_VERSION")),
                    )
                    // The reference client sends this on every /responses call.
                    // `prompt_cache_key` alone decides *what* may be reused;
                    // this decides *where* the request lands, and without it
                    // the same stable prefix hits a cold backend at random.
                    .header("session_id", self.session_affinity.as_str());
                if let Some(account_id) = &oauth.account_id {
                    req = req
                        .header("ChatGPT-Account-ID", account_id)
                        .header("ChatGPT-Account-Id", account_id)
                        .header("chatgpt-account-id", account_id);
                }
                if oauth.is_fedramp {
                    req = req.header("X-OpenAI-Fedramp", "true");
                }
            }
        }
        // Google generativelanguage API-key path can use x-goog-user-project.
        // Cloud Code free-tier managed projects (e.g. vivid-question-*) reject
        // that header with 403 "Cloud Code Private API has not been used" —
        // the project is already in the JSON body. Only attach the header for
        // non-Cloud-Code google family requests.
        if matches!(
            self.provider_id.as_str(),
            "google" | "antigravity" | "google-oauth"
        ) && self.style != ApiStyle::GeminiCloudCode
        {
            if let Some(project_id) = self
                .oauth_context_for_request(&api_key)
                .as_ref()
                .and_then(|context| context.project_id.as_deref())
            {
                req = req.header("x-goog-user-project", project_id);
            }
        }
        // Antigravity Hub identity on Cloud Code: its User-Agent and nothing else.
        if self.style == ApiStyle::GeminiCloudCode {
            req = req.header("User-Agent", crate::providers::cloud_code_user_agent());
        }
        if self.provider_id == "kimi" && oauth.is_some() {
            if let Ok(headers) = crate::oauth::kimi_request_headers() {
                for (name, value) in headers {
                    req = req.header(name, value);
                }
            }
        }
        // Grok Build OAuth → cli-chat-proxy enforces a CLI version fingerprint.
        // Missing `x-grok-client-version` is reported as version "(none)" → HTTP 426.
        // Attach whenever we have an OAuth context *or* a JWT-shaped bearer aimed
        // at the CLI proxy — cross-provider subagent rebuilds can briefly hold a
        // valid Grok JWT whose store row hasn't re-linked for context lookup yet,
        // and dropping the fingerprint makes those spawns look "broken for grok".
        let xai_oauth_bearer = self.provider_id == "xai"
            && (oauth.is_some()
                || self.base_url.contains("cli-chat-proxy.grok.com")
                || looks_like_jwt_bearer(&api_key));
        if xai_oauth_bearer {
            let ver = crate::providers::xai_grok_cli_version();
            req = req
                .header("x-grok-client-version", ver.as_str())
                .header("X-XAI-Token-Auth", "xai-grok-cli")
                .header("User-Agent", format!("xai-grok-workspace/{ver}"));
        }
        if crate::providers::is_copilot_route(&self.provider_id) {
            // Do NOT send X-GitHub-Api-Version — Copilot returns "invalid apiVersion".
            // Headers must look like VS Code Copilot Chat (see litellm / openclaw).
            req = req
                .header("Editor-Version", "vscode/1.104.1")
                .header("Editor-Plugin-Version", "copilot-chat/0.26.7")
                .header("Copilot-Integration-Id", "vscode-chat")
                .header("User-Agent", "GitHubCopilotChat/0.26.7")
                .header("Openai-Intent", "conversation-panel")
                .header("Openai-Organization", "github-copilot")
                .header("X-Request-Id", uuid_simple());
        }
        req
    }

    async fn create_agy(&self, req: &ResponseRequest) -> Result<ApiResponse> {
        let input_estimate = super::types::estimate_request_input_tokens(req);
        let req = req.clone();
        let cancel = tokio_util::sync::CancellationToken::new();
        let response = tokio::task::spawn_blocking(move || super::agy_acp::complete(&req, &cancel))
            .await
            .map_err(|e| NurError::Other(format!("agy acp task failed: {e}")))?;
        Ok(response?.with_local_input_estimate(input_estimate))
    }

    async fn create_agy_stream(
        &self,
        req: &ResponseRequest,
        mut on_event: impl FnMut(StreamEvent),
        cancel: &tokio_util::sync::CancellationToken,
    ) -> Result<ApiResponse> {
        let input_estimate = super::types::estimate_request_input_tokens(req);
        let req = req.clone();
        let cancel = cancel.clone();
        let state = self.agy.clone();
        let mode = self.permission_mode.as_ref().map(|m| m.get());
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<StreamEvent>();
        let handle = tokio::task::spawn_blocking(move || {
            super::agy_acp::complete_stream(
                &req,
                |ev| {
                    let _ = tx.send(ev);
                },
                &cancel,
                &state,
                mode,
            )
        });
        let mut final_resp: Option<ApiResponse> = None;
        while let Some(ev) = rx.recv().await {
            if let StreamEvent::Completed(r) = &ev {
                final_resp = Some(r.clone());
            }
            on_event(ev);
        }
        match handle.await {
            Ok(Ok(resp)) => Ok(final_resp
                .unwrap_or(resp)
                .with_local_input_estimate(input_estimate)),
            Ok(Err(e)) => Err(e),
            Err(e) => Err(NurError::Other(format!("agy acp task failed: {e}"))),
        }
    }

    async fn create_cursor_cli(&self, req: &ResponseRequest) -> Result<ApiResponse> {
        let input_estimate = super::types::estimate_request_input_tokens(req);
        let req = req.clone();
        let cancel = tokio_util::sync::CancellationToken::new();
        let chat = Self::cursor_chat_chain(&self.cursor_chat, &req, false);
        let response = tokio::task::spawn_blocking(move || {
            super::cursor_cli::complete(&req, &cancel, chat.as_ref())
        })
        .await
        .map_err(|e| NurError::Other(format!("cursor-agent task failed: {e}")))?;
        Ok(response?.with_local_input_estimate(input_estimate))
    }

    async fn create_cursor_cli_stream(
        &self,
        req: &ResponseRequest,
        mut on_event: impl FnMut(StreamEvent),
        cancel: &tokio_util::sync::CancellationToken,
    ) -> Result<ApiResponse> {
        let input_estimate = super::types::estimate_request_input_tokens(req);
        let req = req.clone();
        let cancel = cancel.clone();
        let chat = Self::cursor_chat_chain(&self.cursor_chat, &req, true);
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<StreamEvent>();
        let handle = tokio::task::spawn_blocking(move || {
            super::cursor_cli::complete_stream(
                &req,
                |ev| {
                    let _ = tx.send(ev);
                },
                &cancel,
                chat.as_ref(),
            )
        });
        let mut final_resp: Option<ApiResponse> = None;
        while let Some(ev) = rx.recv().await {
            if let StreamEvent::Completed(r) = &ev {
                final_resp = Some(r.clone());
            }
            on_event(ev);
        }
        match handle.await {
            Ok(Ok(resp)) => Ok(final_resp
                .unwrap_or(resp)
                .with_local_input_estimate(input_estimate)),
            Ok(Err(e)) => Err(e),
            Err(e) => Err(NurError::Other(format!("cursor-agent task failed: {e}"))),
        }
    }

    async fn create_droid_cli(&self, req: &ResponseRequest) -> Result<ApiResponse> {
        let input_estimate = super::types::estimate_request_input_tokens(req);
        let req = req.clone();
        let cancel = tokio_util::sync::CancellationToken::new();
        let chat = Self::cursor_chat_chain(&self.cursor_chat, &req, false);
        let key = self.api_key.clone();
        let response = tokio::task::spawn_blocking(move || {
            super::droid_cli::complete(&req, &cancel, chat.as_ref(), Some(&key))
        })
        .await
        .map_err(|e| NurError::Other(format!("droid task failed: {e}")))?;
        Ok(response?.with_local_input_estimate(input_estimate))
    }

    async fn create_droid_cli_stream(
        &self,
        req: &ResponseRequest,
        mut on_event: impl FnMut(StreamEvent),
        cancel: &tokio_util::sync::CancellationToken,
    ) -> Result<ApiResponse> {
        let input_estimate = super::types::estimate_request_input_tokens(req);
        let req = req.clone();
        let cancel = cancel.clone();
        let chat = Self::cursor_chat_chain(&self.cursor_chat, &req, true);
        let key = self.api_key.clone();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<StreamEvent>();
        let handle = tokio::task::spawn_blocking(move || {
            super::droid_cli::complete_stream(
                &req,
                |ev| {
                    let _ = tx.send(ev);
                },
                &cancel,
                chat.as_ref(),
                Some(&key),
            )
        });
        let mut final_resp: Option<ApiResponse> = None;
        while let Some(ev) = rx.recv().await {
            if let StreamEvent::Completed(r) = &ev {
                final_resp = Some(r.clone());
            }
            on_event(ev);
        }
        match handle.await {
            Ok(Ok(resp)) => Ok(final_resp
                .unwrap_or(resp)
                .with_local_input_estimate(input_estimate)),
            Ok(Err(e)) => Err(e),
            Err(e) => Err(NurError::Other(format!("droid task failed: {e}"))),
        }
    }

    fn explain_route_error(&self, model: &str, err: NurError) -> NurError {
        let err = self.explain_opencode_go_auth(model, err);
        self.explain_protocol_400(model, err)
    }

    /// OpenCode Go takes API keys only (its integration declares no OAuth
    /// method); a Console sign-in covers Zen. A refusal on a Go route while
    /// signed in that way says where the key comes from.
    fn explain_opencode_go_auth(&self, model: &str, err: NurError) -> NurError {
        let NurError::Api {
            status,
            ref message,
        } = err
        else {
            return err;
        };
        let routed = self.routed_for_model(model);
        if !matches!(status, 401 | 403)
            || self.provider_id != "opencode"
            || routed.oauth.is_none()
            || !crate::providers::is_opencode_go_base(&routed.base_url)
        {
            return err;
        }
        NurError::Api {
            status,
            message: format!(
                "{message}

OpenCode Go takes an API key, not the OpenCode Console sign-in                  (that one covers Zen). Create a Go key in OpenCode Console (Settings, your                  account name, Create; not the Keys tab), then set OPENCODE_API_KEY to use Go                  beside the sign-in, or save it with `nur auth login --provider opencode --key                  <key>` to use the key for both."
            ),
        }
    }

    /// When a route rejects the wire format (`400 Model does not support this
    /// protocol`), the bare provider message does not say which shape nur
    /// picked or how to change it. Name both.
    fn explain_protocol_400(&self, model: &str, err: NurError) -> NurError {
        let NurError::Api {
            status: 400,
            ref message,
        } = err
        else {
            return err;
        };
        let m = message.to_ascii_lowercase();
        let looks_like_protocol = m.contains("protocol")
            || (m.contains("model") && m.contains("does not support"))
            || (m.contains("model") && m.contains("unsupported") && m.contains("endpoint"));
        // A routed retry wraps the error too; annotate exactly once.
        if !looks_like_protocol || message.contains("[protocols]") {
            return err;
        }
        let used = self.routed_for_model(model).style;
        NurError::Api {
            status: 400,
            message: format!(
                "{message}\n\nnur sent `{model}` over the {} protocol. If the model wants another \
                 one, pin it in {}:\n  [protocols]\n  \"{}/{model}\" = \"responses\" | \"chat\" | \"anthropic\"",
                used.label(),
                crate::config::config_path().display(),
                self.provider_id
            ),
        }
    }

    /// The account a response's encrypted reasoning belongs to: it decrypts
    /// only on the same provider, host and account (the signed-in ChatGPT
    /// workspace, or the API key). Stored in session files, so it is a digest:
    /// neither the key nor a base URL that may embed credentials is written.
    fn reasoning_origin(&self) -> String {
        use sha2::{Digest, Sha256};
        let account = match &self.oauth {
            Some(oauth) => format!("oauth:{}", oauth.account_id.as_deref().unwrap_or("")),
            None => format!("key:{}", self.api_key),
        };
        let digest = Sha256::digest(format!(
            "{}\0{}\0{account}",
            self.provider_id, self.base_url
        ));
        digest.iter().take(12).map(|b| format!("{b:02x}")).collect()
    }

    /// Tag reasoning items with [`Self::reasoning_origin`] so a later request
    /// to another route leaves them out. A routed redispatch tags first.
    fn tag_reasoning(&self, mut resp: ApiResponse) -> ApiResponse {
        for item in &mut resp.output {
            if let super::types::OutputItem::Reasoning { origin, .. } = item {
                origin.get_or_insert_with(|| self.reasoning_origin());
            }
        }
        resp
    }

    pub async fn create_response(&self, req: &ResponseRequest) -> Result<ApiResponse> {
        let model = req.model.clone();
        self.create_response_inner(req)
            .await
            .map(|resp| self.tag_reasoning(resp))
            .map_err(|e| self.explain_route_error(&model, e))
    }

    async fn create_response_inner(&self, req: &ResponseRequest) -> Result<ApiResponse> {
        if let Some(error) = self.gemini_oauth_unsupported() {
            return Err(error);
        }
        if self.uses_agy_acp() {
            return self.create_agy(req).await;
        }
        if self.uses_cursor_cli() {
            return self.create_cursor_cli(req).await;
        }
        if self.uses_droid_cli() {
            return self.create_droid_cli(req).await;
        }
        if is_opencode_gemini_model(&self.provider_id, &req.model) {
            // Routed like every other model: Zen or Go, and Google's route.
            return self
                .routed_for_model(&req.model)
                .create_opencode_gemini(req)
                .await;
        }
        let routed = self.routed_for_model(&req.model);
        if routed.style != self.style || routed.base_url != self.base_url {
            // Boxing makes the one-step protocol/host redispatch finite for
            // Rust's async type system. The routed client's style and base are
            // already exact, so the next call cannot recurse again.
            return Box::pin(routed.create_response(req)).await;
        }
        let route_req = self.request_for_route(req);
        let req = route_req.as_ref();
        match self.style {
            ApiStyle::ChatCompletions => return self.create_chat(req).await,
            ApiStyle::AnthropicMessages => {
                return self
                    .create_anthropic(req)
                    .await
                    .map(|r| r.with_local_usage_estimate(req))
            }
            ApiStyle::GeminiCloudCode => {
                return self
                    .create_gemini_cloudcode(req)
                    .await
                    .map(|r| r.with_local_usage_estimate(req))
            }
            ApiStyle::Responses => {}
        }
        // Normalize all Responses calls at the wire boundary. In particular,
        // ChatGPT/Codex OAuth rejects `stream:false` rather than merely ignoring
        // it, and returns SSE when streaming is enabled.
        let mut req_owned = self.response_request_for_wire(req);
        let url = format!("{}/responses", self.base_url);
        let mut attempt = 0u32;
        let idempotency_key = self.idempotency_key();
        let attempt_id = idempotency_key
            .clone()
            .unwrap_or_else(|| format!("nur-{}", uuid_simple()));
        let mut oauth_refreshed = false;
        loop {
            attempt += 1;
            self.record_attempt(
                &req_owned,
                &attempt_id,
                attempt,
                "started",
                None,
                None,
                None,
            );
            let res = match self
                .auth_headers(
                    self.with_idempotency(
                        self.http
                            .post(&url)
                            .header("Content-Type", "application/json")
                            .json(&req_owned),
                        idempotency_key.as_deref(),
                    ),
                )
                .send()
                .await
            {
                Ok(r) => r,
                Err(e) => {
                    self.record_attempt(
                        &req_owned,
                        &attempt_id,
                        attempt,
                        "ambiguous",
                        None,
                        Some(&e.to_string()),
                        None,
                    );
                    if attempt < 4 {
                        let backoff = std::time::Duration::from_millis(
                            200 * (1 << (attempt - 1)) + rand_jitter(),
                        );
                        tokio::time::sleep(backoff).await;
                        continue;
                    }
                    return Err(NurError::transport(
                        &format!("request failed after {attempt} attempts"),
                        &e,
                    ));
                }
            };

            let status = res.status();
            crate::api::limits::observe(status.as_u16(), res.headers());
            let headers = res.headers().clone();
            let body = res.text().await.unwrap_or_default();

            if !status.is_success() {
                if status.as_u16() == 401 && !oauth_refreshed && self.refresh_after_unauthorized() {
                    oauth_refreshed = true;
                    continue;
                }
                // Retry on transient upstream failures from gateways like OpenCode (Console Go)
                // which surface as 400 with "Upstream request failed".
                let message = parse_error_message(&body).unwrap_or_else(|| body.clone());
                if req_owned.max_output_tokens.is_some() && rejects_output_limit_parameter(&message)
                {
                    self.record_attempt(
                        &req_owned,
                        &attempt_id,
                        attempt,
                        "rejected",
                        Some(status.as_u16()),
                        Some(&message),
                        None,
                    );
                    mark_output_limit_unsupported(
                        &self.provider_id,
                        &self.base_url,
                        &req_owned.model,
                    );
                    req_owned.max_output_tokens = None;
                    continue;
                }
                if rejects_replayed_reasoning(&message)
                    && strip_reasoning_items(&mut req_owned.input)
                {
                    self.record_attempt(
                        &req_owned,
                        &attempt_id,
                        attempt,
                        "rejected",
                        Some(status.as_u16()),
                        Some(&message),
                        None,
                    );
                    continue;
                }
                let retryable =
                    is_retryable_error(status.as_u16(), &message, self.is_opencode_route())
                        && !self.defer_to_key_rotation(status.as_u16());
                self.record_attempt(
                    &req_owned,
                    &attempt_id,
                    attempt,
                    if retryable { "ambiguous" } else { "failed" },
                    Some(status.as_u16()),
                    Some(&message),
                    None,
                );
                if retryable && attempt < 4 {
                    let retry_after = headers
                        .get("retry-after")
                        .and_then(|v| v.to_str().ok())
                        .and_then(|s| s.parse::<u64>().ok())
                        .unwrap_or(0);
                    // Honour the provider's wait, but never let one header
                    // stall the turn for an hour between retries.
                    let base = if retry_after > 0 {
                        std::time::Duration::from_secs(retry_after.min(60))
                    } else {
                        std::time::Duration::from_millis(300 * (1 << (attempt - 1)) + rand_jitter())
                    };
                    tokio::time::sleep(base).await;
                    continue;
                }
                let msg = parse_error_message(&body).unwrap_or(body.clone());
                return Err(NurError::Api {
                    status: status.as_u16(),
                    message: msg,
                });
            }

            let response = parse_success_body(&body, status.as_u16())
                .map(|response| response.with_local_usage_estimate(&req_owned))?;
            self.record_attempt(
                &req_owned,
                &attempt_id,
                attempt,
                "succeeded",
                Some(status.as_u16()),
                None,
                response.id.as_deref(),
            );
            return Ok(response);
        }
    }

    /// Stream a response via SSE. `on_event` receives deltas as they arrive;
    /// the final `ApiResponse` is returned. Falls back to non-streaming
    /// parsing if the server replies with plain JSON.
    pub async fn create_response_stream(
        &self,
        req: &ResponseRequest,
        on_event: impl FnMut(StreamEvent),
        cancel: &tokio_util::sync::CancellationToken,
    ) -> Result<ApiResponse> {
        let model = req.model.clone();
        self.create_response_stream_inner(req, on_event, cancel)
            .await
            .map(|resp| self.tag_reasoning(resp))
            .map_err(|e| self.explain_route_error(&model, e))
    }

    async fn create_response_stream_inner(
        &self,
        req: &ResponseRequest,
        mut on_event: impl FnMut(StreamEvent),
        cancel: &tokio_util::sync::CancellationToken,
    ) -> Result<ApiResponse> {
        if let Some(error) = self.gemini_oauth_unsupported() {
            return Err(error);
        }
        if self.uses_agy_acp() {
            return self.create_agy_stream(req, on_event, cancel).await;
        }
        if self.uses_cursor_cli() {
            return self.create_cursor_cli_stream(req, on_event, cancel).await;
        }
        if self.uses_droid_cli() {
            return self.create_droid_cli_stream(req, on_event, cancel).await;
        }
        if is_opencode_gemini_model(&self.provider_id, &req.model) {
            // Routed like every other model: Zen or Go, and Google's route.
            return self
                .routed_for_model(&req.model)
                .create_opencode_gemini_stream(req, on_event, cancel)
                .await;
        }
        let routed = self.routed_for_model(&req.model);
        if routed.style != self.style || routed.base_url != self.base_url {
            return Box::pin(routed.create_response_stream(req, on_event, cancel)).await;
        }
        let route_req = self.request_for_route(req);
        let req = route_req.as_ref();
        match self.style {
            ApiStyle::ChatCompletions => {
                return self.create_chat_stream(req, on_event, cancel).await
            }
            ApiStyle::AnthropicMessages => {
                return self
                    .create_anthropic_stream(req, on_event, cancel)
                    .await
                    .map(|r| r.with_local_usage_estimate(req))
            }
            ApiStyle::GeminiCloudCode => {
                return self
                    .create_gemini_cloudcode_stream(req, on_event, cancel)
                    .await
                    .map(|r| r.with_local_usage_estimate(req))
            }
            ApiStyle::Responses => {}
        }
        // Codex/ChatGPT OAuth always streams Responses events; force stream=true
        // so the body matches what we parse.
        let mut stream_req = self.response_request_for_wire(req);
        stream_req.stream = Some(true);
        let url = format!("{}/responses", self.base_url);
        let mut attempt = 0u32;
        let mut last_err: Option<NurError> = None;
        let mut oauth_refreshed = false;
        let idempotency_key = self.idempotency_key();
        let attempt_id = idempotency_key
            .clone()
            .unwrap_or_else(|| format!("nur-{}", uuid_simple()));

        loop {
            attempt += 1;
            self.record_attempt(
                &stream_req,
                &attempt_id,
                attempt,
                "started",
                None,
                None,
                None,
            );
            let res = match self
                .auth_headers(
                    self.with_idempotency(
                        self.http
                            .post(&url)
                            .header("Content-Type", "application/json")
                            .header("Accept", "text/event-stream")
                            .json(&stream_req),
                        idempotency_key.as_deref(),
                    ),
                )
                .send()
                .await
            {
                Ok(r) => r,
                Err(e) => {
                    self.record_attempt(
                        &stream_req,
                        &attempt_id,
                        attempt,
                        "ambiguous",
                        None,
                        Some(&e.to_string()),
                        None,
                    );
                    if attempt < 3 {
                        tokio::time::sleep(std::time::Duration::from_millis(400 * attempt as u64))
                            .await;
                        last_err = Some(NurError::Other(e.to_string()));
                        continue;
                    }
                    return Err(NurError::transport(
                        &format!("stream connect failed after {attempt} attempts"),
                        &e,
                    ));
                }
            };

            let status = res.status();
            crate::api::limits::observe(status.as_u16(), res.headers());
            let content_type = res
                .headers()
                .get("content-type")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_string();

            if !status.is_success() {
                if status.as_u16() == 401 && !oauth_refreshed && self.refresh_after_unauthorized() {
                    oauth_refreshed = true;
                    continue;
                }
                // Need the body to spot an OpenCode gateway's upstream failure,
                // which arrives as a 400 with a transient message.
                let body_text = res.text().await.unwrap_or_default();
                let msg = parse_error_message(&body_text).unwrap_or(body_text);
                if stream_req.max_output_tokens.is_some() && rejects_output_limit_parameter(&msg) {
                    self.record_attempt(
                        &stream_req,
                        &attempt_id,
                        attempt,
                        "rejected",
                        Some(status.as_u16()),
                        Some(&msg),
                        None,
                    );
                    mark_output_limit_unsupported(
                        &self.provider_id,
                        &self.base_url,
                        &stream_req.model,
                    );
                    stream_req.max_output_tokens = None;
                    continue;
                }
                if rejects_replayed_reasoning(&msg) && strip_reasoning_items(&mut stream_req.input)
                {
                    self.record_attempt(
                        &stream_req,
                        &attempt_id,
                        attempt,
                        "rejected",
                        Some(status.as_u16()),
                        Some(&msg),
                        None,
                    );
                    continue;
                }
                let retryable = is_retryable_error(status.as_u16(), &msg, self.is_opencode_route())
                    && !self.defer_to_key_rotation(status.as_u16());
                self.record_attempt(
                    &stream_req,
                    &attempt_id,
                    attempt,
                    if retryable { "ambiguous" } else { "failed" },
                    Some(status.as_u16()),
                    Some(&msg),
                    None,
                );
                if retryable && attempt < 3 {
                    last_err = Some(NurError::Api {
                        status: status.as_u16(),
                        message: msg,
                    });
                    let backoff = std::time::Duration::from_millis(500 * (1 << (attempt - 1)));
                    tokio::time::sleep(backoff).await;
                    continue;
                }
                return Err(NurError::Api {
                    status: status.as_u16(),
                    message: msg,
                });
            }

            // Prefer streaming by content-type; Codex sometimes returns SSE with a
            // non-event-stream Content-Type (or none). Peek is impossible after
            // streaming starts, so when CT is wrong we buffer the whole body and
            // detect SSE by payload shape.
            let use_byte_stream = content_type.contains("text/event-stream")
                || content_type.contains("application/x-ndjson")
                || content_type.is_empty();

            if !use_byte_stream {
                let body = res.text().await?;
                if body_looks_like_sse(&body) {
                    let response = consume_sse_text(&body, &mut on_event)
                        .map(|response| response.with_local_usage_estimate(&stream_req))?;
                    self.record_attempt(
                        &stream_req,
                        &attempt_id,
                        attempt,
                        "succeeded",
                        Some(status.as_u16()),
                        None,
                        response.id.as_deref(),
                    );
                    return Ok(response);
                }
                let response = parse_success_body(&body, status.as_u16())
                    .map(|response| response.with_local_usage_estimate(&stream_req))?;
                self.record_attempt(
                    &stream_req,
                    &attempt_id,
                    attempt,
                    "succeeded",
                    Some(status.as_u16()),
                    None,
                    response.id.as_deref(),
                );
                return Ok(response);
            }

            let mut stream = res.bytes_stream();
            let mut parser = super::sse::SseParser::new();
            let mut final_response: Option<ApiResponse> = None;
            let mut streamed_items: Vec<super::types::OutputItem> = Vec::new();
            let mut saw_any_data = false;
            let mut buffered: Vec<u8> = Vec::new();
            // If CT was empty/ambiguous, accumulate first chunk to detect pure JSON.
            let mut maybe_json_only = !content_type.contains("text/event-stream");

            loop {
                let chunk = tokio::select! {
                    _ = cancel.cancelled() => return Err(NurError::Interrupted),
                    c = stream.next() => c,
                };
                let Some(chunk) = chunk else {
                    // Body ended. Two things can still be sitting unflushed: a
                    // body so short it never reached the SSE-vs-JSON sniff
                    // threshold, and a final SSE event the server never
                    // terminated with a blank line. Neither can reach the
                    // handler below, so drain both before leaving the loop.
                    let mut tail: Vec<String> = Vec::new();
                    if maybe_json_only && !buffered.is_empty() {
                        let body = String::from_utf8_lossy(&buffered).into_owned();
                        if !body_looks_like_sse(&body) && body.trim_start().starts_with('{') {
                            let response = parse_success_body(&body, status.as_u16())
                                .map(|response| response.with_local_usage_estimate(&stream_req))?;
                            self.record_attempt(
                                &stream_req,
                                &attempt_id,
                                attempt,
                                "succeeded",
                                Some(status.as_u16()),
                                None,
                                response.id.as_deref(),
                            );
                            return Ok(response);
                        }
                        tail.extend(parser.push(&buffered));
                        buffered.clear();
                    }
                    tail.extend(parser.finish());
                    for data in tail {
                        if data.trim() == "[DONE]" {
                            continue;
                        }
                        saw_any_data = true;
                        if let Ok(v) = serde_json::from_str::<serde_json::Value>(&data) {
                            if let Err(e) = handle_sse_json(
                                &v,
                                &mut on_event,
                                &mut final_response,
                                &mut streamed_items,
                            ) {
                                if attempt < 3 && !saw_any_data {
                                    last_err = Some(e);
                                    break;
                                } else {
                                    return Err(e);
                                }
                            }
                        }
                    }
                    break;
                };
                let chunk = match chunk {
                    Ok(c) => c,
                    Err(e) => {
                        if attempt < 3 && !saw_any_data {
                            last_err = Some(NurError::transport("stream interrupted", &e));
                            break;
                        } else {
                            return Err(NurError::transport("stream interrupted", &e));
                        }
                    }
                };

                if maybe_json_only {
                    buffered.extend_from_slice(&chunk);
                    // Wait until we have enough to tell SSE vs JSON, or a blank line.
                    let preview = String::from_utf8_lossy(&buffered);
                    if buffered.len() < 16
                        && !preview.contains('\n')
                        && !preview.trim_start().starts_with('{')
                    {
                        continue;
                    }
                    maybe_json_only = false;
                    if !body_looks_like_sse(&preview) && preview.trim_start().starts_with('{') {
                        // Drain remaining body for full JSON object.
                        while let Some(Ok(more)) = stream.next().await {
                            buffered.extend_from_slice(&more);
                        }
                        let body = String::from_utf8_lossy(&buffered).into_owned();
                        let response = parse_success_body(&body, status.as_u16())
                            .map(|response| response.with_local_usage_estimate(&stream_req))?;
                        self.record_attempt(
                            &stream_req,
                            &attempt_id,
                            attempt,
                            "succeeded",
                            Some(status.as_u16()),
                            None,
                            response.id.as_deref(),
                        );
                        return Ok(response);
                    }
                    // Treat buffered prefix as SSE.
                    for data in parser.push(&buffered) {
                        if data.trim() == "[DONE]" {
                            continue;
                        }
                        saw_any_data = true;
                        if let Ok(v) = serde_json::from_str::<serde_json::Value>(&data) {
                            if let Err(e) = handle_sse_json(
                                &v,
                                &mut on_event,
                                &mut final_response,
                                &mut streamed_items,
                            ) {
                                if attempt < 3 && !saw_any_data {
                                    last_err = Some(e);
                                    break;
                                } else {
                                    return Err(e);
                                }
                            }
                        }
                    }
                    buffered.clear();
                    if final_response.is_some() {
                        break;
                    }
                    continue;
                }

                for data in parser.push(&chunk) {
                    if data.trim() == "[DONE]" {
                        continue;
                    }
                    saw_any_data = true;
                    if let Ok(v) = serde_json::from_str::<serde_json::Value>(&data) {
                        if let Err(e) = handle_sse_json(
                            &v,
                            &mut on_event,
                            &mut final_response,
                            &mut streamed_items,
                        ) {
                            // An output-bearing stream is ambiguous/billable;
                            // never replay it unless the provider's idempotency
                            // contract can prove de-duplication.
                            if attempt < 3 && !saw_any_data {
                                last_err = Some(e);
                                break;
                            } else {
                                return Err(e);
                            }
                        }
                    }
                }
                if final_response.is_some() {
                    break;
                }
            }

            if let Some(fr) = final_response {
                let response = fr.with_local_usage_estimate(&stream_req);
                self.record_attempt(
                    &stream_req,
                    &attempt_id,
                    attempt,
                    "succeeded",
                    Some(status.as_u16()),
                    None,
                    response.id.as_deref(),
                );
                return Ok(response);
            }
            // Stream ended with items but no completed event — still usable.
            if !streamed_items.is_empty() {
                let response = ApiResponse {
                    id: None,
                    status: Some("completed".into()),
                    model: None,
                    output: streamed_items,
                    usage: None,
                    error: None,
                    accounting: None,
                }
                .with_local_usage_estimate(&stream_req);
                self.record_attempt(
                    &stream_req,
                    &attempt_id,
                    attempt,
                    "ambiguous",
                    Some(status.as_u16()),
                    Some("stream ended without completed event"),
                    response.id.as_deref(),
                );
                return Ok(response);
            }

            // Fallback: stream ended without completed response — if we saw deltas, try one more time non-streaming?
            if attempt >= 3 {
                return Err(last_err.unwrap_or_else(|| {
                    NurError::Other(format!(
                        "stream ended without a completed response (saw_data={saw_any_data})"
                    ))
                }));
            }
            // retry with backoff before next attempt
            tokio::time::sleep(std::time::Duration::from_millis(600 * attempt as u64)).await;
        }
    }

    // ── OpenAI Chat Completions adapter ───────────────────────────────────
    async fn create_chat(&self, req: &ResponseRequest) -> Result<ApiResponse> {
        let url = chat_completions_url(&self.base_url, &self.provider_id);
        let has_media = super::chat::request_has_media(req);
        let mut drop_media =
            has_media && endpoint_is_text_only(&self.provider_id, &self.base_url, &req.model);
        let mut body =
            super::chat::build_body_opts(req, false, &self.provider_id, &self.base_url, drop_media);
        let mut attempt = 0u32;
        let mut oauth_refreshed = false;
        let mut effort_retried = false;
        let idempotency_key = self.idempotency_key();
        let attempt_id = idempotency_key
            .clone()
            .unwrap_or_else(|| format!("nur-{}", uuid_simple()));
        loop {
            attempt += 1;
            self.record_attempt(req, &attempt_id, attempt, "started", None, None, None);
            let res = self
                .auth_headers(
                    self.with_idempotency(
                        self.http
                            .post(&url)
                            .header("Content-Type", "application/json")
                            .json(&body),
                        idempotency_key.as_deref(),
                    ),
                )
                .send()
                .await;
            let res = match res {
                Ok(r) => r,
                Err(e) if attempt < 4 => {
                    self.record_attempt(
                        req,
                        &attempt_id,
                        attempt,
                        "ambiguous",
                        None,
                        Some(&e.to_string()),
                        None,
                    );
                    tokio::time::sleep(std::time::Duration::from_millis(300 * attempt as u64))
                        .await;
                    let _ = e;
                    continue;
                }
                Err(e) => {
                    self.record_attempt(
                        req,
                        &attempt_id,
                        attempt,
                        "ambiguous",
                        None,
                        Some(&e.to_string()),
                        None,
                    );
                    return Err(NurError::transport("request failed", &e));
                }
            };
            let status = res.status();
            crate::api::limits::observe(status.as_u16(), res.headers());
            let text = res.text().await.unwrap_or_default();
            if !status.is_success() {
                if status.as_u16() == 401 && !oauth_refreshed && self.refresh_after_unauthorized() {
                    oauth_refreshed = true;
                    continue;
                }
                let message = parse_error_message(&text).unwrap_or(text);
                if body_has_output_limit(&body) && rejects_output_limit_parameter(&message) {
                    self.record_attempt(
                        req,
                        &attempt_id,
                        attempt,
                        "rejected",
                        Some(status.as_u16()),
                        Some(&message),
                        None,
                    );
                    mark_output_limit_unsupported(&self.provider_id, &self.base_url, &req.model);
                    remove_optional_output_limit(&mut body);
                    continue;
                }
                let retryable =
                    is_retryable_error(status.as_u16(), &message, self.is_opencode_route())
                        && !self.defer_to_key_rotation(status.as_u16());
                self.record_attempt(
                    req,
                    &attempt_id,
                    attempt,
                    if retryable { "ambiguous" } else { "failed" },
                    Some(status.as_u16()),
                    Some(&message),
                    None,
                );
                // Text-only endpoint choking on a replayed attachment: strip the
                // media and try once more before surfacing the failure.
                if has_media && !drop_media && super::chat::is_media_unsupported_error(&message) {
                    mark_text_only(&self.provider_id, &self.base_url, &req.model);
                    drop_media = true;
                    body = super::chat::build_body_opts(
                        req,
                        false,
                        &self.provider_id,
                        &self.base_url,
                        true,
                    );
                    continue;
                }
                // Model behind this route rejected the effort value (aggregators
                // route by model id; the model behind it is not known in
                // advance): retry once with the field omitted (provider
                // default). Never silently downgrades - the status note names
                // the dropped value.
                if !effort_retried
                    && status.as_u16() == 400
                    && body_has_chat_effort(&body)
                    && rejects_effort_parameter(&message)
                {
                    effort_retried = true;
                    self.record_attempt(
                        req,
                        &attempt_id,
                        attempt,
                        "rejected",
                        Some(status.as_u16()),
                        Some(&format!(
                            "route rejected reasoning effort; retrying with provider default: {message}"
                        )),
                        None,
                    );
                    remove_chat_effort(&mut body);
                    continue;
                }
                if retryable && attempt < 4 {
                    tokio::time::sleep(std::time::Duration::from_millis(
                        400 * (1 << (attempt - 1)),
                    ))
                    .await;
                    continue;
                }
                return Err(NurError::Api {
                    status: status.as_u16(),
                    message,
                });
            }
            let v: serde_json::Value = serde_json::from_str(&text)
                .map_err(|e| NurError::Other(format!("bad chat response: {e}; body={text}")))?;
            let shaped = super::chat::parse_completion(&v);
            let response = super::chat::to_api_response(shaped)
                .map_err(|e| NurError::Other(format!("chat response map failed: {e}")))?;
            let response = self
                .attach_openrouter_accounting(response, &v)
                .with_local_usage_estimate(req);
            self.record_attempt(
                req,
                &attempt_id,
                attempt,
                "succeeded",
                Some(status.as_u16()),
                None,
                response.id.as_deref(),
            );
            return Ok(response);
        }
    }

    async fn create_chat_stream(
        &self,
        req: &ResponseRequest,
        mut on_event: impl FnMut(StreamEvent),
        cancel: &tokio_util::sync::CancellationToken,
    ) -> Result<ApiResponse> {
        let url = chat_completions_url(&self.base_url, &self.provider_id);
        let has_media = super::chat::request_has_media(req);
        let mut drop_media =
            has_media && endpoint_is_text_only(&self.provider_id, &self.base_url, &req.model);
        let mut drop_output_limit = !self.supports_output_limit(&req.model);

        // Connect phase, retried once without attachments if the endpoint turns
        // out to be text-only. Nothing has streamed yet at this point, so the
        // retry cannot duplicate output.
        let mut attempt = 0u32;
        let mut effort_retried = false;
        let mut drop_effort = false;
        let idempotency_key = self.idempotency_key();
        let attempt_id = idempotency_key
            .clone()
            .unwrap_or_else(|| format!("nur-{}", uuid_simple()));
        let (res, content_type, status) = loop {
            attempt += 1;
            self.record_attempt(req, &attempt_id, attempt, "started", None, None, None);
            let mut body = super::chat::build_body_opts(
                req,
                true,
                &self.provider_id,
                &self.base_url,
                drop_media,
            );
            if drop_output_limit {
                remove_optional_output_limit(&mut body);
            }
            if drop_effort {
                remove_chat_effort(&mut body);
            }
            let res = self
                .send_with_oauth_retry(|| {
                    self.with_idempotency(
                        self.http
                            .post(&url)
                            .header("Content-Type", "application/json")
                            .header("Accept", "text/event-stream")
                            .json(&body),
                        idempotency_key.as_deref(),
                    )
                })
                .await;
            let res = match res {
                Ok(response) => response,
                Err(error) => {
                    self.record_attempt(
                        req,
                        &attempt_id,
                        attempt,
                        "ambiguous",
                        None,
                        Some(&error.to_string()),
                        None,
                    );
                    return Err(NurError::transport("stream connect failed", &error));
                }
            };

            let status = res.status();
            crate::api::limits::observe(status.as_u16(), res.headers());
            let content_type = res
                .headers()
                .get("content-type")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_string();

            if !status.is_success() {
                let text = res.text().await.unwrap_or_default();
                let message = parse_error_message(&text).unwrap_or(text);
                if body_has_output_limit(&body) && rejects_output_limit_parameter(&message) {
                    self.record_attempt(
                        req,
                        &attempt_id,
                        attempt,
                        "rejected",
                        Some(status.as_u16()),
                        Some(&message),
                        None,
                    );
                    mark_output_limit_unsupported(&self.provider_id, &self.base_url, &req.model);
                    drop_output_limit = true;
                    continue;
                }
                let retryable =
                    self.is_opencode_route() && is_retryable_error(status.as_u16(), &message, true);
                self.record_attempt(
                    req,
                    &attempt_id,
                    attempt,
                    if retryable { "ambiguous" } else { "failed" },
                    Some(status.as_u16()),
                    Some(&message),
                    None,
                );
                if has_media && !drop_media && super::chat::is_media_unsupported_error(&message) {
                    mark_text_only(&self.provider_id, &self.base_url, &req.model);
                    drop_media = true;
                    continue;
                }
                if !effort_retried
                    && status.as_u16() == 400
                    && body_has_chat_effort(&body)
                    && rejects_effort_parameter(&message)
                {
                    effort_retried = true;
                    drop_effort = true;
                    self.record_attempt(
                        req,
                        &attempt_id,
                        attempt,
                        "rejected",
                        Some(status.as_u16()),
                        Some(&format!(
                            "route rejected reasoning effort; retrying with provider default: {message}"
                        )),
                        None,
                    );
                    continue;
                }
                // Streaming chat completions is the path OpenCode actually uses,
                // and it had no retry at all: a single `400 Upstream request
                // failed` (or a 429/502 from the gateway) killed the turn even
                // though nothing had streamed yet. Retry is confined to the
                // OpenCode route by `is_retryable_error`; other providers keep
                // failing fast exactly as before.
                if retryable && attempt < 3 {
                    tokio::time::sleep(std::time::Duration::from_millis(
                        400 * (1 << (attempt - 1)),
                    ))
                    .await;
                    continue;
                }
                return Err(NurError::Api {
                    status: status.as_u16(),
                    message,
                });
            }
            break (res, content_type, status);
        };

        // Server ignored stream=true → plain JSON completion.
        if !content_type.contains("text/event-stream") {
            let text = res.text().await?;
            let v: serde_json::Value = serde_json::from_str(&text)
                .map_err(|e| NurError::Other(format!("bad chat response: {e}; body={text}")))?;
            let shaped = super::chat::parse_completion(&v);
            let response = super::chat::to_api_response(shaped)
                .map_err(|e| NurError::Other(format!("chat response map failed: {e}")))?;
            let response = self
                .attach_openrouter_accounting(response, &v)
                .with_local_usage_estimate(req);
            self.record_attempt(
                req,
                &attempt_id,
                attempt,
                "succeeded",
                Some(status.as_u16()),
                None,
                response.id.as_deref(),
            );
            return Ok(response);
        }

        let mut stream = res.bytes_stream();
        let mut parser = super::sse::SseParser::new();
        let mut acc = super::chat::StreamAccumulator::default();

        loop {
            let chunk = tokio::select! {
                _ = cancel.cancelled() => return Err(NurError::Interrupted),
                c = stream.next() => c,
            };
            // A body that ends without a final blank line still has one whole
            // event sitting in the parser — often the `finish_reason` or the
            // error frame. Flush it instead of letting the stream end silently.
            let end_of_body = chunk.is_none();
            let events = match chunk {
                Some(chunk) => {
                    let chunk = chunk.map_err(|e| NurError::transport("stream interrupted", &e))?;
                    parser.push(&chunk)
                }
                None => parser.finish().into_iter().collect(),
            };
            for data in events {
                if data.trim() == "[DONE]" {
                    continue;
                }
                if let Ok(v) = serde_json::from_str::<serde_json::Value>(&data) {
                    // Surface provider-side errors mid-stream.
                    let error_message = v
                        .pointer("/error/message")
                        .and_then(|m| m.as_str())
                        // OpenCode also emits the bare-string form
                        // (`{"error":"Upstream request failed"}`), which was
                        // silently dropped here — the stream then ended with no
                        // content and the turn looked like it just hung.
                        .or_else(|| {
                            if self.is_opencode_route() {
                                v.get("error").and_then(|e| e.as_str())
                            } else {
                                None
                            }
                        });
                    if let Some(msg) = error_message {
                        return Err(NurError::Api {
                            status: 0,
                            message: msg.to_string(),
                        });
                    }
                    for delta in acc.push(&v) {
                        on_event(match delta {
                            super::chat::ChatDelta::Text(t) => StreamEvent::TextDelta(t),
                            super::chat::ChatDelta::Reasoning(t) => StreamEvent::ReasoningDelta(t),
                        });
                    }
                }
            }
            if end_of_body {
                break;
            }
        }

        // Sample AFTER `finish()`: it flushes a stream that ended mid-`<think>`
        // out of the marker buffer and into `acc.reasoning`. Reading first meant
        // a reasoning-only turn looked empty, and because the guard below
        // reports `status: 0` — which `should_failover_for` always fails over on
        // — a legitimate reply silently moved the user to another provider.
        let shaped = acc.finish();
        let saw_reasoning = !acc.reasoning.is_empty();
        let mut resp = super::chat::to_api_response(shaped)
            .map_err(|e| NurError::Other(format!("chat stream map failed: {e}")))?
            .with_local_usage_estimate(req);
        if self.provider_id == "openrouter"
            && (acc.native_cost_usd.is_some() || acc.upstream_provider.is_some())
        {
            let prior = resp.accounting.take().unwrap_or_default();
            resp.accounting = Some(ResponseAccounting {
                estimated_usage: prior.estimated_usage,
                native_cost_usd: acc.native_cost_usd,
                upstream_provider: acc.upstream_provider,
            });
        }
        // An OpenCode gateway that loses its upstream mid-turn can close a 200
        // stream having sent nothing usable. Reporting that as a completed
        // (empty) turn looked like a hang; as an error the agent loop can retry
        // or fail over. Scoped to OpenCode so no other provider's empty reply
        // changes meaning.
        if self.is_opencode_route() && resp.output.is_empty() && !saw_reasoning {
            return Err(NurError::Api {
                status: 0,
                message: "OpenCode returned an empty stream (upstream request failed \
                          before any content) — retry or /model to another route"
                    .into(),
            });
        }
        on_event(StreamEvent::Completed(resp.clone()));
        self.record_attempt(
            req,
            &attempt_id,
            attempt,
            "succeeded",
            Some(status.as_u16()),
            None,
            resp.id.as_deref(),
        );
        Ok(resp)
    }

    // ── Anthropic Messages API ────────────────────────────────────────────
    async fn create_anthropic(&self, req: &ResponseRequest) -> Result<ApiResponse> {
        let url = format!("{}/messages", self.base_url);
        let oauth = self.anthropic_body_is_claude_oauth();
        let body = self.anthropic_body(req, false, oauth);
        let mut attempt = 0u32;
        let mut oauth_refreshed = false;
        loop {
            attempt += 1;
            let res = self
                .auth_headers(
                    self.http
                        .post(&url)
                        .header("Content-Type", "application/json")
                        .json(&body),
                )
                .send()
                .await;
            let res = match res {
                Ok(r) => r,
                Err(e) if attempt < 4 => {
                    tokio::time::sleep(std::time::Duration::from_millis(300 * attempt as u64))
                        .await;
                    let _ = e;
                    continue;
                }
                Err(e) => return Err(NurError::transport("request failed", &e)),
            };
            let status = res.status();
            crate::api::limits::observe(status.as_u16(), res.headers());
            let text = res.text().await.unwrap_or_default();
            if !status.is_success() {
                if status.as_u16() == 401 && !oauth_refreshed && self.refresh_after_unauthorized() {
                    oauth_refreshed = true;
                    continue;
                }
                // Opaque OAuth 429 is usually wrong client identity, not a real
                // temporary rate limit — don't thrash retries.
                let is_oauth_429 = status.as_u16() == 429 && oauth;
                // Also retry 4xx-wrapped upstream failures, but only when this
                // client is actually talking to an OpenCode gateway — a real
                // Anthropic 4xx must still fail fast.
                let retry_msg = parse_error_message(&text).unwrap_or_else(|| text.clone());
                let retryable =
                    is_retryable_error(status.as_u16(), &retry_msg, self.is_opencode_route())
                        && !self.defer_to_key_rotation(status.as_u16());
                if retryable && attempt < 4 && !is_oauth_429 {
                    tokio::time::sleep(std::time::Duration::from_millis(
                        400 * (1 << (attempt - 1)),
                    ))
                    .await;
                    continue;
                }
                let mut msg = parse_error_message(&text).unwrap_or(text);
                let code = status.as_u16();
                if code == 404
                    || msg.to_ascii_lowercase().contains("not_found")
                    || msg.to_ascii_lowercase().contains("model:")
                        && msg.to_ascii_lowercase().contains("not found")
                {
                    msg.push_str(&format!(
                        " · tip: model id not available on your plan — /model for the live list \
                         (current Sonnet is {})",
                        super::anthropic::DEFAULT_SONNET
                    ));
                }
                if is_oauth_429 {
                    msg.push_str(
                        " · Claude OAuth needs Claude Code system identity (Nur injects this) — \
                         upgrade to latest nur, or use ANTHROPIC_API_KEY if usage is exhausted",
                    );
                }
                // (No second transient-upstream retry here: `retryable` above
                // already covers it, and re-checking the same needles after the
                // attempt budget is spent only delayed the error.)
                return Err(NurError::Api {
                    status: code,
                    message: msg,
                });
            }
            let v: serde_json::Value = serde_json::from_str(&text).map_err(|e| {
                NurError::Other(format!("bad anthropic response: {e}; body={text}"))
            })?;
            let shaped = super::anthropic::parse_message(&v);
            return super::chat::to_api_response(shaped)
                .map_err(|e| NurError::Other(format!("anthropic response map failed: {e}")));
        }
    }

    async fn create_anthropic_stream(
        &self,
        req: &ResponseRequest,
        mut on_event: impl FnMut(StreamEvent),
        cancel: &tokio_util::sync::CancellationToken,
    ) -> Result<ApiResponse> {
        let url = format!("{}/messages", self.base_url);
        let oauth = self.anthropic_body_is_claude_oauth();
        let body = self.anthropic_body(req, true, oauth);

        // This path had no retry whatsoever while every sibling path has 3-4
        // attempts with backoff. It matters more here than anywhere else: the
        // parent orchestrator streams and subagents do not, so a single 429 or
        // 529 killed the parent turn outright while its children sailed on.
        // 529 (`overloaded_error`) is Anthropic's own code and is handled here
        // rather than in the shared `is_retryable_status`, so no other provider
        // changes behaviour.
        let mut attempt: u32 = 0;
        let (res, status, content_type) = loop {
            attempt += 1;
            let res = self
                .send_with_oauth_retry(|| {
                    self.http
                        .post(&url)
                        .header("Content-Type", "application/json")
                        .header("Accept", "text/event-stream")
                        .json(&body)
                })
                .await;

            let res = match res {
                Ok(r) => r,
                Err(e) if attempt < 4 && !cancel.is_cancelled() => {
                    tokio::time::sleep(std::time::Duration::from_millis(
                        400 * 2u64.pow(attempt - 1),
                    ))
                    .await;
                    let _ = e;
                    continue;
                }
                Err(e) => return Err(NurError::transport("stream connect failed", &e)),
            };

            let status = res.status();
            crate::api::limits::observe(status.as_u16(), res.headers());
            let code = status.as_u16();
            if !status.is_success() {
                let retryable = (Self::is_retryable_status(code) || code == 529)
                    && !self.defer_to_key_rotation(code);
                if retryable && attempt < 4 && !cancel.is_cancelled() {
                    tokio::time::sleep(std::time::Duration::from_millis(
                        400 * 2u64.pow(attempt - 1),
                    ))
                    .await;
                    continue;
                }
                let text = res.text().await.unwrap_or_default();
                return Err(NurError::Api {
                    status: code,
                    message: parse_error_message(&text).unwrap_or(text),
                });
            }

            let content_type = res
                .headers()
                .get("content-type")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_string();
            break (res, status, content_type);
        };
        let _ = status;

        // Server ignored stream=true → plain JSON message.
        if !content_type.contains("text/event-stream") {
            let text = res.text().await?;
            let v: serde_json::Value = serde_json::from_str(&text).map_err(|e| {
                NurError::Other(format!("bad anthropic response: {e}; body={text}"))
            })?;
            let shaped = super::anthropic::parse_message(&v);
            return super::chat::to_api_response(shaped)
                .map_err(|e| NurError::Other(format!("anthropic response map failed: {e}")));
        }

        let mut stream = res.bytes_stream();
        let mut parser = super::sse::SseParser::new();
        let mut acc = super::anthropic::StreamAccumulator::default();

        loop {
            let chunk = tokio::select! {
                _ = cancel.cancelled() => return Err(NurError::Interrupted),
                c = stream.next() => c,
            };
            // Flush the parser once the body ends — Anthropic's terminal
            // `message_stop`, and any `type: error` frame, is exactly the event
            // that arrives last and so is the one a missing blank line drops.
            let end_of_body = chunk.is_none();
            let events = match chunk {
                Some(chunk) => {
                    let chunk = chunk.map_err(|e| NurError::transport("stream interrupted", &e))?;
                    parser.push(&chunk)
                }
                None => parser.finish().into_iter().collect(),
            };
            for data in events {
                if data.trim().is_empty() {
                    continue;
                }
                if let Ok(v) = serde_json::from_str::<serde_json::Value>(&data) {
                    if let Some(msg) = v
                        .pointer("/error/message")
                        .and_then(|m| m.as_str())
                        .or_else(|| v.get("error").and_then(|e| e.as_str()))
                    {
                        return Err(NurError::Api {
                            status: 0,
                            message: msg.to_string(),
                        });
                    }
                    if v.get("type").and_then(|t| t.as_str()) == Some("error") {
                        let msg = v
                            .pointer("/error/message")
                            .and_then(|m| m.as_str())
                            .unwrap_or("anthropic stream error");
                        return Err(NurError::Api {
                            status: 0,
                            message: msg.to_string(),
                        });
                    }
                    if let Some(delta) = acc.push(&v) {
                        on_event(StreamEvent::TextDelta(delta));
                    }
                }
            }
            if end_of_body {
                break;
            }
        }

        let shaped = acc.finish();
        let resp = super::chat::to_api_response(shaped)
            .map_err(|e| NurError::Other(format!("anthropic stream map failed: {e}")))?;
        on_event(StreamEvent::Completed(resp.clone()));
        Ok(resp)
    }

    /// Resolve the Cloud Code project id.
    ///
    /// Order: OAuth meta → `GOOGLE_CLOUD_PROJECT` env → live Code Assist setup
    /// (`loadCodeAssist` + free-tier `onboardUser` via oauth public wrapper).
    fn gemini_project_id(&self) -> Result<String> {
        self.resolve_gemini_project_id(false)
    }

    /// `force_refresh` skips stored meta (used after a Private-API 403 so a
    /// stale companion project id can be replaced by a fresh setup).
    fn resolve_gemini_project_id(&self, force_refresh: bool) -> Result<String> {
        if !force_refresh {
            let token = self.api_key_for_request();
            if let Some(project_id) = self
                .oauth_context_for_request(&token)
                .as_ref()
                .and_then(|context| context.project_id.clone())
                .filter(|p| !p.trim().is_empty())
            {
                return Ok(project_id);
            }
            if let Some(env_project) = crate::providers::explicit_google_cloud_project_from_env() {
                return Ok(env_project);
            }
        }
        let token = self.api_key_for_request();
        let token_for_lookup = token.clone();
        let resolved = oauth_blocking(move || {
            if force_refresh {
                crate::oauth::antigravity_setup_code_assist_force(&token_for_lookup, None)
                    .map(|(project, _tier)| project)
            } else {
                crate::oauth::antigravity_resolve_project_id(&token_for_lookup)
            }
        });
        resolved.map_err(|e| {
            NurError::Other(format!(
                "Cloud Code needs a project id and Code Assist setup failed: {e}. \
                 Run /login antigravity (or sign in via the Antigravity/Gemini CLI), \
                 enable the Cloud Code API, or set GOOGLE_CLOUD_PROJECT for a \
                 paid/workspace project."
            ))
        })
    }

    /// True when a Cloud Code 403 indicates the managed project is not activated
    /// for this account yet (onboardUser never completed / stale project id).
    #[cfg(test)]
    fn is_cloudcode_activation_error(status: u16, message: &str) -> bool {
        is_cloudcode_private_api_error(status, message)
    }

    /// Force Code Assist re-onboard (even when currentTier exists), best-effort
    /// persist the new project id without wiping refresh tokens.
    fn reonboard_cloudcode_project(&self) -> Result<String> {
        let token_c = self.api_key_for_request();
        let env_project = crate::providers::explicit_google_cloud_project_from_env();
        let env_for_setup = env_project.clone();
        // Force: re-run onboardUser even if currentTier is already present so a
        // free-tier managed project that never activated (403 Private API) can
        // be recovered instead of reusing the same stale id.
        let (project, tier) = oauth_blocking(move || {
            crate::oauth::antigravity_setup_code_assist_force(&token_c, env_for_setup.as_deref())
        })
        .map_err(|e| {
            NurError::Other(format!(
                "Cloud Code re-onboard failed: {e}. Complete /login antigravity, \
                 enable the Cloud Code API, or set GOOGLE_CLOUD_PROJECT, then retry."
            ))
        })?;
        if project.trim().is_empty() {
            return self.resolve_gemini_project_id(true).map_err(|e| {
                NurError::Other(format!(
                    "Cloud Code re-onboard returned an empty project id ({e})"
                ))
            });
        }
        // Patch existing sessions in place — do not call save_provider_oauth with
        // None refresh/expiry (that would wipe a working OAuth session).
        let _ = crate::auth::update_oauth_project_meta(
            self.provider_id.as_str(),
            &project,
            Some(tier.as_str()),
        );
        Ok(project)
    }

    /// OpenCode's Gemini models use Google's native GenerateContent protocol;
    /// the gateway does not expose them through Chat Completions.
    async fn create_opencode_gemini(&self, req: &ResponseRequest) -> Result<ApiResponse> {
        let model = req.model.strip_prefix("opencode-go/").unwrap_or(&req.model);
        let url = format!(
            "{}/models/{model}:generateContent",
            self.base_url.trim_end_matches('/')
        );
        let wrapped = super::gemini::build_body(req, "", model);
        let body = wrapped.get("request").cloned().unwrap_or_default();
        let attempt_id = format!("nur-{}", uuid_simple());
        for attempt in 1..=3 {
            self.record_attempt(req, &attempt_id, attempt, "started", None, None, None);
            let response = self
                .auth_headers(
                    self.http
                        .post(&url)
                        .header("Content-Type", "application/json")
                        .json(&body),
                )
                .send()
                .await;
            let response = match response {
                Ok(response) => response,
                Err(error) if attempt < 3 => {
                    self.record_attempt(
                        req,
                        &attempt_id,
                        attempt,
                        "ambiguous",
                        None,
                        Some(&error.to_string()),
                        None,
                    );
                    tokio::time::sleep(std::time::Duration::from_millis(300 * attempt as u64))
                        .await;
                    continue;
                }
                Err(error) => {
                    self.record_attempt(
                        req,
                        &attempt_id,
                        attempt,
                        "ambiguous",
                        None,
                        Some(&error.to_string()),
                        None,
                    );
                    return Err(NurError::transport(
                        "OpenCode Gemini request failed",
                        &error,
                    ));
                }
            };
            let status = response.status();
            crate::api::limits::observe(status.as_u16(), response.headers());
            let text = response.text().await.unwrap_or_default();
            if !status.is_success() {
                let message = parse_error_message(&text).unwrap_or(text);
                let retryable = is_retryable_error(status.as_u16(), &message, true);
                self.record_attempt(
                    req,
                    &attempt_id,
                    attempt,
                    if retryable { "ambiguous" } else { "failed" },
                    Some(status.as_u16()),
                    Some(&message),
                    None,
                );
                if retryable && attempt < 3 {
                    tokio::time::sleep(std::time::Duration::from_millis(400 * attempt as u64))
                        .await;
                    continue;
                }
                return Err(NurError::Api {
                    status: status.as_u16(),
                    message,
                });
            }
            let response = super::gemini::parse_completion(&text)?.with_local_usage_estimate(req);
            self.record_attempt(
                req,
                &attempt_id,
                attempt,
                "succeeded",
                Some(status.as_u16()),
                None,
                response.id.as_deref(),
            );
            return Ok(response);
        }
        unreachable!("bounded OpenCode Gemini retry loop")
    }

    async fn create_opencode_gemini_stream(
        &self,
        req: &ResponseRequest,
        mut on_event: impl FnMut(StreamEvent),
        cancel: &tokio_util::sync::CancellationToken,
    ) -> Result<ApiResponse> {
        let model = req.model.strip_prefix("opencode-go/").unwrap_or(&req.model);
        let url = format!(
            "{}/models/{model}:streamGenerateContent?alt=sse",
            self.base_url.trim_end_matches('/')
        );
        let wrapped = super::gemini::build_body(req, "", model);
        let body = wrapped.get("request").cloned().unwrap_or_default();
        let attempt_id = format!("nur-{}", uuid_simple());

        for attempt in 1..=3 {
            self.record_attempt(req, &attempt_id, attempt, "started", None, None, None);
            let response = self
                .auth_headers(
                    self.http
                        .post(&url)
                        .header("Content-Type", "application/json")
                        .header("Accept", "text/event-stream")
                        .json(&body),
                )
                .send()
                .await;
            let response = match response {
                Ok(response) => response,
                Err(error) if attempt < 3 => {
                    self.record_attempt(
                        req,
                        &attempt_id,
                        attempt,
                        "ambiguous",
                        None,
                        Some(&error.to_string()),
                        None,
                    );
                    tokio::time::sleep(std::time::Duration::from_millis(300 * attempt as u64))
                        .await;
                    continue;
                }
                Err(error) => {
                    self.record_attempt(
                        req,
                        &attempt_id,
                        attempt,
                        "ambiguous",
                        None,
                        Some(&error.to_string()),
                        None,
                    );
                    return Err(NurError::transport(
                        "OpenCode Gemini stream connect failed",
                        &error,
                    ));
                }
            };
            let status = response.status();
            crate::api::limits::observe(status.as_u16(), response.headers());
            if !status.is_success() {
                let text = response.text().await.unwrap_or_default();
                let message = parse_error_message(&text).unwrap_or(text);
                let retryable = is_retryable_error(status.as_u16(), &message, true);
                self.record_attempt(
                    req,
                    &attempt_id,
                    attempt,
                    if retryable { "ambiguous" } else { "failed" },
                    Some(status.as_u16()),
                    Some(&message),
                    None,
                );
                if retryable && attempt < 3 {
                    tokio::time::sleep(std::time::Duration::from_millis(400 * attempt as u64))
                        .await;
                    continue;
                }
                return Err(NurError::Api {
                    status: status.as_u16(),
                    message,
                });
            }

            let mut stream = response.bytes_stream();
            let mut parser = super::sse::SseParser::new();
            let mut accumulator = super::gemini::GeminiAccumulator::new();
            loop {
                let chunk = tokio::select! {
                    _ = cancel.cancelled() => return Err(NurError::Interrupted),
                    chunk = stream.next() => chunk,
                };
                let Some(chunk) = chunk else {
                    if let Some(data) = parser.finish() {
                        drain_gemini_frame(&data, &mut accumulator, &mut on_event);
                    }
                    break;
                };
                let chunk = chunk.map_err(|error| {
                    NurError::transport("OpenCode Gemini stream interrupted", &error)
                })?;
                for data in parser.push(&chunk) {
                    drain_gemini_frame(&data, &mut accumulator, &mut on_event);
                }
            }

            let value = accumulator.into_response_value();
            let response: ApiResponse = serde_json::from_value(value)
                .map_err(|error| NurError::Other(format!("map OpenCode Gemini reply: {error}")))?;
            let response = response.with_local_usage_estimate(req);
            self.record_attempt(
                req,
                &attempt_id,
                attempt,
                "succeeded",
                Some(status.as_u16()),
                None,
                response.id.as_deref(),
            );
            on_event(StreamEvent::Completed(response.clone()));
            return Ok(response);
        }
        unreachable!("bounded OpenCode Gemini stream retry loop")
    }

    /// Non-streaming Gemini Cloud Code call (`v1internal:generateContent`).
    async fn create_gemini_cloudcode(&self, req: &ResponseRequest) -> Result<ApiResponse> {
        let mut project = self.gemini_project_id()?;
        let model = crate::providers::normalize_antigravity_model_id(&req.model);
        let url = format!(
            "{}/v1internal:generateContent",
            self.base_url.trim_end_matches('/')
        );
        let mut attempt = 0u32;
        let mut oauth_refreshed = false;
        let mut reonboarded = false;
        loop {
            attempt += 1;
            let body = super::gemini::build_body(req, &project, &model);
            let res = self
                .auth_headers(
                    self.http
                        .post(&url)
                        .header("Content-Type", "application/json")
                        .json(&body),
                )
                .send()
                .await;
            let res = match res {
                Ok(r) => r,
                Err(e) if attempt < 4 => {
                    tokio::time::sleep(std::time::Duration::from_millis(300 * attempt as u64))
                        .await;
                    let _ = e;
                    continue;
                }
                Err(e) => return Err(NurError::transport("request failed", &e)),
            };
            let status = res.status();
            crate::api::limits::observe(status.as_u16(), res.headers());
            let text = res.text().await.unwrap_or_default();
            if !status.is_success() {
                if status.as_u16() == 401 && !oauth_refreshed && self.refresh_after_unauthorized() {
                    oauth_refreshed = true;
                    continue;
                }
                let message = parse_error_message(&text).unwrap_or(text);
                // Free-tier managed project not activated / stale → re-onboard once.
                if !reonboarded && is_cloudcode_private_api_error(status.as_u16(), &message) {
                    reonboarded = true;
                    match self.reonboard_cloudcode_project() {
                        Ok(new_project) => {
                            project = new_project;
                            continue;
                        }
                        Err(e) => {
                            return Err(NurError::Api {
                                status: status.as_u16(),
                                message: format_cloud_code_403(
                                    &message,
                                    &project,
                                    Some(&e.to_string()),
                                ),
                            });
                        }
                    }
                }
                if is_retryable_error(status.as_u16(), &message, false)
                    && !self.defer_to_key_rotation(status.as_u16())
                    && attempt < 4
                {
                    let backoff = std::time::Duration::from_millis(
                        300 * (1 << (attempt - 1)) + rand_jitter(),
                    );
                    tokio::time::sleep(backoff).await;
                    continue;
                }
                let message = if is_cloudcode_private_api_error(status.as_u16(), &message) {
                    format_cloud_code_403(&message, &project, None)
                } else {
                    message
                };
                return Err(NurError::Api {
                    status: status.as_u16(),
                    message,
                });
            }
            return super::gemini::parse_completion(&text);
        }
    }

    /// Streaming Gemini Cloud Code call (`v1internal:streamGenerateContent?alt=sse`).
    async fn create_gemini_cloudcode_stream(
        &self,
        req: &ResponseRequest,
        mut on_event: impl FnMut(StreamEvent),
        cancel: &tokio_util::sync::CancellationToken,
    ) -> Result<ApiResponse> {
        let mut project = self.gemini_project_id()?;
        let model = crate::providers::normalize_antigravity_model_id(&req.model);
        let url = format!(
            "{}/v1internal:streamGenerateContent?alt=sse",
            self.base_url.trim_end_matches('/')
        );
        let mut attempt = 0u32;
        let mut oauth_refreshed = false;
        let mut reonboarded = false;

        loop {
            attempt += 1;
            let body = super::gemini::build_body(req, &project, &model);
            let res = match self
                .auth_headers(
                    self.http
                        .post(&url)
                        .header("Content-Type", "application/json")
                        .header("Accept", "text/event-stream")
                        .json(&body),
                )
                .send()
                .await
            {
                Ok(r) => r,
                Err(e) => {
                    if attempt < 3 {
                        tokio::time::sleep(std::time::Duration::from_millis(400 * attempt as u64))
                            .await;
                        continue;
                    }
                    return Err(NurError::transport(
                        &format!("Cloud Code stream connect failed after {attempt} attempts"),
                        &e,
                    ));
                }
            };

            let status = res.status();
            crate::api::limits::observe(status.as_u16(), res.headers());
            if !status.is_success() {
                if status.as_u16() == 401 && !oauth_refreshed && self.refresh_after_unauthorized() {
                    oauth_refreshed = true;
                    continue;
                }
                let body_text = res.text().await.unwrap_or_default();
                let msg = parse_error_message(&body_text).unwrap_or(body_text);
                if !reonboarded && is_cloudcode_private_api_error(status.as_u16(), &msg) {
                    reonboarded = true;
                    match self.reonboard_cloudcode_project() {
                        Ok(new_project) => {
                            project = new_project;
                            continue;
                        }
                        Err(e) => {
                            return Err(NurError::Api {
                                status: status.as_u16(),
                                message: format_cloud_code_403(
                                    &msg,
                                    &project,
                                    Some(&e.to_string()),
                                ),
                            });
                        }
                    }
                }
                if is_retryable_error(status.as_u16(), &msg, false) && attempt < 3 {
                    let backoff = std::time::Duration::from_millis(500 * (1 << (attempt - 1)));
                    tokio::time::sleep(backoff).await;
                    continue;
                }
                let msg = if is_cloudcode_private_api_error(status.as_u16(), &msg) {
                    format_cloud_code_403(&msg, &project, None)
                } else {
                    msg
                };
                return Err(NurError::Api {
                    status: status.as_u16(),
                    message: msg,
                });
            }

            let mut stream = res.bytes_stream();
            let mut parser = super::sse::SseParser::new();
            let mut acc = super::gemini::GeminiAccumulator::new();

            loop {
                let chunk = tokio::select! {
                    _ = cancel.cancelled() => return Err(NurError::Interrupted),
                    c = stream.next() => c,
                };
                let Some(chunk) = chunk else {
                    if let Some(data) = parser.finish() {
                        drain_gemini_frame(&data, &mut acc, &mut on_event);
                    }
                    break;
                };
                let chunk = match chunk {
                    Ok(c) => c,
                    Err(e) => return Err(NurError::transport("stream interrupted", &e)),
                };
                for data in parser.push(&chunk) {
                    drain_gemini_frame(&data, &mut acc, &mut on_event);
                }
            }

            let value = acc.into_response_value();
            let resp: ApiResponse = serde_json::from_value(value)
                .map_err(|e| NurError::Other(format!("Cloud Code stream map failed: {e}")))?;
            on_event(StreamEvent::Completed(resp.clone()));
            return Ok(resp);
        }
    }
}

/// Parse one Cloud Code SSE `data:` payload and fold it into the accumulator,
/// emitting any text delta live.
fn drain_gemini_frame(
    data: &str,
    acc: &mut super::gemini::GeminiAccumulator,
    on_event: &mut impl FnMut(StreamEvent),
) {
    let trimmed = data.trim();
    if trimmed.is_empty() || trimmed == "[DONE]" {
        return;
    }
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(trimmed) {
        if let Some(delta) = acc.push_frame(&v) {
            on_event(StreamEvent::TextDelta(delta));
        }
    }
}

fn handle_sse_json(
    v: &serde_json::Value,
    on_event: &mut impl FnMut(StreamEvent),
    final_response: &mut Option<ApiResponse>,
    streamed_items: &mut Vec<super::types::OutputItem>,
) -> Result<()> {
    let type_ = v.get("type").and_then(|t| t.as_str()).unwrap_or("");
    if type_.ends_with("output_text.delta") {
        if let Some(d) = v.get("delta").and_then(|d| d.as_str()) {
            on_event(StreamEvent::TextDelta(d.to_string()));
        }
    } else if type_.contains("reasoning") && type_.ends_with(".delta") {
        if let Some(d) = v.get("delta").and_then(|d| d.as_str()) {
            on_event(StreamEvent::ReasoningDelta(d.to_string()));
        }
    } else if type_ == "response.output_item.done" {
        // Codex / ChatGPT OAuth deliver the real output (messages + function_calls)
        // as streaming output_item.done events. `response.completed` often has
        // empty `output: []` and only carries id/usage — if we only parse
        // completed, tools silently disappear and the agent "only plans".
        if let Some(item_val) = v.get("item") {
            match serde_json::from_value::<super::types::OutputItem>(item_val.clone()) {
                Ok(super::types::OutputItem::Other) => {
                    // Unknown shape — keep raw for debugging later if needed.
                }
                Ok(item) => {
                    streamed_items.push(item);
                }
                Err(_) => {
                    // Tolerate partial/unrecognized items; completed may still help.
                }
            }
        }
    } else if type_ == "response.completed"
        || type_ == "response.done"
        || type_ == "response.incomplete"
    {
        if let Some(resp) = v.get("response") {
            let mut parsed: ApiResponse = serde_json::from_value(resp.clone())?;
            // Responses API signals truncation via `incomplete` event with reason max_output_tokens.
            // Surface it as status="length" so the agent loop can ask for continuation instead of
            // silently reporting a clipped answer.
            if type_ == "response.incomplete" {
                let reason = resp
                    .pointer("/incomplete_details/reason")
                    .and_then(|r| r.as_str())
                    .unwrap_or("");
                if reason.contains("max_output")
                    || reason.contains("length")
                    || parsed.status.as_deref() == Some("incomplete")
                {
                    parsed.status = Some("length".to_string());
                } else if parsed.status.is_none() {
                    parsed.status = Some("incomplete".to_string());
                }
            }
            // Prefer streamed items when completed.output is empty or thinner
            // (fewer tool calls) than what we already collected.
            if !streamed_items.is_empty() {
                let streamed_calls = count_tool_items(streamed_items);
                let completed_calls = count_tool_items(&parsed.output);
                if parsed.output.is_empty() || streamed_calls > completed_calls {
                    parsed.output = std::mem::take(streamed_items);
                } else {
                    streamed_items.clear();
                }
            }
            on_event(StreamEvent::Completed(parsed.clone()));
            *final_response = Some(parsed);
        }
    } else if type_ == "response.failed" || type_ == "error" {
        let msg = v
            .pointer("/response/error/message")
            .or_else(|| v.pointer("/error/message"))
            .or_else(|| v.get("message"))
            .and_then(|m| m.as_str())
            .unwrap_or("stream error")
            .to_string();
        return Err(NurError::Api {
            status: 0,
            message: msg,
        });
    }
    Ok(())
}

fn count_tool_items(items: &[super::types::OutputItem]) -> usize {
    items
        .iter()
        .filter(|i| {
            matches!(
                i,
                super::types::OutputItem::FunctionCall { .. }
                    | super::types::OutputItem::CustomToolCall { .. }
            )
        })
        .count()
}

/// ChatGPT/Codex (and some gateways) return SSE even when Content-Type is wrong.
fn body_looks_like_sse(body: &str) -> bool {
    let t = body.trim_start();
    t.starts_with("event:")
        || t.starts_with("data:")
        || t.starts_with(": ")
        || t.contains("\nevent:")
        || t.contains("\rdata:")
}

fn parse_success_body(body: &str, status: u16) -> Result<ApiResponse> {
    if body_looks_like_sse(body) {
        let mut noop = |_ev: StreamEvent| {};
        return consume_sse_text(body, &mut noop);
    }
    parse_response_body(body, status)
}

/// Drain a full SSE text body into text/reasoning deltas + final ApiResponse.
fn consume_sse_text(body: &str, on_event: &mut impl FnMut(StreamEvent)) -> Result<ApiResponse> {
    let mut parser = super::sse::SseParser::new();
    let mut events = parser.push(body.as_bytes());
    // Flush trailing event if the body lacked a final blank line.
    events.extend(parser.finish());
    let mut final_response: Option<ApiResponse> = None;
    let mut streamed_items: Vec<super::types::OutputItem> = Vec::new();
    for data in events {
        if data.trim() == "[DONE]" {
            continue;
        }
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(&data) {
            handle_sse_json(&v, on_event, &mut final_response, &mut streamed_items)?;
        }
    }
    // If the stream closed after output_item.done but without completed, still
    // surface what we collected (rare, but better than total silence).
    if final_response.is_none() && !streamed_items.is_empty() {
        final_response = Some(ApiResponse {
            id: None,
            status: Some("completed".into()),
            model: None,
            output: streamed_items,
            usage: None,
            error: None,
            accounting: None,
        });
    }
    final_response.ok_or_else(|| {
        NurError::Other(
            "Codex/Responses SSE ended without response.completed (check auth and model)".into(),
        )
    })
}

/// Does this error text describe a *gateway-side* upstream failure rather than
/// a problem with the request we sent?
///
/// OpenCode Zen/Go proxy other vendors and surface their outages verbatim —
/// `Error from provider (Console Go): Upstream request failed` — usually with a
/// 400, which is otherwise a permanent "your request is wrong" status.
fn is_transient_upstream_message(message: &str) -> bool {
    let m = message.to_ascii_lowercase();
    // Permanent problems with OUR request also arrive wrapped in the gateway's
    // "Error from provider (...)" envelope. Retrying those burns four attempts
    // and then cascades the same broken request onto the next provider, which
    // rejects it identically. A validation marker vetoes transience.
    if has_permanent_marker(&m) {
        return false;
    }
    // Only phrases that actually name an upstream *failure*. The bare wrapper
    // ("error from provider", "provider error", "console go") is not evidence
    // of transience — it prefixes permanent errors just as often.
    const NEEDLES: &[&str] = &[
        "upstream request failed",
        "upstream error",
        "upstream failed",
        "upstream timeout",
        "upstream unavailable",
        "upstream connect",
        "temporarily unavailable",
    ];
    NEEDLES.iter().any(|n| m.contains(n))
}

/// Does this message describe a permanent problem with the request we sent?
///
/// Shared by the retry and failover paths so they cannot drift apart.
pub(crate) fn has_permanent_marker(lowercase_message: &str) -> bool {
    const PERMANENT: &[&str] = &[
        "tool_use",
        "tool_result",
        "tool call id",
        "tool call ids",
        "invalid_request",
        "invalid request",
        "unsupported parameter",
        "unsupported value",
        "max_tokens",
        "context length",
        "does not exist",
        "not found",
    ];
    PERMANENT.iter().any(|n| lowercase_message.contains(n))
}

/// Retry decision for one failed HTTP attempt.
///
/// `opencode_route` widens it to OpenCode's 4xx-wrapped upstream failures; for
/// every other provider the decision is exactly `is_retryable_status`.
fn is_retryable_error(status: u16, message: &str, opencode_route: bool) -> bool {
    ApiClient::is_retryable_status(status)
        || (opencode_route
            && matches!(status, 400 | 408 | 409 | 502 | 503 | 504)
            && is_transient_upstream_message(message))
}

/// True when a Cloud Code 403 indicates Private API / service not enabled
/// (managed free-tier not onboarded, or user GCP project missing the API).
fn is_cloudcode_private_api_error(status: u16, message: &str) -> bool {
    if status != 403 {
        return false;
    }
    let m = message.to_ascii_lowercase();
    m.contains("cloud code private api")
        || m.contains("has not been used in project")
        || m.contains("is disabled")
        || m.contains("service_disabled")
        || m.contains("precondition check failed")
        || (m.contains("not enabled") && m.contains("project"))
}

/// Human guidance for Cloud Code Private-API 403s.
///
/// Distinguishes:
/// - (a) free-tier managed companion project → needs `onboardUser` via `/login antigravity`
/// - (b) user GCP project (`GOOGLE_CLOUD_PROJECT`) → enable the API on that project
fn format_cloud_code_403(original: &str, project: &str, reonboard_err: Option<&str>) -> String {
    let env_project = crate::providers::explicit_google_cloud_project_from_env();
    let is_user_gcp = env_project
        .as_deref()
        .map(|p| p == project)
        .unwrap_or(false);

    let mut out = original.to_string();
    out.push_str("\n\n");
    if is_user_gcp {
        // (b) User-owned GCP project — API enablement is the fix.
        out.push_str(&format!(
            "Cloud Code API is not enabled on your GCP project '{project}'.\n\
             Enable it:\n\
               gcloud services enable cloudaicompanion.googleapis.com --project={project}\n\
             (Console: APIs & Services → enable Cloud Code / Gemini Code Assist for that project.)"
        ));
    } else {
        // (a) Free-tier / managed companion project — needs onboardUser.
        out.push_str(&format!(
            "Cloud Code Private API is not activated for managed project '{project}'.\n\
             This usually means free-tier onboardUser never completed (or the stored project is stale).\n\
             Fix: re-login Antigravity so setup can run onboardUser — `/login` → antigravity, \
             or `nur login antigravity` (or re-import from the Antigravity/Gemini CLI).\n\
             If you meant your own GCP project instead, set GOOGLE_CLOUD_PROJECT and enable \
             cloudaicompanion.googleapis.com there."
        ));
    }
    if let Some(e) = reonboard_err {
        out.push_str(&format!("\n\n(re-onboard also failed: {e})"));
    }
    out
}

fn parse_response_body(body: &str, status: u16) -> Result<ApiResponse> {
    let parsed: ApiResponse = serde_json::from_str(body).map_err(|e| {
        let snippet: String = body.chars().take(240).collect();
        NurError::Other(format!("failed to parse API response: {e}; body={snippet}"))
    })?;

    if let Some(err) = &parsed.error {
        return Err(NurError::Api {
            status,
            message: err
                .message
                .clone()
                .unwrap_or_else(|| "unknown API error".into()),
        });
    }

    Ok(parsed)
}

/// The provider's error message, with when its limit lifts when the body
/// says (`resets_in_seconds`, `resets_at`, `RetryInfo`), so the reset reaches
/// whoever reads the error (see `api::limits`).
fn parse_error_message(body: &str) -> Option<String> {
    let message = parse_error_text(body)?;
    Some(match crate::api::limits::body_note(body) {
        Some(note) if !message.contains("resets in") => format!("{message}{note}"),
        _ => message,
    })
}

fn parse_error_text(body: &str) -> Option<String> {
    // JSON error shapes first.
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(body) {
        if let Some(msg) = v
            .get("error")
            .and_then(|e| e.get("message"))
            .and_then(|m| m.as_str())
            .map(|s| s.to_string())
            .or_else(|| {
                v.get("message")
                    .and_then(|m| m.as_str())
                    .map(|s| s.to_string())
            })
            // `{"error": "…"}` with a bare string rather than an object —
            // Poolside answers a rejected key this way. Without this the whole
            // JSON blob was printed as the message.
            .or_else(|| {
                v.get("error")
                    .and_then(|e| e.as_str())
                    .filter(|s| !s.trim().is_empty())
                    .map(|s| s.to_string())
            })
        {
            return Some(msg);
        }
    }
    // RFC 7807 `application/problem+json` — `{type,title,status,detail}` with no
    // `error` or `message` key. Poolside serves this for Platform and
    // self-hosted deployments. Checked *after* the shapes above so no provider
    // that already parses keeps its message: this branch only ever replaces a
    // raw body dump.
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(body) {
        let field = |k: &str| v.get(k).and_then(|x| x.as_str()).filter(|s| !s.is_empty());
        if let Some(msg) = match (field("title"), field("detail")) {
            (Some(title), Some(detail)) => Some(format!("{title}: {detail}")),
            (Some(one), None) | (None, Some(one)) => Some(one.to_string()),
            (None, None) => None,
        } {
            return Some(msg);
        }
    }
    // SSE error event: extract last data: line's message if present.
    if body_looks_like_sse(body) {
        let mut parser = super::sse::SseParser::new();
        let mut events = parser.push(body.as_bytes());
        events.extend(parser.finish());
        for data in events.into_iter().rev() {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(&data) {
                if let Some(msg) = v
                    .pointer("/error/message")
                    .or_else(|| v.pointer("/response/error/message"))
                    .or_else(|| v.get("message"))
                    .and_then(|m| m.as_str())
                {
                    return Some(msg.to_string());
                }
            }
        }
    }
    None
}

fn rand_jitter() -> u64 {
    // Simple jitter without extra dep — use system time lower bits
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos() as u64 % 200)
        .unwrap_or(0)
}

fn uuid_simple() -> String {
    // Enough uniqueness for X-Request-Id without pulling uuid into this module's hot path.
    let n = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("{n:x}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_specific_chat_endpoint_is_exact() {
        assert_eq!(
            chat_completions_url("https://api.writer.com/v1/", "writer"),
            "https://api.writer.com/v1/chat"
        );
        assert_eq!(
            chat_completions_url("https://api.groq.com/openai/v1", "groq"),
            "https://api.groq.com/openai/v1/chat/completions"
        );
    }

    #[test]
    fn cursor_aux_requests_do_not_chain_the_resume_session() {
        let chat = std::sync::Arc::new(std::sync::Mutex::new(Default::default()));
        let mut req = ResponseRequest {
            model: "auto".into(),
            input: serde_json::json!([]),
            instructions: None,
            tools: None,
            tool_choice: None,
            store: None,
            include: None,
            reasoning: None,
            stream: Some(false),
            parallel_tool_calls: None,
            prompt_cache_key: None,
            max_output_tokens: None,
        };
        assert!(
            ApiClient::cursor_chat_chain(&chat, &req, false).is_none(),
            "aux create_response must not touch the conversation chain"
        );
        req.stream = Some(true);
        assert!(
            ApiClient::cursor_chat_chain(&chat, &req, false).is_some(),
            "stream:true non-stream entry (live resume test) still chains"
        );
        req.stream = Some(false);
        assert!(
            ApiClient::cursor_chat_chain(&chat, &req, true).is_some(),
            "streaming conversation always chains"
        );
    }

    /// Command Code: Claude ids must take the Anthropic Messages shape
    /// (bare and namespaced spellings both), everything else Chat Completions.
    #[test]
    fn commandcode_splits_claude_from_chat_completions() {
        assert_eq!(
            commandcode_style_for_model("claude-sonnet-4-6"),
            ApiStyle::AnthropicMessages
        );
        assert_eq!(
            commandcode_style_for_model("anthropic/claude-opus-4-8"),
            ApiStyle::AnthropicMessages
        );
        assert_eq!(
            commandcode_style_for_model("Claude-Sonnet-4-6"),
            ApiStyle::AnthropicMessages
        );
        assert_eq!(
            commandcode_style_for_model("deepseek/deepseek-v4-flash"),
            ApiStyle::ChatCompletions
        );
        assert_eq!(
            commandcode_style_for_model("minimax-m3"),
            ApiStyle::ChatCompletions
        );
        assert_eq!(
            commandcode_style_for_model("kimi-k3"),
            ApiStyle::ChatCompletions
        );
        assert_eq!(
            commandcode_style_for_model("gpt-5.5"),
            ApiStyle::ChatCompletions
        );
        assert_eq!(
            commandcode_style_for_model("gemini-3-flash"),
            ApiStyle::ChatCompletions
        );
    }

    #[test]
    fn opencode_selects_the_documented_protocol_per_model() {
        assert_eq!(
            opencode_style_for_model("claude-sonnet-5"),
            ApiStyle::AnthropicMessages
        );
        assert_eq!(opencode_style_for_model("gpt-5.6"), ApiStyle::Responses);
        assert_eq!(
            opencode_style_for_model("opencode-go/gpt-5.6"),
            ApiStyle::Responses
        );
        assert_eq!(opencode_style_for_model("grok-4.5"), ApiStyle::Responses);
        assert_eq!(
            opencode_style_for_model("qwen3.7-max"),
            ApiStyle::AnthropicMessages
        );
        assert_eq!(
            opencode_style_for_model("kimi-k3"),
            ApiStyle::ChatCompletions
        );
        assert!(is_opencode_gemini_model("opencode", "gemini-3.6-flash"));
        assert!(!is_opencode_gemini_model("google", "gemini-3.6-flash"));

        let mut zen =
            ApiClient::for_provider(crate::providers::OPENCODE_ZEN_BASE_URL, "k", "opencode")
                .unwrap();
        zen.style = ApiStyle::ChatCompletions;
        assert_eq!(
            zen.routed_for_model("claude-sonnet-5").style,
            ApiStyle::AnthropicMessages
        );
    }

    /// Ways an OpenCode Gemini request reached a dead path (an HTML 404):
    /// Gemini skipped routing and used the configured base verbatim, Go's
    /// Gemini was forced to Zen, and `/zen/go/v1` has no Gemini route. Also:
    /// a custom (non-opencode.ai) base is still used as given.
    #[test]
    fn opencode_gemini_takes_googles_route_on_zen_and_go() {
        use crate::providers::{OPENCODE_GO_GOOGLE_BASE_URL, OPENCODE_ZEN_GOOGLE_BASE_URL};
        let go = ApiClient::for_provider(crate::providers::OPENCODE_GO_BASE_URL, "k", "opencode")
            .unwrap();
        assert_eq!(
            go.routed_for_model("gemini-4-argon").base_url,
            OPENCODE_GO_GOOGLE_BASE_URL
        );
        assert_eq!(
            go.routed_for_model("gemini-3.6-flash").base_url,
            OPENCODE_ZEN_GOOGLE_BASE_URL
        );
        assert_eq!(
            go.routed_for_model("claude-sonnet-5").base_url,
            crate::providers::OPENCODE_ZEN_BASE_URL
        );
        let typed = ApiClient::for_provider("https://opencode.ai/go/v1", "k", "opencode").unwrap();
        assert_eq!(
            typed.routed_for_model("gemini-4-argon").base_url,
            OPENCODE_GO_GOOGLE_BASE_URL
        );
        let zen = ApiClient::for_provider(crate::providers::OPENCODE_ZEN_BASE_URL, "k", "opencode")
            .unwrap();
        assert_eq!(
            zen.routed_for_model("gemini-4-argon").base_url,
            OPENCODE_ZEN_GOOGLE_BASE_URL
        );
        let proxy = ApiClient::for_provider("https://proxy.example/v1", "k", "opencode").unwrap();
        assert_eq!(
            proxy.routed_for_model("gemini-4-argon").base_url,
            "https://proxy.example/v1"
        );
    }

    #[test]
    fn opencode_free_models_leave_the_go_host() {
        let go = ApiClient::for_provider(crate::providers::OPENCODE_GO_BASE_URL, "k", "opencode")
            .unwrap();
        let zen = crate::providers::OPENCODE_ZEN_BASE_URL.trim_end_matches('/');
        for id in [
            "ox-alpha-free",
            "opencode-go/ox-alpha-free",
            "big-pickle",
            "mimo-v2.5-free",
            "deepseek-v4-flash-free",
        ] {
            let routed = go.routed_for_model(id);
            assert_eq!(routed.base_url, zen, "{id} must leave /zen/go/v1");
        }
        let paid = go.routed_for_model("kimi-k3");
        assert_eq!(
            paid.base_url,
            crate::providers::OPENCODE_GO_BASE_URL.trim_end_matches('/')
        );
        let grok = go.routed_for_model("grok-4.5");
        assert_eq!(
            grok.base_url,
            crate::providers::OPENCODE_GO_BASE_URL.trim_end_matches('/')
        );
    }

    /// End to end through the real client: Command Code keeps one host for all
    /// models and only flips the wire shape, Claude to `/messages`, the rest to
    /// `/chat/completions`.
    #[test]
    fn commandcode_routing_keeps_one_host_and_flips_only_the_style() {
        // Callers set the catalog style via `with_style` after for_provider
        // (the bare client defaults to Responses).
        let cc =
            ApiClient::for_provider(crate::providers::COMMANDCODE_BASE_URL, "k", "commandcode")
                .unwrap()
                .with_style(ApiStyle::ChatCompletions);
        assert_eq!(cc.style, ApiStyle::ChatCompletions, "catalog style is CC");
        let claude = cc.routed_for_model("claude-sonnet-4-6");
        assert_eq!(claude.style, ApiStyle::AnthropicMessages);
        assert_eq!(
            claude.base_url,
            crate::providers::COMMANDCODE_BASE_URL.trim_end_matches('/'),
            "Claude stays on the same host — /messages is derived from it"
        );
        let open = cc.routed_for_model("deepseek/deepseek-v4-flash");
        assert_eq!(open.style, ApiStyle::ChatCompletions);
        assert_eq!(open.base_url, cc.base_url);
    }

    /// A zhipu OAuth session minted for the China bigmodel route must override
    /// the catalog's z.ai host - the bigmodel token is rejected by z.ai.
    #[test]
    fn zhipu_bigmodel_session_overrides_the_host() {
        let client = ApiClient::for_provider(
            crate::providers::ZHIPU_CODING_BASE_URL,
            "zcode-token",
            "zhipu",
        )
        .unwrap();
        assert_eq!(client.base_url, crate::providers::ZHIPU_CODING_BASE_URL);
        let client = ApiClient {
            oauth: Some(crate::auth::OAuthRequestContext {
                account_id: None,
                is_fedramp: false,
                project_id: None,
                base_url: Some("https://open.bigmodel.cn/api/coding/paas/v4".into()),
            }),
            ..client
        };
        let routed = client.with_style(ApiStyle::ChatCompletions);
        assert_eq!(
            routed.base_url,
            "https://open.bigmodel.cn/api/coding/paas/v4"
        );

        // A zai-routed (or context-less) session keeps the catalog host.
        let plain = ApiClient::for_provider(
            crate::providers::ZHIPU_CODING_BASE_URL,
            "zcode-token",
            "zhipu",
        )
        .unwrap()
        .with_style(ApiStyle::ChatCompletions);
        assert_eq!(plain.base_url, crate::providers::ZHIPU_CODING_BASE_URL);
    }

    /// A Command Code OAuth-shaped session (browser sign-in) must never dress
    /// the Anthropic route up as a first-party Claude Code session — no Claude
    /// Code identity block in the system prompt, no OAuth betas, Bearer auth.
    #[test]
    fn commandcode_never_presents_claude_code_identity() {
        let cc = ApiClient::for_provider(
            crate::providers::COMMANDCODE_BASE_URL,
            "cc_studio_key",
            "commandcode",
        )
        .unwrap();
        assert!(!cc.anthropic_body_is_claude_oauth());
        let cc_oauth_session = ApiClient::for_provider(
            crate::providers::COMMANDCODE_BASE_URL,
            "cc_studio_key",
            "commandcode",
        )
        .unwrap();
        let cc_oauth_session = ApiClient {
            oauth: Some(crate::auth::OAuthRequestContext::default()),
            ..cc_oauth_session
        };
        assert!(
            !cc_oauth_session.anthropic_body_is_claude_oauth(),
            "even an OAuth-shaped stored session stays a gateway client"
        );

        // First-party Anthropic OAuth keeps the identity path.
        let anthropic = ApiClient::for_provider(
            "https://api.anthropic.com/v1",
            "sk-ant-oat01-example",
            "anthropic",
        )
        .unwrap();
        assert!(anthropic.anthropic_body_is_claude_oauth());
    }

    #[test]
    fn chatgpt_oauth_responses_requires_streaming_for_subagents() {
        let mut oauth = ApiClient::new("https://chatgpt.com/backend-api/codex", "token").unwrap();
        oauth.provider_id = "openai".into();
        oauth.oauth = Some(crate::auth::OAuthRequestContext::default());
        oauth.style = ApiStyle::Responses;
        assert!(oauth.requires_streaming_responses());
        let request = ResponseRequest {
            model: "gpt-test".into(),
            input: serde_json::json!([]),
            instructions: None,
            tools: None,
            tool_choice: None,
            store: Some(false),
            include: None,
            reasoning: None,
            stream: Some(false),
            parallel_tool_calls: None,
            prompt_cache_key: None,
            max_output_tokens: Some(8_192),
        };
        let oauth_wire = oauth.response_request_for_wire(&request);
        assert_eq!(
            oauth_wire.stream,
            Some(true),
            "the actual OAuth Responses wire request must force stream=true"
        );
        assert_eq!(
            oauth_wire.max_output_tokens, None,
            "the ChatGPT/Codex inference route rejects max_output_tokens"
        );

        let mut api_key = ApiClient::new("https://api.openai.com/v1", "sk-test").unwrap();
        api_key.provider_id = "openai".into();
        api_key.style = ApiStyle::Responses;
        assert!(
            !api_key.requires_streaming_responses(),
            "API-key OpenAI honors the user's stream preference"
        );
        let api_key_wire = api_key.response_request_for_wire(&request);
        assert_eq!(api_key_wire.stream, Some(false));
        assert_eq!(
            api_key_wire.max_output_tokens,
            Some(8_192),
            "the public OpenAI Responses API supports max_output_tokens"
        );

        oauth.style = ApiStyle::ChatCompletions;
        assert!(!oauth.requires_streaming_responses());
    }

    #[test]
    fn responses_output_limit_compatibility_failure_is_narrow_and_remembered() {
        assert!(rejects_output_limit_parameter(
            "Unsupported parameter: 'max_output_tokens'."
        ));
        assert!(rejects_output_limit_parameter(
            "max_output_tokens is not supported with this model"
        ));
        assert!(rejects_output_limit_parameter(
            "Unknown parameter: max_completion_tokens"
        ));
        assert!(rejects_output_limit_parameter(
            "generationConfig.maxOutputTokens is not supported"
        ));
        assert!(rejects_output_limit_parameter(
            "max_tokens: extra inputs are not permitted"
        ));
        assert!(!rejects_output_limit_parameter(
            "max_tokens must be positive"
        ));
        assert!(!rejects_output_limit_parameter(
            "upstream provider unavailable"
        ));

        let client = ApiClient::for_provider(
            "https://strict-responses.example.test/v1",
            "key",
            "strict-test",
        )
        .unwrap()
        .with_style(ApiStyle::Responses);
        assert!(client.supports_output_limit("strict-model"));
        mark_output_limit_unsupported(
            "strict-test",
            "https://strict-responses.example.test/v1",
            "strict-model",
        );
        assert!(!client.supports_output_limit("strict-model"));
        let request = ResponseRequest {
            model: "strict-model".into(),
            input: serde_json::json!([]),
            instructions: None,
            tools: None,
            tool_choice: None,
            store: None,
            include: None,
            reasoning: None,
            stream: None,
            parallel_tool_calls: None,
            prompt_cache_key: None,
            max_output_tokens: Some(4_096),
        };
        assert_eq!(
            client.response_request_for_wire(&request).max_output_tokens,
            None
        );
        assert!(client.supports_output_limit("different-model"));
    }

    /// One session history carrying every vendor-only field nur keeps (from a
    /// DeepSeek turn, a Gemini call, an OpenAI reasoning item made on another
    /// account) must reach each catalog provider's wire with none of the
    /// fields that protocol does not declare. The reported failure was OpenAI
    /// rejecting `input[8].reasoning_content` after a DeepSeek turn.
    #[test]
    fn every_catalog_provider_gets_history_without_foreign_fields() {
        let request = ResponseRequest {
            model: "test-model".into(),
            input: serde_json::json!([
                {"role": "user", "content": [{"type": "input_text", "text": "go",
                                              "cache_control": {"type": "ephemeral"}}]},
                {"type": "reasoning", "id": "rs_1", "summary": [], "encrypted_content": "blob",
                 "nur_origin": "openai|https://chatgpt.com/backend-api/codex|oauth"},
                {"role": "assistant", "phase": "commentary", "reasoning_content": "Need a file.",
                 "content": [{"type": "output_text", "text": "Checking."}]},
                // Kimi-style id, arguments left as an object by a gateway.
                {"type": "function_call", "id": "toolu_01", "call_id": "functions.read_file:0",
                 "name": "read_file", "arguments": {"path": "a.rs"},
                 "thought_signature": "sig", "status": "completed"},
                {"type": "function_call_output", "call_id": "functions.read_file:0",
                 "output": "fn main() {}", "thought_signature": "sig", "status": "completed"},
                {"role": "assistant", "reasoning_content": "Done thinking.",
                 "content": [{"type": "output_text", "text": "Done."}]},
                {"role": "user", "content": "next"},
            ]),
            instructions: Some("system".into()),
            tools: None,
            tool_choice: None,
            store: Some(false),
            include: None,
            reasoning: None,
            stream: None,
            parallel_tool_calls: None,
            prompt_cache_key: None,
            max_output_tokens: None,
        };
        // Keys the Responses input schema declares, per item type.
        let declared = |item: &serde_json::Value| -> &'static [&'static str] {
            match item.get("type").and_then(|t| t.as_str()) {
                None | Some("message") => &["type", "role", "content", "phase"],
                Some("function_call") => &["type", "call_id", "name", "arguments"],
                Some("function_call_output") => &["type", "call_id", "output"],
                Some("reasoning") => &["type", "id", "summary", "encrypted_content"],
                Some(other) => panic!("unexpected item type {other}"),
            }
        };
        use super::super::wire_ids::{fit, IdRule};
        let key_kind = |item: &serde_json::Value| -> &'static str {
            match item.get("type").and_then(|t| t.as_str()) {
                Some("function_call") => "function_call",
                Some("function_call_output") => "function_call_output",
                _ => "other",
            }
        };
        for provider in crate::providers::PROVIDERS {
            let mut client = ApiClient::new(provider.base_url, "test-key").unwrap();
            client.provider_id = provider.id.into();
            client.style = provider.style;
            let route_request = client.request_for_route(&request);
            let req = route_request.as_ref();
            let body = match provider.style {
                ApiStyle::Responses => {
                    serde_json::to_value(client.response_request_for_wire(req)).unwrap()
                }
                ApiStyle::ChatCompletions => {
                    super::super::chat::build_body_for_provider(req, false, provider.id)
                }
                ApiStyle::AnthropicMessages => {
                    super::super::anthropic::build_body_with_oauth(req, false, false)
                }
                ApiStyle::GeminiCloudCode => {
                    super::super::gemini::build_body(req, "project", &req.model)
                }
            };
            let text = body.to_string();
            // nur adds its own prompt-cache breakpoints on Anthropic only, and
            // Perplexity's Agent API pairs a thinking model's call and output
            // through `thought_signature` (perplexity.rs keeps it on purpose).
            let mut never = vec!["nur_origin"];
            if provider.style != ApiStyle::AnthropicMessages {
                never.push("cache_control");
            }
            if provider.id != "perplexity" {
                never.push("thought_signature");
            }
            for field in never {
                assert!(
                    !text.contains(field),
                    "{} sent `{field}`: {text}",
                    provider.id
                );
            }
            assert!(
                text.contains("a.rs"),
                "{} lost the call's arguments: {text}",
                provider.id
            );
            // The call and its output carry the same id, one the vendor accepts.
            let kimi_id = "functions.read_file:0";
            let expected_id = match provider.style {
                ApiStyle::AnthropicMessages => Some(fit(kimi_id, IdRule::Anthropic)),
                ApiStyle::ChatCompletions => Some(fit(
                    kimi_id,
                    IdRule::for_chat(provider.id, provider.base_url),
                )),
                ApiStyle::Responses if provider.id == "perplexity" => {
                    Some(fit(kimi_id, IdRule::Anthropic))
                }
                ApiStyle::Responses => Some(fit(kimi_id, IdRule::Openai)),
                ApiStyle::GeminiCloudCode => None,
            };
            if let Some(id) = expected_id {
                assert_eq!(
                    text.matches(&format!("\"{id}\"")).count(),
                    2,
                    "{} did not pair call and output on `{id}`: {text}",
                    provider.id
                );
            }
            if provider.style != ApiStyle::ChatCompletions {
                // Chat Completions is the one protocol where DeepSeek/Kimi
                // thinking mode needs it replayed (chat.rs decides per route).
                assert!(
                    !text.contains("reasoning_content"),
                    "{} sent reasoning_content: {text}",
                    provider.id
                );
            }
            if provider.style != ApiStyle::Responses {
                assert!(
                    !text.contains("encrypted_content"),
                    "{}: {text}",
                    provider.id
                );
                continue;
            }
            for item in body["input"].as_array().unwrap() {
                let allowed = declared(item);
                // Perplexity's Agent API declares these two on call items.
                let perplexity_extra = provider.id == "perplexity"
                    && matches!(key_kind(item), "function_call" | "function_call_output");
                for key in item.as_object().unwrap().keys() {
                    let extra =
                        perplexity_extra && matches!(key.as_str(), "thought_signature" | "name");
                    assert!(
                        extra || allowed.contains(&key.as_str()),
                        "{} sent undeclared `{key}` on {item}",
                        provider.id
                    );
                }
                assert!(
                    item.get("phase").is_none() || provider.base_url.contains("api.openai.com"),
                    "{} sent `phase`, which only OpenAI declares",
                    provider.id
                );
                assert_ne!(
                    item["type"], "reasoning",
                    "{} replayed reasoning made on another account",
                    provider.id
                );
                if item["type"] == "function_call" {
                    assert!(item["arguments"].is_string(), "{}: {item}", provider.id);
                }
            }
        }
    }

    #[test]
    fn every_catalog_provider_uses_only_its_protocol_native_output_limit() {
        let request = ResponseRequest {
            model: "test-model".into(),
            input: serde_json::json!([]),
            instructions: None,
            tools: None,
            tool_choice: None,
            store: None,
            include: None,
            reasoning: None,
            stream: None,
            parallel_tool_calls: None,
            prompt_cache_key: None,
            max_output_tokens: Some(2_048),
        };

        for provider in crate::providers::PROVIDERS {
            let mut client = ApiClient::new(provider.base_url, "test-key").unwrap();
            client.provider_id = provider.id.into();
            client.style = provider.style;
            let route_request = client.request_for_route(&request);
            match provider.style {
                ApiStyle::Responses => {
                    let body = serde_json::to_value(
                        client.response_request_for_wire(route_request.as_ref()),
                    )
                    .unwrap();
                    assert_eq!(
                        body.get("max_output_tokens")
                            .and_then(|value| value.as_u64()),
                        Some(2_048),
                        "{} Responses request lost its native output limit",
                        provider.id
                    );
                    assert!(
                        body.get("max_tokens").is_none(),
                        "{} leaked max_tokens",
                        provider.id
                    );
                    assert!(
                        body.get("max_completion_tokens").is_none(),
                        "{} leaked max_completion_tokens",
                        provider.id
                    );
                }
                ApiStyle::ChatCompletions => {
                    let body = super::super::chat::build_body_for_provider(
                        route_request.as_ref(),
                        false,
                        provider.id,
                    );
                    let expected = if matches!(provider.id, "openai" | "openai-cc" | "xai") {
                        "max_completion_tokens"
                    } else {
                        "max_tokens"
                    };
                    assert_eq!(
                        body.get(expected).and_then(|value| value.as_u64()),
                        Some(2_048),
                        "{} chat request used the wrong output-limit field",
                        provider.id
                    );
                    assert!(
                        body.get("max_output_tokens").is_none(),
                        "{} leaked the internal Responses field into Chat Completions",
                        provider.id
                    );
                }
                ApiStyle::AnthropicMessages => {
                    let body = super::super::anthropic::build_body_with_oauth(
                        route_request.as_ref(),
                        false,
                        false,
                    );
                    assert_eq!(body["max_tokens"], serde_json::json!(2_048));
                    assert!(body.get("max_output_tokens").is_none());
                }
                ApiStyle::GeminiCloudCode => {
                    assert_eq!(
                        route_request.max_output_tokens, None,
                        "{} must rely on the managed route's provider default",
                        provider.id
                    );
                }
            }
        }
    }

    #[test]
    fn input_video_is_downgraded_for_non_meta_providers() {
        let mk = || {
            serde_json::json!([{
                "role": "user",
                "content": [
                    {"type": "input_text", "text": "look"},
                    {"type": "input_video", "video_url": "data:video/mp4;base64,AAAA"},
                    {"type": "input_image", "image_url": "data:image/png;base64,BBBB"},
                ]
            }])
        };
        // Meta keeps the native input_video part untouched.
        let mut meta = mk();
        sanitize_media_for_provider(&mut meta, "meta");
        assert_eq!(meta[0]["content"][1]["type"], "input_video");

        // OpenAI (and every other Responses provider) gets a text placeholder,
        // and the image survives.
        let mut openai = mk();
        sanitize_media_for_provider(&mut openai, "openai");
        assert_eq!(openai[0]["content"][1]["type"], "input_text");
        assert!(openai[0]["content"][1]["text"]
            .as_str()
            .unwrap()
            .contains("extract_frames"));
        assert_eq!(openai[0]["content"][2]["type"], "input_image");
    }

    #[test]
    fn opencode_route_is_detected_by_provider_or_base_url() {
        let zen = ApiClient::for_provider("https://opencode.ai/zen/v1", "k", "opencode").unwrap();
        assert!(zen.is_opencode_route());
        let go = ApiClient::for_provider(crate::providers::OPENCODE_GO_BASE_URL, "k", "opencode")
            .unwrap();
        assert!(go.is_opencode_route());
        // A custom endpoint pointed at OpenCode still counts…
        let custom =
            ApiClient::for_provider("https://opencode.ai/zen/go/v1", "k", "custom").unwrap();
        assert!(custom.is_opencode_route());
        // …and an unrelated provider never does.
        let other = ApiClient::for_provider("https://api.openai.com/v1", "k", "openai").unwrap();
        assert!(!other.is_opencode_route());
    }

    #[test]
    fn upstream_gateway_failures_are_retryable_only_on_the_opencode_route() {
        // The exact shape OpenCode Go returns when the vendor behind it fails.
        let msg = "Error from provider (Console Go): Upstream request failed";
        assert!(is_retryable_error(400, msg, true));
        assert!(
            !is_retryable_error(400, msg, false),
            "must not widen 400 retries for other providers"
        );
        // A genuine bad request never retries, on any route.
        for route in [true, false] {
            assert!(!is_retryable_error(
                400,
                "invalid_request_error: unknown model",
                route
            ));
            assert!(!is_retryable_error(404, "not found", route));
            assert!(!is_retryable_error(401, "invalid api key", route));
        }
        // Status-based retries are identical on both routes.
        for status in [429u16, 500, 502, 503, 504] {
            assert!(is_retryable_error(status, "whatever", false));
            assert!(is_retryable_error(status, "whatever", true));
        }
    }

    #[test]
    fn transient_upstream_message_matching_is_case_insensitive_and_narrow() {
        assert!(is_transient_upstream_message(
            "ERROR FROM PROVIDER (Console Go): UPSTREAM REQUEST FAILED"
        ));
        assert!(is_transient_upstream_message("upstream timeout"));
        assert!(!is_transient_upstream_message(
            "messages: text content blocks must be non-empty"
        ));
        assert!(!is_transient_upstream_message("model not found"));
    }

    #[test]
    fn text_only_capability_is_scoped_to_the_actual_base_url() {
        let provider = "custom-endpoint-test";
        let model = "same-model";
        let text_only_url = "https://text-only.example.test/v1/";
        let vision_url = "https://vision.example.test/v1";

        mark_text_only(provider, text_only_url, model);

        assert!(endpoint_is_text_only(
            provider,
            "https://text-only.example.test/v1",
            model
        ));
        assert!(!endpoint_is_text_only(provider, vision_url, model));
    }

    /// The shape Poolside's inference endpoint actually returns for a rejected
    /// key: `error` is a bare string, not the usual `{message: …}` object.
    #[test]
    fn string_valued_error_fields_are_unwrapped() {
        assert_eq!(
            parse_error_message(r#"{"error":"please check the api-key you provided"}"#).as_deref(),
            Some("please check the api-key you provided")
        );
        // The object form still takes precedence where both could apply.
        assert_eq!(
            parse_error_message(r#"{"error":{"message":"structured"}}"#).as_deref(),
            Some("structured")
        );
        // An empty string is not a message.
        assert_eq!(parse_error_message(r#"{"error":"  "}"#), None);
    }

    /// Poolside documents RFC 7807 `problem+json` for the Platform and
    /// self-hosted deployments — neither an `error` object nor a `message` key,
    /// so before this it surfaced as a raw JSON blob in the error line.
    #[test]
    fn problem_json_errors_are_readable() {
        assert_eq!(
            parse_error_message(
                r#"{"type":"about:blank","title":"Forbidden","status":403,"detail":"API key is not valid"}"#
            )
            .as_deref(),
            Some("Forbidden: API key is not valid")
        );
        // Either field alone is enough.
        assert_eq!(
            parse_error_message(r#"{"title":"Too Many Requests","status":429}"#).as_deref(),
            Some("Too Many Requests")
        );
        assert_eq!(
            parse_error_message(r#"{"detail":"model not found","status":404}"#).as_deref(),
            Some("model not found")
        );
        // Empty strings are not a message.
        assert_eq!(parse_error_message(r#"{"title":"","detail":""}"#), None);
    }

    /// The problem+json branch is a fallback: every shape that already parsed
    /// must keep parsing exactly as before, even when `title`/`detail` are also
    /// present.
    #[test]
    fn existing_error_shapes_still_win_over_the_problem_json_fallback() {
        assert_eq!(
            parse_error_message(
                r#"{"error":{"message":"rate limit"},"title":"Too Many Requests","detail":"slow down"}"#
            )
            .as_deref(),
            Some("rate limit")
        );
        assert_eq!(
            parse_error_message(r#"{"message":"bad request","title":"Bad Request"}"#).as_deref(),
            Some("bad request")
        );
        // Unparseable bodies are still unparseable (caller falls back to raw).
        assert_eq!(parse_error_message("<html>502</html>"), None);
        assert_eq!(parse_error_message(r#"{"status":500}"#), None);
    }

    #[test]
    fn sse_body_detection_and_completed_parse() {
        assert!(body_looks_like_sse(
            "event: response.created\ndata: {\"type\":\"response.created\"}\n\n"
        ));
        assert!(!body_looks_like_sse("{\"id\":\"resp_1\",\"output\":[]}"));

        // Minimal Codex-shaped SSE: created then completed with empty output.
        let body = "event: response.created\n\
data: {\"type\":\"response.created\",\"response\":{\"id\":\"resp_1\",\"status\":\"in_progress\",\"output\":[]}}\n\
\n\
event: response.completed\n\
data: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_1\",\"status\":\"completed\",\"output\":[]}}\n\
\n";
        let resp = consume_sse_text(body, &mut |_ev| {}).expect("parse codex-shaped sse");
        assert_eq!(resp.id.as_deref(), Some("resp_1"));
        assert_eq!(resp.status.as_deref(), Some("completed"));
    }

    #[test]
    fn codex_output_item_done_tools_survive_empty_completed_output() {
        // Real Codex/ChatGPT OAuth pattern: tools arrive as output_item.done;
        // response.completed often has output: [].
        let body = r#"event: response.output_item.done
data: {"type":"response.output_item.done","item":{"type":"function_call","call_id":"c1","name":"list_dir","arguments":"{\"path\":\".\"}"}}

event: response.output_item.done
data: {"type":"response.output_item.done","item":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"looking around"}]}}

event: response.completed
data: {"type":"response.completed","response":{"id":"resp_tools","status":"completed","output":[],"usage":{"input_tokens":10,"output_tokens":5,"total_tokens":15}}}

"#;
        let resp = consume_sse_text(body, &mut |_ev| {}).expect("parse");
        assert_eq!(resp.id.as_deref(), Some("resp_tools"));
        let calls = resp.function_calls();
        assert_eq!(
            calls.len(),
            1,
            "function_call must not be dropped: {resp:?}"
        );
        assert_eq!(calls[0].name, "list_dir");
        assert!(resp.output_text().contains("looking around"));
    }

    #[test]
    fn openai_oauth_cannot_be_redirected_to_public_or_custom_api() {
        assert_eq!(
            effective_base_url("https://example.test/v1", "openai", true),
            crate::providers::OPENAI_OAUTH_BASE_URL
        );
        assert_eq!(
            effective_base_url("https://api.openai.com/v1/", "openai", false),
            "https://api.openai.com/v1"
        );
        assert_eq!(
            effective_base_url("https://api.x.ai/v1", "xai", true),
            crate::providers::XAI_OAUTH_BASE_URL
        );
        assert_eq!(
            effective_base_url("https://example.test/v1", "kimi", true),
            crate::providers::KIMI_CODE_BASE_URL
        );
    }

    /// Responses (`reasoning.effort`), Anthropic's own Messages API
    /// (`output_config.effort`), and Chat Completions routes with a rung
    /// table (`reasoning_effort` / `reasoning.effort`) all carry effort.
    /// Per-model routing decides which format a model uses.
    #[test]
    fn effort_is_sent_only_on_routes_that_carry_it() {
        let client = |provider: &str, style: ApiStyle| {
            let mut client = ApiClient::new("https://example.test", "key").unwrap();
            client.provider_id = provider.into();
            client.style = style;
            client
        };
        for (provider, style, model, sends) in [
            ("openai", ApiStyle::Responses, "gpt-5.5", true),
            (
                "anthropic",
                ApiStyle::AnthropicMessages,
                "claude-sonnet-5",
                true,
            ),
            (
                "minimax",
                ApiStyle::AnthropicMessages,
                "MiniMax-M2.7",
                false,
            ),
            (
                "openrouter",
                ApiStyle::ChatCompletions,
                "openai/gpt-5.5",
                true,
            ),
            ("vllm", ApiStyle::ChatCompletions, "local-model", true),
            // xAI: an API key speaks Chat Completions, a browser login Responses.
            // Both carry effort now (key route via `reasoning_effort`).
            ("xai", ApiStyle::ChatCompletions, "grok-4.7", true),
            ("xai", ApiStyle::Responses, "grok-4.7", true),
            (
                "antigravity",
                ApiStyle::GeminiCloudCode,
                "gemini-3.1-pro",
                true,
            ),
            ("opencode", ApiStyle::ChatCompletions, "gpt-5.5", true),
            (
                "opencode",
                ApiStyle::ChatCompletions,
                "claude-sonnet-5",
                false,
            ),
            ("opencode", ApiStyle::ChatCompletions, "kimi-k2", true),
        ] {
            assert_eq!(
                client(provider, style).sends_effort(model),
                sends,
                "{provider} {model}"
            );
        }
    }

    /// Effort reaches Anthropic's own API only; Claude-serving gateways on the
    /// same wire protocol get the body without `output_config`.
    #[test]
    fn anthropic_effort_is_first_party_only() {
        let request = crate::api::types::ResponseRequest {
            model: "claude-sonnet-5".into(),
            input: serde_json::json!([
                {"role":"user","content":[{"type":"input_text","text":"hi"}]}
            ]),
            instructions: None,
            tools: None,
            tool_choice: None,
            store: None,
            include: None,
            reasoning: Some(crate::api::types::ReasoningConfig {
                effort: Some("high".into()),
                summary: None,
            }),
            stream: None,
            parallel_tool_calls: None,
            prompt_cache_key: None,
            max_output_tokens: None,
        };
        let mut client = ApiClient::new("https://example.test", "key").unwrap();
        client.provider_id = "anthropic".into();
        assert_eq!(
            client.anthropic_body(&request, false, false)["output_config"]["effort"],
            "high"
        );
        for gateway in ["opencode", "commandcode"] {
            client.provider_id = gateway.into();
            assert!(
                client
                    .anthropic_body(&request, false, false)
                    .get("output_config")
                    .is_none(),
                "{gateway}"
            );
        }
    }

    #[test]
    fn openai_oauth_applies_account_and_fedramp_headers() {
        let client = ApiClient {
            http: Client::new(),
            base_url: crate::providers::OPENAI_OAUTH_BASE_URL.to_string(),
            api_key: "oauth-token".to_string(),
            provider_id: "openai".to_string(),
            oauth: Some(crate::auth::OAuthRequestContext {
                account_id: Some("acct_test".to_string()),
                is_fedramp: true,
                project_id: None,
                base_url: None,
            }),
            refresh_oauth: false,
            key_pool: None,
            style: ApiStyle::Responses,
            session_affinity: std::sync::Arc::new("test-session".into()),
            cursor_chat: std::sync::Arc::new(std::sync::Mutex::new(Default::default())),
            agy: std::sync::Arc::new(std::sync::Mutex::new(Default::default())),
            permission_mode: None,
        };
        let request = client
            .auth_headers(client.http.get("https://example.test"))
            .build()
            .unwrap();

        assert_eq!(
            request.headers().get("ChatGPT-Account-ID").unwrap(),
            "acct_test"
        );
        assert_eq!(request.headers().get("X-OpenAI-Fedramp").unwrap(), "true");
        assert_eq!(
            request.headers().get("Authorization").unwrap(),
            "Bearer oauth-token"
        );
        assert_eq!(
            request
                .headers()
                .get("originator")
                .and_then(|v| v.to_str().ok()),
            Some("codex_cli_rs"),
            "unknown originator makes authorize/API fail"
        );
        assert_eq!(
            request
                .headers()
                .get("OpenAI-Beta")
                .and_then(|v| v.to_str().ok()),
            Some("responses_websockets=2026-02-06")
        );
    }

    #[test]
    fn google_oauth_applies_quota_project_header() {
        let client = ApiClient {
            http: Client::new(),
            base_url: "https://generativelanguage.googleapis.com/v1beta/openai".to_string(),
            api_key: "oauth-token".to_string(),
            provider_id: "google".to_string(),
            oauth: Some(crate::auth::OAuthRequestContext {
                account_id: None,
                is_fedramp: false,
                project_id: Some("project-test".to_string()),
                base_url: None,
            }),
            refresh_oauth: false,
            key_pool: None,
            style: ApiStyle::ChatCompletions,
            session_affinity: std::sync::Arc::new("test-session".into()),
            cursor_chat: std::sync::Arc::new(std::sync::Mutex::new(Default::default())),
            agy: std::sync::Arc::new(std::sync::Mutex::new(Default::default())),
            permission_mode: None,
        };
        let request = client
            .auth_headers(client.http.get("https://example.test"))
            .build()
            .unwrap();

        assert_eq!(
            request.headers().get("x-goog-user-project").unwrap(),
            "project-test"
        );
    }

    #[test]
    fn gemini_cloud_code_sends_hub_headers_without_user_project() {
        // Match Gemini CLI / Antigravity: UA + X-Goog-Api-Client + Client-Metadata,
        // Bearer auth. Do NOT send x-goog-user-project (body already has project;
        // free-tier companion projects often 403 with that header).
        let client = ApiClient {
            http: Client::new(),
            base_url: crate::providers::ANTIGRAVITY_CLOUD_CODE_BASE_URL.to_string(),
            api_key: "ya29.tok".to_string(),
            provider_id: "antigravity".to_string(),
            oauth: Some(crate::auth::OAuthRequestContext {
                account_id: None,
                is_fedramp: false,
                project_id: Some("vivid-question-5fs6l".to_string()),
                base_url: None,
            }),
            refresh_oauth: false,
            key_pool: None,
            style: ApiStyle::GeminiCloudCode,
            session_affinity: std::sync::Arc::new("test-session".into()),
            cursor_chat: std::sync::Arc::new(std::sync::Mutex::new(Default::default())),
            agy: std::sync::Arc::new(std::sync::Mutex::new(Default::default())),
            permission_mode: None,
        };
        let request = client
            .auth_headers(
                client
                    .http
                    .post("https://daily-cloudcode-pa.googleapis.com/v1internal:generateContent")
                    .header("Content-Type", "application/json"),
            )
            .build()
            .unwrap();
        let h = request.headers();
        assert_eq!(
            h.get("User-Agent").and_then(|v| v.to_str().ok()),
            Some(crate::providers::cloud_code_user_agent().as_str())
        );
        // The Gemini CLI fingerprint is what Cloud Code now refuses for
        // individuals; the Hub sends neither of these.
        assert!(h.get("X-Goog-Api-Client").is_none());
        assert!(h.get("Client-Metadata").is_none());
        assert_eq!(
            h.get("Authorization").and_then(|v| v.to_str().ok()),
            Some("Bearer ya29.tok")
        );
        assert!(
            h.get("x-goog-user-project").is_none(),
            "x-goog-user-project must not be sent on Cloud Code requests"
        );
        assert!(
            h.get("Client-Metadata").is_none(),
            "the Gemini CLI Client-Metadata is what Cloud Code refuses for individuals"
        );
    }

    #[test]
    fn cloud_code_private_api_error_detection_and_guidance() {
        let managed_msg =
            "Cloud Code Private API has not been used in project vivid-question-5fs6l before or it is disabled.";
        assert!(is_cloudcode_private_api_error(403, managed_msg));
        assert!(!is_cloudcode_private_api_error(401, managed_msg));
        assert!(!is_cloudcode_private_api_error(
            403,
            "permission denied for other reason"
        ));

        // (a) managed free-tier project → onboardUser / re-login guidance
        let a = format_cloud_code_403(managed_msg, "vivid-question-5fs6l", None);
        assert!(
            a.contains("/login") || a.contains("antigravity"),
            "managed project tip should mention re-login: {a}"
        );
        assert!(
            a.contains("onboardUser") || a.contains("onboard"),
            "managed tip should mention onboarding: {a}"
        );
        assert!(
            !a.contains("gcloud services enable"),
            "managed tip should not lead with user-GCP enable: {a}"
        );

        // re-onboard failure is appended
        let with_err = format_cloud_code_403(managed_msg, "vivid-question-5fs6l", Some("boom"));
        assert!(with_err.contains("re-onboard also failed: boom"));
    }

    #[test]
    fn cloud_code_style_skips_user_project_header_and_sends_hub_identity() {
        // Free-tier managed projects 403 when x-goog-user-project is set;
        // body already carries project. Identity headers match gemini-cli/agy.
        let client = ApiClient {
            http: Client::new(),
            base_url: crate::providers::ANTIGRAVITY_CLOUD_CODE_BASE_URL.to_string(),
            api_key: "oauth-token".to_string(),
            provider_id: "antigravity".to_string(),
            oauth: Some(crate::auth::OAuthRequestContext {
                account_id: None,
                is_fedramp: false,
                project_id: Some("vivid-question-5fs6l".to_string()),
                base_url: None,
            }),
            refresh_oauth: false,
            key_pool: None,
            style: ApiStyle::GeminiCloudCode,
            session_affinity: std::sync::Arc::new("test-session".into()),
            cursor_chat: std::sync::Arc::new(std::sync::Mutex::new(Default::default())),
            agy: std::sync::Arc::new(std::sync::Mutex::new(Default::default())),
            permission_mode: None,
        };
        let request = client
            .auth_headers(
                client
                    .http
                    .post("https://daily-cloudcode-pa.googleapis.com/v1internal:generateContent"),
            )
            .build()
            .unwrap();

        assert!(
            request.headers().get("x-goog-user-project").is_none(),
            "x-goog-user-project must not be sent on Cloud Code free-tier"
        );
        assert_eq!(
            request
                .headers()
                .get("User-Agent")
                .and_then(|v| v.to_str().ok()),
            Some(crate::providers::cloud_code_user_agent().as_str())
        );
        assert!(request.headers().get("X-Goog-Api-Client").is_none());
    }

    #[test]
    fn cloudcode_activation_error_detects_private_api_message() {
        assert!(ApiClient::is_cloudcode_activation_error(
            403,
            "Cloud Code Private API has not been used in project vivid-question-5fs6l before or it is disabled."
        ));
        assert!(!ApiClient::is_cloudcode_activation_error(
            401,
            "UNAUTHENTICATED"
        ));
        assert!(!ApiClient::is_cloudcode_activation_error(
            403,
            "permission denied on bucket"
        ));
    }

    #[test]
    fn xai_oauth_uses_responses_while_api_keys_keep_catalog_style() {
        let mut oauth_client = ApiClient::new("https://example.test", "oauth-token").unwrap();
        oauth_client.provider_id = "xai".to_string();
        oauth_client.oauth = Some(crate::auth::OAuthRequestContext::default());
        assert_eq!(
            oauth_client.with_style(ApiStyle::ChatCompletions).style,
            ApiStyle::Responses
        );

        let mut key_client = ApiClient::new("https://api.x.ai/v1", "xai-key").unwrap();
        key_client.provider_id = "xai".to_string();
        assert_eq!(
            key_client.with_style(ApiStyle::ChatCompletions).style,
            ApiStyle::ChatCompletions
        );
    }

    #[test]
    fn google_oauth_goes_to_vertex_never_cloud_code() {
        // A gcloud sign-in on `google` must never reach Cloud Code's internal
        // API (Google does not allow third-party tools to call it). With a
        // Cloud project it goes to Vertex's OpenAI-compatible endpoint; with
        // none it is refused with what to do. A bare API key keeps the Gemini
        // API host.
        let oauth_client = |project: Option<&str>| {
            let mut client = ApiClient::new(
                "https://generativelanguage.googleapis.com/v1beta/openai",
                "ya29.tok",
            )
            .unwrap();
            client.provider_id = "google".to_string();
            client.oauth = Some(crate::auth::OAuthRequestContext {
                project_id: project.map(str::to_string),
                ..Default::default()
            });
            client.with_style(ApiStyle::ChatCompletions)
        };
        let vertex = oauth_client(Some("my-proj"));
        assert_eq!(vertex.style, ApiStyle::ChatCompletions);
        assert!(vertex
            .base_url
            .contains("/projects/my-proj/locations/global/endpoints/openapi"));
        assert!(vertex.gemini_oauth_unsupported().is_none());
        if crate::providers::explicit_google_cloud_project_from_env().is_none() {
            let unrouted = oauth_client(None);
            assert!(!unrouted.base_url.contains("cloudcode-pa"));
            assert!(unrouted.gemini_oauth_unsupported().is_some());
        }

        let mut key_client = ApiClient::new(
            "https://generativelanguage.googleapis.com/v1beta/openai",
            "AIza-key",
        )
        .unwrap();
        key_client.provider_id = "google".to_string();
        let kept = key_client.with_style(ApiStyle::ChatCompletions);
        assert_eq!(kept.style, ApiStyle::ChatCompletions);
        assert!(kept.base_url.contains("generativelanguage"));
    }

    #[test]
    fn antigravity_always_speaks_cloud_code_even_without_stored_oauth() {
        let mut client = ApiClient::new(
            crate::providers::ANTIGRAVITY_CLOUD_CODE_BASE_URL,
            "ya29.tok",
        )
        .unwrap();
        client.provider_id = "antigravity".to_string();
        let routed = client.with_style(ApiStyle::GeminiCloudCode);
        assert_eq!(routed.style, ApiStyle::GeminiCloudCode);
        assert_eq!(
            routed.base_url,
            crate::providers::ANTIGRAVITY_CLOUD_CODE_BASE_URL
        );
    }

    /// The 400 a gateway returns for the wrong wire format must say which
    /// protocol nur chose and where to override it - and only for that shape
    /// of error, once.
    #[test]
    fn protocol_400_names_the_protocol_and_the_override() {
        let client =
            ApiClient::for_provider(crate::providers::OPENCODE_GO_BASE_URL, "oc-key", "opencode")
                .unwrap()
                .with_style(ApiStyle::ChatCompletions);
        let err = client.explain_protocol_400(
            "kimi-k3",
            NurError::Api {
                status: 400,
                message: "Model does not support this protocol".into(),
            },
        );
        let NurError::Api { message, .. } = err else {
            panic!("expected Api");
        };
        assert!(message.contains("chat completions"), "{message}");
        assert!(message.contains("[protocols]"), "{message}");
        assert!(message.contains("\"opencode/kimi-k3\""), "{message}");

        // The hint must not be appended twice on a routed retry.
        let err = client.explain_protocol_400(
            "kimi-k3",
            NurError::Api {
                status: 400,
                message: format!("Model does not support this protocol\n\n{message}"),
            },
        );
        let NurError::Api { message: twice, .. } = err else {
            panic!("expected Api");
        };
        assert_eq!(twice.matches("[protocols]").count(), 1, "{twice}");

        // A plain bad request stays the provider's message.
        let err = client.explain_protocol_400(
            "kimi-k3",
            NurError::Api {
                status: 400,
                message: "max_tokens must be positive".into(),
            },
        );
        assert!(
            !err.to_string().contains("[protocols]"),
            "unrelated 400 must not grow a protocol hint: {err}"
        );
        // And a 429 is never a protocol hint.
        let err = client.explain_protocol_400(
            "kimi-k3",
            NurError::Api {
                status: 429,
                message: "Model does not support this protocol".into(),
            },
        );
        assert!(!err.to_string().contains("[protocols]"));
    }

    /// A custom provider id pointed at a gateway does not inherit OpenCode's
    /// model-family table - the `[protocols]` override is its steering wheel.
    #[test]
    fn custom_provider_keeps_catalog_style_until_overridden() {
        let custom = ApiClient::for_provider(
            crate::providers::OPENCODE_GO_BASE_URL,
            "oc-key",
            "my-gateway",
        )
        .unwrap()
        .with_style(ApiStyle::ChatCompletions);
        let routed = custom.routed_for_model("claude-sonnet-5");
        assert_eq!(routed.style, ApiStyle::ChatCompletions);
        assert_eq!(routed.base_url, crate::providers::OPENCODE_GO_BASE_URL);
    }

    /// OpenCode Go 400s without `x-opencode-session`. The header must be
    /// present, stable across per-model reroutes within one conversation
    /// (routed_for_model clones), absent for other providers, and distinct
    /// across separately-built clients (separate conversations).
    #[test]
    fn opencode_sends_stable_session_header() {
        let client = ApiClient::for_provider(
            crate::providers::OPENCODE_ZEN_BASE_URL,
            "oc-key",
            "opencode",
        )
        .unwrap()
        .with_style(ApiStyle::ChatCompletions);
        let request = client
            .auth_headers(client.http.post("https://example.test/v1/chat/completions"))
            .build()
            .unwrap();
        let session = request
            .headers()
            .get("x-opencode-session")
            .and_then(|v| v.to_str().ok())
            .expect("x-opencode-session header required by OpenCode Go");
        assert!(!session.is_empty());

        // Same conversation, different model route: id must not change.
        let routed = client.routed_for_model("kimi-k3");
        let request = routed
            .auth_headers(routed.http.post("https://example.test/v1/chat/completions"))
            .build()
            .unwrap();
        assert_eq!(
            request
                .headers()
                .get("x-opencode-session")
                .and_then(|v| v.to_str().ok()),
            Some(session),
            "per-model reroute must keep the conversation id"
        );

        // A custom provider pointed at the Go base URL is the same backend and
        // 400s the same way, so the header follows the route, not the id.
        let custom = ApiClient::for_provider(
            crate::providers::OPENCODE_GO_BASE_URL,
            "oc-key",
            "my-gateway",
        )
        .unwrap()
        .with_style(ApiStyle::ChatCompletions);
        let request = custom
            .auth_headers(custom.http.post("https://example.test/v1/chat/completions"))
            .build()
            .unwrap();
        assert!(
            request.headers().get("x-opencode-session").is_some(),
            "the Go route needs the header whatever the provider is called"
        );

        // Other providers must not carry the header.
        let plain = ApiClient::for_provider("https://api.example.test/v1", "k", "openai-cc")
            .unwrap()
            .with_style(ApiStyle::ChatCompletions);
        let request = plain
            .auth_headers(plain.http.post("https://example.test/v1/chat/completions"))
            .build()
            .unwrap();
        assert!(request.headers().get("x-opencode-session").is_none());
    }

    /// Paper Instruments' sticky routing keys on `x-session-id`; a custom
    /// provider on the same host is the same gateway, the catalog provider
    /// behind a proxy base URL still is, and nothing else may carry the header.
    #[test]
    fn paperinstruments_route_sends_the_sticky_session_header() {
        let client = ApiClient::for_provider(
            crate::providers::PAPERINSTRUMENTS_BASE_URL,
            "pi-key",
            "custom-pi",
        )
        .unwrap()
        .with_style(ApiStyle::ChatCompletions);
        let request = client
            .auth_headers(client.http.post("https://example.test/v1/chat/completions"))
            .build()
            .unwrap();
        let session = request
            .headers()
            .get("x-session-id")
            .and_then(|v| v.to_str().ok())
            .expect("x-session-id on the Ultramarine route");
        assert!(!session.is_empty());

        let proxied =
            ApiClient::for_provider("http://127.0.0.1:9/v1", "pi-key", "paperinstruments")
                .unwrap()
                .with_style(ApiStyle::ChatCompletions);
        let request = proxied
            .auth_headers(proxied.http.post("http://127.0.0.1:9/v1/chat/completions"))
            .build()
            .unwrap();
        assert!(request.headers().get("x-session-id").is_some());

        let plain = ApiClient::for_provider("https://api.example.test/v1", "k", "openai-cc")
            .unwrap()
            .with_style(ApiStyle::ChatCompletions);
        let request = plain
            .auth_headers(plain.http.post("https://example.test/v1/chat/completions"))
            .build()
            .unwrap();
        assert!(request.headers().get("x-session-id").is_none());
    }

    /// Affinity headers exist to keep one conversation on one backend. A fresh
    /// random id per client would defeat that across `/model`, `/resume` and
    /// failover, each of which rebuilds the client.
    #[test]
    fn affinity_prefers_the_session_id_and_falls_back_to_a_random_one() {
        assert_eq!(affinity_from(Some("  sess-42  ")), "sess-42");
        assert_eq!(
            affinity_from(Some("sess-42")),
            affinity_from(Some("sess-42"))
        );
        for empty in [None, Some(""), Some("   ")] {
            let a = affinity_from(empty);
            assert!(!a.is_empty(), "{empty:?} must still yield an id");
            assert_ne!(a, affinity_from(empty), "sessionless clients differ");
        }
    }

    /// The Codex backend shards prompt caches per session. `prompt_cache_key`
    /// says what may be reused; this header decides which backend sees it.
    #[test]
    fn codex_oauth_requests_carry_a_session_id_header() {
        let mut client = ApiClient::new("https://chatgpt.com/backend-api/codex", "oauth").unwrap();
        client.provider_id = "openai".to_string();
        client.oauth = Some(crate::auth::OAuthRequestContext::default());
        client.style = ApiStyle::Responses;
        client.session_affinity = std::sync::Arc::new("conv-7".into());
        let request = client
            .auth_headers(client.http.post("https://example.test/v1/responses"))
            .build()
            .unwrap();
        assert_eq!(
            request
                .headers()
                .get("session_id")
                .and_then(|v| v.to_str().ok()),
            Some("conv-7")
        );
    }

    /// Fireworks pins a session to one replica; only the replica holding the
    /// prefix can serve it from cache.
    #[test]
    fn fireworks_requests_carry_the_affinity_header() {
        let mut client = ApiClient::new("https://api.fireworks.ai/inference/v1", "fw-key").unwrap();
        client.provider_id = "fireworks".to_string();
        client.style = ApiStyle::ChatCompletions;
        client.session_affinity = std::sync::Arc::new("conv-9".into());
        let request = client
            .auth_headers(client.http.post("https://example.test/v1/chat/completions"))
            .build()
            .unwrap();
        assert_eq!(
            request
                .headers()
                .get("x-session-affinity")
                .and_then(|v| v.to_str().ok()),
            Some("conv-9")
        );
    }

    #[test]
    fn xai_oauth_requests_send_cli_version_fingerprint() {
        // cli-chat-proxy returns 426 with version "(none)" without these headers.
        let mut client =
            ApiClient::new(crate::providers::XAI_OAUTH_BASE_URL, "oauth-token").unwrap();
        client.provider_id = "xai".to_string();
        client.oauth = Some(crate::auth::OAuthRequestContext::default());
        client.style = ApiStyle::Responses;
        let request = client
            .auth_headers(client.http.post("https://example.test/v1/responses"))
            .build()
            .unwrap();
        let ver = crate::providers::xai_grok_cli_version();
        assert_eq!(
            request
                .headers()
                .get("x-grok-client-version")
                .and_then(|v| v.to_str().ok()),
            Some(ver.as_str()),
            "missing x-grok-client-version causes 426 version (none)"
        );
        assert_eq!(
            request
                .headers()
                .get("X-XAI-Token-Auth")
                .and_then(|v| v.to_str().ok()),
            Some("xai-grok-cli")
        );
        let ua = request
            .headers()
            .get("User-Agent")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        assert!(
            ua.contains(&format!("xai-grok-workspace/{ver}")) || ua.contains(&ver),
            "User-Agent should fingerprint workspace CLI, got {ua}"
        );
    }

    /// GitHub Models' own service is retired; its sign-in now rides Copilot,
    /// which refuses `X-GitHub-Api-Version` ("invalid apiVersion") and needs
    /// its integration headers. Failure modes: the retired GitHub headers
    /// still sent, the Copilot ones missing, GPT-6 left on Chat Completions.
    #[test]
    fn github_models_requests_speak_copilot() {
        let mut client =
            ApiClient::new(crate::providers::GITHUB_COPILOT_BASE_URL, "token").unwrap();
        client.provider_id = "github-models".to_string();
        client.style = ApiStyle::ChatCompletions;
        let request = client
            .auth_headers(client.http.get("https://example.test"))
            .build()
            .unwrap();
        assert!(request.headers().get("X-GitHub-Api-Version").is_none());
        assert_eq!(
            request.headers().get("Copilot-Integration-Id").unwrap(),
            "vscode-chat"
        );
        assert_eq!(
            client.routed_for_model("gpt-6-luna").style,
            ApiStyle::Responses
        );
        assert_eq!(
            client.routed_for_model("gpt-4.1").style,
            ApiStyle::ChatCompletions
        );
    }

    #[test]
    fn github_copilot_does_not_send_github_api_version() {
        let mut client = ApiClient::new("https://api.githubcopilot.com", "token").unwrap();
        client.provider_id = "github-copilot".to_string();
        client.style = ApiStyle::ChatCompletions;
        let request = client
            .auth_headers(client.http.post("https://example.test/v1/chat/completions"))
            .build()
            .unwrap();
        assert!(
            request.headers().get("X-GitHub-Api-Version").is_none(),
            "X-GitHub-Api-Version causes Copilot invalid apiVersion"
        );
        assert_eq!(
            request
                .headers()
                .get("Editor-Version")
                .and_then(|v| v.to_str().ok()),
            Some("vscode/1.104.1")
        );
        assert_eq!(
            request
                .headers()
                .get("Copilot-Integration-Id")
                .and_then(|v| v.to_str().ok()),
            Some("vscode-chat")
        );
    }
}
