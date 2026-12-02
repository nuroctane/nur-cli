//! Provider catalog — every place you can point nur-cli at a model.
//!
//! nur-cli speaks two request shapes: the OpenAI/Meta **Responses** API
//! (`/responses`) and the ubiquitous **Chat Completions** API
//! (`/chat/completions`). Each catalog entry declares which one it uses, its
//! base URL, a sensible default model, and the env var its key is usually
//! found under. `/login` lets you pick any of these, drop in a key (or for
//! some providers, **sign in with a browser**), and go.
//!
//! The list is intentionally exhaustive — direct frontier APIs, Chinese labs,
//! inference clouds, OpenAI-compatible aggregators/routers, and local servers.

/// Which request/response shape a provider speaks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApiStyle {
    /// OpenAI/Meta Responses API (`POST /responses`).
    Responses,
    /// OpenAI Chat Completions API (`POST /chat/completions`).
    ChatCompletions,
    /// Anthropic Messages API (`POST /v1/messages`) - **not** OpenAI-compatible.
    /// Used by Anthropic and compatible providers such as MiniMax.
    AnthropicMessages,
    /// Google Cloud Code assist native Gemini protocol
    /// (`POST v1internal:streamGenerateContent`). Used by Antigravity / gcloud
    /// OAuth (`ya29.`) sessions: those tokens are rejected 401 by the
    /// generativelanguage OpenAI-compat host but accepted 200 by cloudcode-pa.
    GeminiCloudCode,
}

/// A selectable provider.
#[derive(Debug, Clone, Copy)]
pub struct Provider {
    /// Stable id stored in config.
    pub id: &'static str,
    /// Human name shown in the picker + banner.
    pub name: &'static str,
    /// API base (no trailing slash, no endpoint path).
    pub base_url: &'static str,
    /// A reasonable default model to select on first login.
    pub default_model: &'static str,
    /// Env var the key is commonly exported as (also tried on startup).
    pub env_key: &'static str,
    pub style: ApiStyle,
    /// One-line hint shown under the name in the picker.
    pub note: &'static str,
    /// Local servers don't require a key.
    pub key_optional: bool,
    /// Offer browser / device-code / SSO sign-in in `/login` (in addition to API key).
    pub browser_auth: bool,
}

use ApiStyle::{
    AnthropicMessages as AM, ChatCompletions as CC, GeminiCloudCode as GCC, Responses as R,
};

impl ApiStyle {
    /// The wire protocol's name in errors and docs (`[protocols]` values).
    pub fn label(&self) -> &'static str {
        match self {
            ApiStyle::Responses => "responses",
            ApiStyle::ChatCompletions => "chat completions",
            ApiStyle::AnthropicMessages => "anthropic messages",
            ApiStyle::GeminiCloudCode => "gemini cloud code",
        }
    }
}

/// Google Cloud Code assist host that accepts Antigravity/gcloud OAuth tokens.
///
/// The `ya29.` access token minted by the agy CLI is a Google access token, not
/// a Gemini API key. It returns 401 UNAUTHENTICATED against the
/// generativelanguage OpenAI-compat endpoint even with `x-goog-user-project`,
/// but 200 against this host over the native Gemini protocol
/// (`v1internal:streamGenerateContent`).
///
/// This is the *daily* host, the one Antigravity clients use for generate,
/// stream, `loadCodeAssist`, `onboardUser` and `fetchAvailableModels`. The
/// production `cloudcode-pa` host identified nur as the Gemini CLI, and Google
/// retired that client for individuals: every individual account got "This
/// client is no longer supported for Gemini Code Assist for individuals"
/// (observed 2026-10-29). Mixing the two hosts can grant incompatible
/// entitlements, so every Cloud Code call uses this one.
pub const ANTIGRAVITY_CLOUD_CODE_BASE_URL: &str = "https://daily-cloudcode-pa.googleapis.com";

/// Antigravity Hub release nur presents on Cloud Code. Cloud Code serves its
/// newer models only to Hub clients at 2.23.0 or later. The changelist and the
/// platform belong to that release's macOS arm64 build, the manifest the
/// version is read from, so the three move together. Prior art:
/// NoeFabris/opencode-antigravity-auth `src/constants.ts` (MIT).
pub const ANTIGRAVITY_HUB_VERSION: &str = "2.24.0";
const ANTIGRAVITY_HUB_CHANGELIST: &str = "1000335682";
const ANTIGRAVITY_HUB_PLATFORM: &str = "os_type=darwin; arch=arm64";

/// The Hub's User-Agent, the only identity header it sends on content,
/// project and quota requests (no `X-Goog-Api-Client`, no `Client-Metadata`).
pub fn cloud_code_user_agent() -> String {
    format!(
        "antigravity/hub/{ANTIGRAVITY_HUB_VERSION} (aidev_client; {ANTIGRAVITY_HUB_PLATFORM}; cl={ANTIGRAVITY_HUB_CHANGELIST})"
    )
}

/// `onboardUser` is a control-plane call: the Hub appends its Node API client
/// to the User-Agent there and sends `X-Goog-Api-Client`.
pub fn cloud_code_onboard_user_agent() -> String {
    format!(
        "{} google-api-nodejs-client/10.3.0",
        cloud_code_user_agent()
    )
}
pub const CLOUD_CODE_ONBOARD_API_CLIENT: &str = "gl-node/22.21.1";

/// The Gemini API's catalog id and its OAuth alias, which share one sign-in.
/// Antigravity is separate: it runs through agy's own sign-in.
pub const GOOGLE_FAMILY_IDS: &[&str] = &["google", "google-oauth"];

/// TypeSafe System One (**Jev**) - pinned above the provider list.
///
/// Deliberately **not** a member of [`PROVIDERS`]: it cannot serve a chat
/// request, so it must never become the active provider. It is a *boost layer*:
/// one credential that gives every provider's model typed judgments (which tool,
/// which skill, what stays in context, what needs a human) instead of paying a
/// frontier model for the same if statements. See [`crate::typesafe`].
///
/// Its key is stored like any other provider credential
/// (`nur auth login --provider typesafe`, or `TYPESAFE_API_KEY`), which is why
/// `/login` collects it through the normal key flow - with the active provider
/// left untouched.
pub const TYPESAFE_PROVIDER: Provider = Provider {
    id: "typesafe",
    name: "TypeSafe · Jev",
    base_url: "https://api.typesafe.ai/v1/systemone",
    default_model: "jev-latest",
    env_key: "TYPESAFE_API_KEY",
    style: ApiStyle::ChatCompletions,
    note: "System One judgments · boosts every provider (not a chat model)",
    key_optional: false,
    browser_auth: false,
};

/// Enclave (enclave.ai) security agents - pinned with the sidecars.
///
/// Not a member of [`PROVIDERS`] for the same reason as TypeSafe: it serves no
/// chat request. Its key (`enc_sk_...`, from Enclave Settings > MCP) opens
/// Enclave's MCP server to every provider's model through the `enclave` tool.
/// See [`crate::enclave`].
pub const ENCLAVE_PROVIDER: Provider = Provider {
    id: "enclave",
    name: "Enclave · security agents",
    base_url: "https://mcp.enclave.ai/",
    default_model: "",
    env_key: "ENCLAVE_MCP_API_KEY",
    style: ApiStyle::ChatCompletions,
    note: "pentests, code security, findings over MCP · every provider (not a chat model)",
    key_optional: false,
    browser_auth: false,
};

/// Entries pinned at the top of `/login` with special borders.
pub const SIDECAR_PROVIDERS: &[Provider] = &[TYPESAFE_PROVIDER, ENCLAVE_PROVIDER];

/// How login, validation and routing messages describe a sidecar.
pub struct SidecarRole {
    /// Brand used in prompts: "{label} API key".
    pub label: &'static str,
    /// What it is instead of a chat model: "a {kind}".
    pub kind: &'static str,
    /// Key modal title suffix.
    pub key_title: &'static str,
    /// What it gives every provider, shown beside its env var.
    pub serves: &'static str,
    /// Sentence printed after the CLI saves a key.
    pub unlocks: &'static str,
    /// Where the key comes from, for an empty-key error.
    pub key_source: &'static str,
    /// Its tool and slash command.
    pub surface: &'static str,
    /// TUI note after a key is saved.
    pub saved: &'static str,
}

pub fn sidecar_role(id: &str) -> SidecarRole {
    match id {
        "enclave" => SidecarRole {
            label: "Enclave",
            kind: "security agent service",
            key_title: "MCP key",
            serves: "security agents for every provider",
            unlocks: "Enclave's security agents (pentests, code security, findings) are now \
                      available to every provider you use",
            key_source: "the Enclave key is created at https://app.enclave.ai/settings?section=mcp",
            surface: "tool `enclave`, /enclave",
            saved: "enclave - key saved - security agents now available to every provider \
                    (/enclave to check)",
        },
        _ => SidecarRole {
            label: "TypeSafe",
            kind: "boost layer",
            key_title: "boost layer key",
            serves: "typed judgments for every provider",
            unlocks: "Typed judgments are now available to every provider you use",
            key_source: "the TypeSafe key is created in the TypeSafe dashboard",
            surface: "tool `typesafe`, /typesafe",
            saved: "typesafe - Jev key saved - System One judgments now boost every provider",
        },
    }
}

/// Is this provider a sidecar/boost layer rather than a chat model?
pub fn is_sidecar_provider(id: &str) -> bool {
    SIDECAR_PROVIDERS.iter().any(|p| p.id == id)
}

/// Sidecar entries, in presentation order (pinned above the catalog).
pub fn sidecar_providers() -> &'static [Provider] {
    SIDECAR_PROVIDERS
}

/// Is this a Gemini API provider id (google / google-oauth)?
pub fn is_google_family(provider_id: &str) -> bool {
    GOOGLE_FAMILY_IDS.contains(&provider_id)
}

/// User-supplied GCP project id from env (`GOOGLE_CLOUD_PROJECT` /
/// `GOOGLE_CLOUD_PROJECT_ID`). Numeric project *numbers* are rejected — Code
/// Assist expects the string id (e.g. `my-app-123`). Returns `None` when unset.
pub fn explicit_google_cloud_project_from_env() -> Option<String> {
    for var in ["GOOGLE_CLOUD_PROJECT", "GOOGLE_CLOUD_PROJECT_ID"] {
        if let Ok(value) = std::env::var(var) {
            let value = value.trim().to_string();
            if value.is_empty() || value.chars().all(|c| c.is_ascii_digit()) {
                continue;
            }
            return Some(value);
        }
    }
    None
}

/// The Gemini Enterprise Agent Platform (Vertex AI) host: where a gcloud
/// sign-in on `google` goes. Google's supported OAuth route for third-party
/// tools (Cloud Code's internal API is not). `NUR_GOOGLE_VERTEX_HOST`
/// overrides it (tests, private endpoints).
pub const VERTEX_HOST: &str = "https://aiplatform.googleapis.com";

/// Vertex's OpenAI-compatible base for `project` in `GOOGLE_CLOUD_LOCATION`
/// (default `global`, where Gemini 4 is served); a region uses its own host.
pub fn vertex_openai_base(project: &str) -> String {
    let location = std::env::var("GOOGLE_CLOUD_LOCATION")
        .ok()
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty())
        .unwrap_or_else(|| "global".into());
    let host = std::env::var("NUR_GOOGLE_VERTEX_HOST")
        .ok()
        .map(|h| h.trim().trim_end_matches('/').to_string())
        .filter(|h| !h.is_empty())
        .unwrap_or_else(|| {
            if location == "global" {
                VERTEX_HOST.to_string()
            } else {
                format!("https://{location}-aiplatform.googleapis.com")
            }
        });
    format!("{host}/v1/projects/{project}/locations/{location}/endpoints/openapi")
}

/// Is `base_url` Vertex's OpenAI-compatible endpoint?
pub fn is_vertex_openai(base_url: &str) -> bool {
    base_url
        .trim_end_matches('/')
        .ends_with("/endpoints/openapi")
}

/// OpenAI's ChatGPT/Codex backend used by ChatGPT OAuth sessions.
pub const OPENAI_OAUTH_BASE_URL: &str = "https://chatgpt.com/backend-api/codex";
/// xAI's inference proxy for Grok Build browser/device sessions.
pub const XAI_OAUTH_BASE_URL: &str = "https://cli-chat-proxy.grok.com/v1";
/// Kimi Code's managed inference API for both subscription OAuth and Code API keys.
pub const KIMI_CODE_BASE_URL: &str = "https://api.kimi.com/coding/v1";
/// OpenCode Zen base (coding-model gateway).
pub const OPENCODE_ZEN_BASE_URL: &str = "https://opencode.ai/zen/v1";
/// OpenCode Go shares OpenCode credentials but has its own inference endpoint.
pub const OPENCODE_GO_BASE_URL: &str = "https://opencode.ai/zen/go/v1";
/// OpenCode's Gemini models speak Google's protocol on per-protocol routes;
/// the `/zen/go/v1` route has no Gemini path at all (404), so Go's Gemini
/// (`gemini-4-argon`) is reachable only here (observed 2026-10-25).
pub const OPENCODE_ZEN_GOOGLE_BASE_URL: &str = "https://opencode.ai/inference/google/v1beta";
pub const OPENCODE_GO_GOOGLE_BASE_URL: &str = "https://opencode.ai/inference/go/google/v1beta";
/// Command Code Provider API — one gateway, 70+ models (Kimi, DeepSeek, GLM,
/// Qwen, MiniMax, Claude, GPT, Gemini, Grok). OpenAI Chat Completions at
/// `/chat/completions` for open/frontier models, Anthropic Messages at
/// `/messages` for Claude; [`crate::api::client`] routes per model. Keys are
/// created in Studio and exported as `COMMAND_CODE_API_KEY` (their own CLI)
/// or `CMD_API_KEY` (community convention). Docs: https://commandcode.ai/docs/provider
pub const COMMANDCODE_BASE_URL: &str = "https://api.commandcode.ai/provider/v1";
/// Cline API — the OpenAI-compatible gateway behind the Cline extension, CLI
/// and SDK. One Bearer credential reaches Anthropic, OpenAI, Google, MiniMax,
/// Grok and more through a single endpoint.
///
/// Model ids are OpenRouter-style `vendor/model` (e.g.
/// `anthropic/claude-sonnet-5`) and must be passed through **verbatim**: the
/// slash is part of the id, never a nur `provider/model` pair. Keys are minted
/// at app.cline.bot → Settings → API Keys; a Cline account session token from
/// `cline auth cline` authenticates the same endpoint. Docs:
/// <https://docs.cline.bot/api/overview>.
pub const CLINE_BASE_URL: &str = "https://api.cline.bot/api/v1";
/// Nous Portal inference API — OpenAI-compatible, OAuth device-code sessions
/// shared with Hermes Agent (`hermes auth add nous` / `nur auth login --provider nous`).
pub const NOUS_PORTAL_BASE_URL: &str = "https://inference-api.nousresearch.com/v1";
/// Nous Portal OAuth endpoints + client id (same first-party client as Hermes).
pub const NOUS_PORTAL_URL: &str = "https://portal.nousresearch.com";
pub const NOUS_OAUTH_CLIENT_ID: &str = "hermes-cli";
/// Poolside Platform inference. Self-hosted deployments use `https://<domain>/openai/v1`.
pub const POOLSIDE_BASE_URL: &str = "https://inference.poolside.ai/v1";
/// Cursor Agent CLI default endpoint (`CURSOR_API_ENDPOINT`). ConnectRPC/agent
/// surface - not OpenAI Chat Completions. See [`cursor_endpoint_is_agent_rpc`].
pub const CURSOR_AGENT_ENDPOINT: &str = "https://api2.cursor.sh";

/// Liquid Inference's OpenAI-format base. Keys look like `sk-liquid-…`.
pub const LIQUID_INFERENCE_BASE_URL: &str = "https://router.inference.ai.exchange/v1";

/// True when `base_url` is Cursor's Agent RPC host (cannot serve nur CC chat).
pub fn cursor_endpoint_is_agent_rpc(base_url: &str) -> bool {
    let b = base_url.trim().trim_end_matches('/').to_ascii_lowercase();
    b == CURSOR_AGENT_ENDPOINT
        || b == "https://api2.cursor.sh/v1"
        || b.ends_with("api2.cursor.sh")
        || b.ends_with("api2.cursor.sh/v1")
}

/// Docs that quote the provider count verbatim. Named here so the assertion in
/// `catalog_is_well_formed` can tell you exactly what to update when it trips.
#[cfg(test)]
const PROVIDER_COUNT_DOC_SITES: &[&str] = &[
    "README.md",
    "docs/index.md (x2)",
    "docs/quickstart.md",
    "docs/authentication.md",
    "docs/tui.md",
    "docs/providers.md",
];

/// Current xAI flagship on `api.x.ai`.
///
/// Source of truth: <https://docs.x.ai/docs/models>. The whole Grok 4 line was
/// withdrawn — `grok-4` is **not** served any more — so this is also what
/// [`normalize_xai_model_id`] rewrites retired ids onto. The OAuth proxy
/// (`cli-chat-proxy`) serves the same id, so key and browser sessions agree.
pub const XAI_DEFAULT_MODEL: &str = "grok-4.7";

/// Rewrite a retired / short Grok id onto one `api.x.ai` still serves.
///
/// Grok 4 and everything older were withdrawn, so a config saved back when
/// `grok-4` was the default now 404s on the next turn — the user changed
/// nothing, the model went away underneath them. Only **exact** retired ids are
/// rewritten: current ids (`grok-4.3`, `grok-4.20-*`, `grok-build-0.1`) and the
/// `grok-imagine-*` image/video families must pass through untouched, which is
/// why this is an explicit list and not a `grok-4` prefix match.
pub fn normalize_xai_model_id(model: &str) -> String {
    let m = model.trim();
    if m.is_empty() {
        return XAI_DEFAULT_MODEL.to_string();
    }
    const RETIRED: &[&str] = &[
        "grok",
        "grok-latest",
        "grok-beta",
        "grok-2",
        "grok-2-latest",
        "grok-2-1212",
        "grok-2-vision-1212",
        "grok-3",
        "grok-3-latest",
        "grok-3-fast",
        "grok-3-mini",
        "grok-3-mini-fast",
        "grok-4",
        "grok-4-latest",
        "grok-4-0709",
        "grok-4-fast",
        "grok-4-fast-reasoning",
        "grok-4-fast-non-reasoning",
        "grok-code-fast-1",
    ];
    if RETIRED.contains(&m) {
        return XAI_DEFAULT_MODEL.to_string();
    }
    m.to_string()
}

/// Current Gemini id on the first-party Gemini API: Google's recommended model
/// for new projects (GA 2026-11-12, free tier included). `gemini-3.8-flash`
/// stays served as the previous-generation Flash.
pub const GOOGLE_DEFAULT_MODEL: &str = "gemini-4-hydrogen";

/// Rewrite a retired Gemini id onto one the Gemini API still serves.
///
/// `gemini-3-pro` appears in neither Google's model list nor its deprecation
/// table, and `gemini-3-pro-preview` was shut down on 2026-03-09. Matching is
/// exact and never by prefix: `gemini-3-pro-image`, `gemini-3.6-flash`,
/// `gemini-3.5-flash*` and every `gemini-3.1-*` are current and must survive.
pub fn normalize_google_model_id(model: &str) -> String {
    let m = model.trim();
    if m.is_empty() {
        return GOOGLE_DEFAULT_MODEL.to_string();
    }
    const RETIRED: &[&str] = &[
        "gemini-3-pro",
        "gemini-3-pro-preview",
        "gemini-2.5-pro",
        "gemini-2.5-pro-preview-03-25",
        "gemini-2.5-pro-preview-05-06",
        "gemini-2.5-pro-preview-06-05",
        "gemini-1.5-pro",
        "gemini-1.5-pro-latest",
        "gemini-1.0-pro",
        "gemini-pro",
    ];
    if RETIRED.contains(&m) {
        return GOOGLE_DEFAULT_MODEL.to_string();
    }
    m.to_string()
}

/// Default model for Antigravity, as `agy acp` names it (its `model` session
/// option, 2026-12-01). The thinking level is a separate option there, set
/// from nur's reasoning effort.
pub const ANTIGRAVITY_DEFAULT_MODEL: &str = "gemini-4-hydrogen";

/// Rewrite a saved Antigravity model id onto one `agy acp` offers.
///
/// Tiered ids from the old Cloud Code route (`gemini-4-hydrogen-high`) drop
/// the tier, which is now the effort setting. Retired Gemini ids land on the
/// default. Other ids pass through, so a model agy adds later works and one it
/// does not offer fails with agy's list instead of being swapped silently.
pub fn normalize_antigravity_model_id(model: &str) -> String {
    let m = model.trim();
    let m = m.strip_prefix("models/").unwrap_or(m).trim();
    if m.is_empty() {
        return ANTIGRAVITY_DEFAULT_MODEL.to_string();
    }
    for tier in ["-xhigh", "-high", "-medium", "-low"] {
        if let Some(base) = m.strip_suffix(tier) {
            if base.starts_with("gemini-4-") {
                return base.to_string();
            }
        }
    }
    const RETIRED: &[&str] = &[
        "gemini-3.8-flash",
        "gemini-3.8-flash-high",
        "gemini-3.8-flash-medium",
        "gemini-3.8-flash-low",
        "gemini-3.7-flash",
        "gemini-3.6-flash",
        "gemini-3.5-flash",
        "gemini-3.1-pro-preview",
        "gemini-3-pro-preview",
        "gemini-3-pro",
        "gemini-2.5-flash",
        "gemini-2.5-pro",
        "gemini-2.5-pro-preview-03-25",
        "gemini-2.5-pro-preview-05-06",
        "gemini-2.5-pro-preview-06-05",
    ];
    if RETIRED.contains(&m) {
        return ANTIGRAVITY_DEFAULT_MODEL.to_string();
    }
    m.to_string()
}

/// Current general-purpose DeepSeek id (V4.1-Flash; the legacy
/// `deepseek-v4-flash` name is still accepted and served by the same model).
pub const DEEPSEEK_DEFAULT_MODEL: &str = "deepseek-flash";

/// Official Meta Model API default ([models](https://dev.meta.ai/docs/models)).
pub const META_DEFAULT_MODEL: &str = "muse-spark-1.3";

/// Z.AI general (prepaid / resource package) OpenAI-compatible host.
pub const ZHIPU_BASE_URL: &str = "https://api.z.ai/api/paas/v4";

/// Z.AI GLM Coding Plan OpenAI-compatible host.
///
/// Official ZCode / Coding Plan docs: do **not** use `/api/paas/v4` for a
/// Coding Plan key. See https://zcode.z.ai/en/docs/configuration
pub const ZHIPU_CODING_BASE_URL: &str = "https://api.z.ai/api/coding/paas/v4";

/// GLM-5.3 is the Coding Plan flagship. The general `paas/v4` API still
/// documents `glm-5.2` in its HTTP examples; Coding Plan routes 5.2/5.1
/// requests to 5.3.
pub const ZHIPU_DEFAULT_MODEL: &str = "glm-5.3";
pub const ZHIPU_CODING_DEFAULT_MODEL: &str = "glm-5.3";

/// Paper Instruments' Ultramarine API. One model (`ultramarine-1-flash`, a
/// GLM-5.3 Flash post-train for finance, law, consulting and operations work)
/// behind Chat Completions, Responses and Messages on the same key. Reasoning
/// is mandatory there: `reasoning_effort` takes `low`/`high`/`max` only, and
/// `developer` messages, `store`, `metadata` and `service_tier` are 400s, so
/// nur speaks Chat Completions with a `system` message and the effort on the
/// top-level field. Docs: <https://docs.paperinstruments.com/docs/ultramarine>.
pub const PAPERINSTRUMENTS_BASE_URL: &str = "https://api.paperinstruments.com/v1";
pub const PAPERINSTRUMENTS_DEFAULT_MODEL: &str = "ultramarine-1-flash";

/// Morph's general inference API: open-weight models (GLM-5.3, Kimi K3,
/// DeepSeek V4.1 Flash, 1M context, tools on every one) on Morph's own stack,
/// behind OpenAI Chat Completions with one key that also drives Fast Apply,
/// WarpGrep and Compact. Prefix caching follows the `x-session-id` header.
/// Effort is per model family: the DeepSeek snapshots take the top-level
/// `reasoning_effort` (`low`/`high`/`xhigh`/`max`), the rest `reasoning.effort`
/// (`low`/`medium`/`high`). The abliterated DeepSeek snapshot is approval-gated
/// (morphllm.com/privileged-access) and served under the id Morph issues with
/// access. Docs: <https://docs.morphllm.com/endpoints>.
pub const MORPH_BASE_URL: &str = "https://api.morphllm.com/v1";
pub const MORPH_DEFAULT_MODEL: &str = "morph-glm53-744b";

/// Rewrite the retired DeepSeek aliases.
///
/// DeepSeek removes `deepseek-chat` and `deepseek-reasoner` on
/// **2026-07-24 15:59 UTC**. They were the non-thinking and thinking modes of
/// `deepseek-v4-flash`, so the id swap is behaviour-neutral — nur drives
/// reasoning depth through its own effort setting, not the model id.
/// Rewrite Meta Model API ids that the current catalog no longer serves.
///
/// Official lineup is Muse Spark (`muse-spark-1.3` default, `1.3-contributor`,
/// `1.2`, `1.2-contributor`, `1.1`). The former Llama 4 stock default 404s.
pub fn normalize_meta_model_id(model: &str) -> String {
    let m = model.trim();
    if m.is_empty() {
        return META_DEFAULT_MODEL.to_string();
    }
    let lower = m.to_ascii_lowercase();
    if lower.starts_with("llama-4-maverick") || lower.starts_with("llama-4-scout") {
        return META_DEFAULT_MODEL.to_string();
    }
    m.to_string()
}

pub fn normalize_deepseek_model_id(model: &str) -> String {
    let m = model.trim();
    if m.is_empty() {
        return DEEPSEEK_DEFAULT_MODEL.to_string();
    }
    const RETIRED: &[&str] = &["deepseek-chat", "deepseek-reasoner", "deepseek-coder"];
    if RETIRED.contains(&m) {
        return DEEPSEEK_DEFAULT_MODEL.to_string();
    }
    m.to_string()
}

/// NVIDIA's hosted catalog dropped `meta/llama-3.3-70b-instruct`; this is
/// a tool-calling general model its `/v1/models` still lists (2026-10-29).
pub const NVIDIA_DEFAULT_MODEL: &str = "minimaxai/minimax-m3.1-flash";

/// Current Inception id — their catalog returns exactly this one model.
pub const INCEPTION_DEFAULT_MODEL: &str = "mercury-2";

/// Rewrite retired Inception ids; `mercury-coder` is gone from the catalog.
pub fn normalize_inception_model_id(model: &str) -> String {
    let m = model.trim();
    if m.is_empty() {
        return INCEPTION_DEFAULT_MODEL.to_string();
    }
    const RETIRED: &[&str] = &["mercury-coder", "mercury", "mercury-coder-small"];
    if RETIRED.contains(&m) {
        return INCEPTION_DEFAULT_MODEL.to_string();
    }
    m.to_string()
}

/// Rewrite a saved model id that its provider has since retired.
///
/// Providers withdraw ids out from under a config that has one pinned: the user
/// changed nothing, and their next turn 404s with no hint why. Only providers
/// with a *confirmed* retirement get an arm here — everything else passes
/// through untouched, because a wrong rewrite breaks a working setup, which is
/// strictly worse than a stale-but-serving id.
pub fn normalize_model_for(provider_id: &str, model: &str) -> String {
    match provider_id {
        "xai" => normalize_xai_model_id(model),
        "google" => normalize_google_model_id(model),
        "deepseek" => normalize_deepseek_model_id(model),
        "inception" => normalize_inception_model_id(model),
        "meta" => normalize_meta_model_id(model),
        "antigravity" => normalize_antigravity_model_id(model),
        "github-models" => normalize_github_models_model_id(model),
        _ => match retired_model_replacement(provider_id, model.trim()) {
            Some(replacement) => replacement.to_string(),
            None => model.trim().to_string(),
        },
    }
}

/// Exact ids a provider has withdrawn, with the replacement it names (or the
/// catalog default where it names none). Each row is a retirement confirmed
/// against the provider's own deprecation page or a live 404 / missing
/// `/models` entry; dates are the shutdowns.
const RETIRED_MODELS: &[(&str, &str, &str)] = &[
    // console.groq.com/docs/deprecations
    ("groq", "llama-3.3-70b-versatile", "openai/gpt-oss-120b"), // 2026-08-16
    ("groq", "llama-3.1-8b-instant", "openai/gpt-oss-20b"),     // 2026-08-16
    ("groq", "qwen/qwen3-32b", "openai/gpt-oss-120b"),          // 2026-07-17
    (
        "groq",
        "meta-llama/llama-4-scout-17b-16e-instruct",
        "openai/gpt-oss-120b",
    ), // 2026-07-17
    (
        "groq",
        "moonshotai/kimi-k2-instruct-0905",
        "openai/gpt-oss-120b",
    ), // 2026-04-15
    (
        "groq",
        "meta-llama/llama-4-maverick-17b-128e-instruct",
        "openai/gpt-oss-120b",
    ), // 2026-03-09
    ("groq", "qwen/qwen3.6-27b", "qwen/qwen3.8-27b"),           // 2026-09-14
    // docs.fireworks.ai/updates/changelog: serverless removal 2026-05-14
    (
        "fireworks",
        "accounts/fireworks/models/llama-v3p3-70b-instruct",
        "accounts/fireworks/models/glm-5p3",
    ),
    // baseten.co changelog: DeepSeek V3 0324 deprecation notice
    ("baseten", "deepseek-ai/DeepSeek-V3-0324", "zai-org/GLM-5.3"),
    // Gone from the serverless /models list (2026-10-29)
    (
        "friendli",
        "Qwen/Qwen3-235B-A22B-Instruct-2507",
        "zai-org/GLM-5.3",
    ),
    (
        "nvidia",
        "meta/llama-3.3-70b-instruct",
        NVIDIA_DEFAULT_MODEL,
    ),
    // 404 "please check the model you provided" (2026-10-29)
    ("poolside", "poolside/laguna-m.1", "poolside/laguna-s-2.1"),
    // Copilot /models no longer lists it; chat answers model_not_supported
    ("github-copilot", "gpt-5.5", GITHUB_COPILOT_DEFAULT_MODEL),
];

/// GitHub Copilot's inference API.
pub const GITHUB_COPILOT_BASE_URL: &str = "https://api.githubcopilot.com";
/// The model every Copilot plan includes. `/models` no longer lists `gpt-5.5`
/// (its chat answers `model_not_supported`), and Copilot Free with a `gh`
/// token serves this one only (2026-10-29). Copilot ids are bare, never
/// `publisher/model`.
pub const GITHUB_COPILOT_DEFAULT_MODEL: &str = "gpt-4.1";

/// Routes that speak GitHub Copilot's API: Copilot itself, and GitHub Models,
/// whose own service GitHub retired and whose sign-in Copilot accepts.
pub fn is_copilot_route(provider_id: &str) -> bool {
    matches!(provider_id, "github-copilot" | "github-models")
}

/// A GitHub Models id (`openai/gpt-5`, `meta/Llama-…`) has no Copilot
/// counterpart by name, so it lands on the default; a bare id is a Copilot
/// model the user picked and passes through.
fn normalize_github_models_model_id(model: &str) -> String {
    let m = model.trim();
    if m.is_empty() || m.contains('/') {
        GITHUB_COPILOT_DEFAULT_MODEL.to_string()
    } else {
        m.to_string()
    }
}

/// Glama's gateway moved under glama.ai; `gateway.glama.ai` no longer
/// resolves (2026-10-29).
pub const GLAMA_BASE_URL: &str = "https://glama.ai/api/gateway/openai/v1";
/// Hyperbolic decommissioned `api.hyperbolic.xyz/v1` ("This inference
/// endpoint has been decommissioned") and relaunched inference here, on
/// `sk_live_` keys from app.hyperbolic.ai (HyperbolicLabs/hyperbolic-ts#29).
pub const HYPERBOLIC_BASE_URL: &str = "https://api.hyperbolic.ai/inference/v1";

/// Hosts a provider moved off, with where it went. A saved config still
/// pointing at the old one would fail on every turn (DNS or 404).
const RETIRED_BASE_URLS: &[(&str, &str, &str)] = &[
    ("glama", "https://gateway.glama.ai/v1", GLAMA_BASE_URL),
    (
        "hyperbolic",
        "https://api.hyperbolic.xyz/v1",
        HYPERBOLIC_BASE_URL,
    ),
    (
        "github-models",
        "https://models.github.ai/inference",
        GITHUB_COPILOT_BASE_URL,
    ),
];

/// Is `base_url` the provider's own host (catalog or OAuth route), rather than
/// a proxy or self-hosted endpoint the user pointed it at? Model retirements
/// are facts about the provider's host; a proxy may still serve the old id.
pub fn uses_catalog_host(provider_id: &str, base_url: &str) -> bool {
    let base = base_url.trim().trim_end_matches('/');
    if base.is_empty() {
        return true;
    }
    let same = |known: &str| known.trim_end_matches('/').eq_ignore_ascii_case(base);
    by_id(provider_id).is_some_and(|p| same(p.base_url))
        || oauth_base_url(provider_id).is_some_and(same)
        || moved_base_url(provider_id, base).is_some()
}

/// The current host for a saved `base_url` its provider has moved off.
/// Custom hosts (proxies, mirrors) are never matched.
pub fn moved_base_url(provider_id: &str, base_url: &str) -> Option<&'static str> {
    let base = base_url.trim().trim_end_matches('/');
    RETIRED_BASE_URLS
        .iter()
        .find(|(provider, old, _)| *provider == provider_id && old.eq_ignore_ascii_case(base))
        .map(|(_, _, new)| *new)
}

fn retired_model_replacement(provider_id: &str, model: &str) -> Option<&'static str> {
    RETIRED_MODELS
        .iter()
        .find(|(provider, retired, _)| *provider == provider_id && *retired == model)
        .map(|(_, _, replacement)| *replacement)
}

/// Strip `opencode-go/` or `opencode/` from a picker / config model id.
pub fn opencode_bare_model_id(id: &str) -> String {
    let trimmed = id.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("opencode-go/") {
        trimmed["opencode-go/".len()..].trim().to_string()
    } else if lower.starts_with("opencode/") {
        trimmed["opencode/".len()..].trim().to_string()
    } else {
        trimmed.to_string()
    }
}

/// OpenCode Zen free models (and Go's unlimited Ox Alpha Free alias).
///
/// These must never hit `/zen/go/v1`. Go's monthly quota 429s them even though
/// OpenCode desktop keeps serving them via Zen (`opencode/big-pickle`,
/// `*-free`, `x-preview-f-free`). The Go family prefixes (`mimo`, `deepseek`,
/// ...) would otherwise swallow `mimo-v2.5-free` / `deepseek-v4-flash-free`.
pub fn is_opencode_free_model(id: &str) -> bool {
    let bare = opencode_bare_model_id(id).to_ascii_lowercase();
    if bare.is_empty() {
        return false;
    }
    if bare.ends_with("-free") {
        return true;
    }
    matches!(
        bare.as_str(),
        "big-pickle" | "ox-alpha-free" | "x-preview-f-free"
    )
}

/// Canonical Zen id for a free model. Go lists Ox Alpha Free as `ox-alpha-free`;
/// Zen serves the same model as `x-preview-f-free`.
pub fn opencode_zen_free_wire_id(id: &str) -> String {
    let bare = opencode_bare_model_id(id);
    if bare.eq_ignore_ascii_case("ox-alpha-free") {
        "x-preview-f-free".to_string()
    } else {
        bare
    }
}

/// Friendly catalog name for cryptic OpenCode ids, shown as a suffix label in
/// the model picker (and matched by its filter) so models stay findable by the
/// names OpenCode uses for them. The picker lists free models under their Zen
/// wire id only, so `x-preview-f-free` must surface its Go-catalog alias.
/// Friendly suffix for Nous Portal model ids in the picker. The Portal serves
/// OpenRouter-style slugs (`vendor/model`, `:free` tier markers) — surface a
/// FREE badge for zero-cost tiers so they're easy to spot.
pub fn nous_model_alias(id: &str) -> Option<&'static str> {
    let bare = id.rsplit('/').next().unwrap_or(id);
    if id.eq_ignore_ascii_case("stealth/ox-alpha") {
        Some("Ox Alpha · Nous flagship")
    } else if bare.ends_with(":free") || id.ends_with(":free") {
        Some("free")
    } else {
        None
    }
}

pub fn opencode_model_alias(id: &str) -> Option<&'static str> {
    let bare = opencode_bare_model_id(id);
    match bare.to_ascii_lowercase().as_str() {
        "x-preview-f-free" | "ox-alpha-free" => Some("Ox Alpha Free"),
        _ => None,
    }
}

/// Whether a bare model id (or one with `opencode-go/` prefix) belongs on the
/// OpenCode **Go** endpoint (`/zen/go/v1`) rather than Zen (`/zen/v1`).
///
/// Go serves the low-cost coding catalog:
/// `kimi-k3`, `kimi-k2.7-code`, `kimi-k2.6`, `glm-5.2`, `glm-5.1`, `qwen3.7-max`,
/// `qwen3.7-plus`, `qwen3.6-plus`, `deepseek-v4-pro/flash`, `mimo-v2.5/pro`,
/// `minimax-m3/m2.7`, etc. Zen serves Claude/GPT/Gemini/Grok. Some ids like
/// `grok-4.5` exist in both; they intentionally return **false** here so a
/// bare `grok-4.5` stays on Zen (works for Zen-only keys) and only
/// `opencode-go/grok-4.5` forces Go — the picker always offers both forms.
///
/// Free models (`*-free`, `big-pickle`, `ox-alpha-free`) always return false,
/// even with an `opencode-go/` prefix.
pub fn is_opencode_go_model(id: &str) -> bool {
    let trimmed = id.trim();
    if trimmed.is_empty() {
        return false;
    }
    if is_opencode_free_model(trimmed) {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    // Explicit Go route prefix always means Go (except free models, above).
    if lower.starts_with("opencode-go/") {
        return true;
    }
    let bare = opencode_bare_model_id(&lower);
    // Go-exclusive families observed in
    // https://julien.cloud/opencode-go-models/ + https://opencode.ai/docs/go/.
    // `grok-` is deliberately excluded — it exists in both Zen and Go, and a
    // Zen-only credential would break if bare `grok-4.5` were forced to Go.
    const GO_PREFIXES: &[&str] = &["kimi-", "glm-", "qwen", "mimo", "minimax", "deepseek"];
    GO_PREFIXES.iter().any(|p| bare.starts_with(p))
}

/// Return the canonical bare model id and the correct OpenCode base URL for a
/// picker entry that may be `opencode-go/<id>` or a bare Go-exclusive id like
/// `kimi-k3` / `glm-5.2`. Always returns a valid base URL (Zen or Go).
///
/// Free models always resolve to Zen, including Go's `ox-alpha-free` alias
/// (rewritten to Zen's `x-preview-f-free`).
pub fn normalize_opencode_selection(id: &str) -> (String, &'static str) {
    let trimmed = id.trim();
    if trimmed.is_empty() {
        return (String::new(), OPENCODE_ZEN_BASE_URL);
    }
    if is_opencode_free_model(trimmed) {
        return (opencode_zen_free_wire_id(trimmed), OPENCODE_ZEN_BASE_URL);
    }
    // Case-insensitive `opencode-go/` prefix — slice from the original string
    // by its byte length so `OpenCode-Go/Kimi-K3` still yields `Kimi-K3`.
    let lower = trimmed.to_ascii_lowercase();
    let (bare, had_prefix) = if lower.starts_with("opencode-go/") {
        let prefix_len = "opencode-go/".len();
        (trimmed[prefix_len..].trim().to_string(), true)
    } else {
        (trimmed.to_string(), false)
    };
    let bare_lower = bare.to_ascii_lowercase();
    let goes_to_go = had_prefix || {
        const GO_PREFIXES: &[&str] = &["kimi-", "glm-", "qwen", "mimo", "minimax", "deepseek"];
        GO_PREFIXES.iter().any(|p| bare_lower.starts_with(p))
    };
    let base = if goes_to_go {
        OPENCODE_GO_BASE_URL
    } else {
        OPENCODE_ZEN_BASE_URL
    };
    (bare, base)
}

/// True while `base` is absent or an opencode.ai host - i.e. the Zen/Go host
/// split applies. A custom proxy/mirror base opts out of host forcing, so the
/// provider key is never sent past the endpoint the user configured.
pub fn opencode_host_split_applies(base: &str) -> bool {
    let b = base.trim().trim_end_matches('/').to_ascii_lowercase();
    b.is_empty() || b.contains("opencode.ai")
}

/// True when `base` targets the OpenCode Go endpoint: `/zen/go/v1` (with or
/// without `/v1`), the per-protocol `/inference/go/…` routes, or any other
/// `/go/` path on an opencode.ai host (a hand-typed `opencode.ai/go/v1` still
/// means Go).
pub fn is_opencode_go_base(base: &str) -> bool {
    let b = base.trim().trim_end_matches('/').to_ascii_lowercase();
    b.contains("/zen/go/")
        || b.ends_with("/zen/go")
        || (b.contains("opencode.ai") && (b.contains("/go/") || b.ends_with("/go")))
}

/// Per-request OpenCode host for `model`, honouring an already-selected Go
/// base for overlapping ids (`grok-4.5`, `gpt-5.6-luna`) while forcing free
/// models onto Zen even when config still points at `/zen/go/v1`.
pub fn opencode_request_route(model: &str, current_base: &str) -> (String, String) {
    let (bare, normalized) = normalize_opencode_selection(model);
    let custom = current_base.trim_end_matches('/');
    if !opencode_host_split_applies(custom) {
        return (bare, custom.to_string());
    }
    if is_opencode_free_model(model) {
        return (bare, OPENCODE_ZEN_BASE_URL.to_string());
    }
    if is_opencode_go_model(model) {
        return (bare, OPENCODE_GO_BASE_URL.to_string());
    }
    if is_opencode_go_base(custom) {
        let ml = bare.to_ascii_lowercase();
        // Go carries a few Claude and Gemini ids of its own (models.dev,
        // 2026-10-25); every other one is Zen-only.
        let on_go_too = ml.starts_with("claude-haiku-5") || ml.starts_with("gemini-4-argon");
        let zen_only = !on_go_too
            && (ml.contains("claude")
                || ml.contains("sonnet")
                || ml.contains("opus")
                || ml.contains("haiku")
                || ml.contains("gemini"));
        if zen_only {
            return (bare, OPENCODE_ZEN_BASE_URL.to_string());
        }
        return (bare, OPENCODE_GO_BASE_URL.to_string());
    }
    (bare, normalized.to_string())
}

/// Fallback fingerprint when `~/.grok/version.json` is absent: the current
/// stable Grok CLI (2026-10-29). The proxy refuses releases below
/// [`XAI_GROK_CLI_MIN_VERSION`] with 426.
pub const XAI_GROK_CLI_DEFAULT_VERSION: &str = "1.0.70";
pub const XAI_GROK_CLI_MIN_VERSION: &str = "0.1.202";

// ── Reasoning effort ───────────────────────────────────────────────────────
//
// Effort is not one ladder. OpenAI-shaped APIs take a `reasoning.effort`
// string, xAI takes only the two ends of it, Claude takes `output_config.effort`
// with rungs that depend on the model, Gemini budgets thinking in tokens, and
// every vendor keeps adding rungs (`minimal`, `xhigh` and `max` did not exist
// when this knob shipped). So the set is derived per route, and an unrecognised
// level is a *warning*, never a hard error — a rung a vendor added this morning
// has to work this morning.

/// Nur's effort ladder, weakest → strongest. Each route receives the nearest
/// rung it accepts. `ultracode` is nur's own top: the strongest rung the route
/// has, plus parallel subagent orchestration in the agent prompt; it is never
/// sent as a value. Names outside the ladder are forwarded verbatim.
pub const EFFORT_LADDER: &[&str] = &[
    "none",
    "minimal",
    "low",
    "medium",
    "high",
    "xhigh",
    "max",
    "ultracode",
];
/// OpenAI-shaped `reasoning.effort` rungs, also assumed for unknown routes.
const EFFORT_OPENAI: &[&str] = &["minimal", "low", "medium", "high", "xhigh"];
const EFFORT_OPENAI_MAX: &[&str] = &["none", "low", "medium", "high", "xhigh", "max"];
/// GPT-6 family (Astra, Sol, Luna): `none` and `minimal` are rejected.
const EFFORT_OPENAI_GPT6: &[&str] = &["low", "medium", "high", "xhigh", "max"];
/// Nous Portal's own effort ladder (Portal catalog `supported_efforts`):
/// `stealth/ox-alpha` and most reasoning routes take `max`/`high`/`low`.
/// Paper Instruments' Ultramarine API accepts exactly the same three rungs.
pub const EFFORT_NOUS: &[&str] = &["low", "high", "max"];
const EFFORT_REFUSELESS_DEEPSEEK: &[&str] = &["none", "low", "high", "max"];
/// Morph's DeepSeek V4.1 Flash snapshots: `reasoning_effort` takes these four
/// (`medium` and `minimal` are folded server-side, so nur sends a real rung).
const EFFORT_MORPH_DEEPSEEK: &[&str] = &["low", "high", "xhigh", "max"];
/// Morph's other fast models document `reasoning.effort` low/medium/high.
const EFFORT_MORPH: &[&str] = &["low", "medium", "high"];
/// GPT-OSS family (Groq, Together, Cerebras): three-rung scale.
const EFFORT_GPT_OSS: &[&str] = &["low", "medium", "high"];
/// Binary-toggle routes: off, or on at their single "on" rung. Groq Qwen
/// translates the on-rung to `default` at the wire boundary (`apply_chat_effort`);
/// the table keeps ladder rungs so `nearest_effort` clamping still works.
const EFFORT_BINARY_HIGH: &[&str] = &["none", "high"];
/// Fireworks Chat Completions: full scale plus `none` to disable.
const EFFORT_FIREWORKS: &[&str] = &["none", "low", "medium", "high", "max"];
/// Cohere compatibility API: exactly `none` and `high` (`low`/`medium` rejected).
const EFFORT_COHERE: &[&str] = &["none", "high"];
/// Kimi K3 family: `low, high, max` (default `max`); thinking cannot be disabled.
/// K2-era ids keep the legacy `thinking` toggle (see `apply_chat_effort`).
const EFFORT_KIMI_K3: &[&str] = &["low", "high", "max"];
/// DeepSeek Chat Completions `reasoning_effort`: the server maps
/// `minimal`/`low`→`low`, `medium`/`high`/`xhigh`→`high`, `max`/`ultra`→`max`,
/// so nur only ever sends a real rung.
const EFFORT_DEEPSEEK_CHAT: &[&str] = &["low", "high", "max"];
/// OpenRouter unified `reasoning.effort`: `low`/`medium`/`high` (it translates
/// effort↔budget per underlying model; `none` means omit — see `apply_chat_effort`).
const EFFORT_OPENROUTER: &[&str] = &["low", "medium", "high"];
/// Gemini native `thinkingLevel` (Cloud Code path only): LOW/MEDIUM/HIGH.
/// `MINIMAL` is deliberately absent — several Gemini models reject it, and the
/// nearest-rung rule folds `minimal` up to `low`. `none` floors to `low`.
pub(crate) const EFFORT_GEMINI: &[&str] = &["low", "medium", "high"];
/// Gemini 4 Neon and Hydrogen add `xhigh`; Carbon and Argon stop at `high`.
const EFFORT_GEMINI_XHIGH: &[&str] = &["low", "medium", "high", "xhigh"];

/// Does this Gemini id take the `xhigh` thinking level?
pub fn gemini_takes_xhigh(model: &str) -> bool {
    let bare = model.trim().to_ascii_lowercase();
    let bare = bare.rsplit('/').next().unwrap_or(&bare);
    bare.starts_with("gemini-4-hydrogen") || bare.starts_with("gemini-4-neon")
}

/// Is `model` one of Morph's DeepSeek snapshots (`morph-dsv4…`)?
pub fn is_morph_deepseek(model: &str) -> bool {
    model
        .trim()
        .to_ascii_lowercase()
        .rsplit('/')
        .next()
        .is_some_and(|bare| bare.starts_with("morph-dsv") || bare.contains("deepseek"))
}

/// Bare model id (vendor prefix stripped) for family checks.
fn bare_model_id(model: &str) -> String {
    model
        .trim()
        .to_ascii_lowercase()
        .rsplit('/')
        .next()
        .unwrap_or("")
        .to_string()
}

/// Groq GPT-OSS ids take the three-rung `reasoning_effort` scale; other Groq
/// reasoning models (Qwen) are a binary toggle (`none`/`default` on the wire).
pub fn model_supports_groq_gpt_oss(model: &str) -> bool {
    let bare = bare_model_id(model);
    bare.contains("gpt-oss") || bare.contains("gpt_oss")
}

/// Mistral reasoning models (current Small/Medium/Large, zai-glm via Mistral).
/// Non-reasoning Mistral models reject the effort field entirely.
pub fn model_supports_mistral_reasoning(model: &str) -> bool {
    let bare = bare_model_id(model);
    bare.contains("mistral-small")
        || bare.contains("mistral-medium")
        || bare.contains("mistral-large")
        || bare.contains("magistral")
        || bare.contains("glm")
        || bare.contains("zai")
}

/// Together GPT-OSS ids take the three-rung scale.
pub fn is_together_gpt_oss(model: &str) -> bool {
    bare_model_id(model).contains("gpt-oss")
}

/// Together DeepSeek V4 Pro: only `high`/`max` accepted server-side.
pub fn is_together_deepseek_pro(model: &str) -> bool {
    let bare = bare_model_id(model);
    bare.contains("deepseek") && (bare.contains("v4") || bare.contains("pro"))
}

/// Kimi K3 family: `reasoning_effort` low/high/max. K2-era ids keep the legacy
/// `thinking` toggle.
pub fn is_kimi_k3(model: &str) -> bool {
    let bare = bare_model_id(model);
    if bare.contains("k2") {
        return false;
    }
    bare.contains("k3") || bare.contains("kimi")
}
/// Perplexity Agent API `reasoning.effort` (one enum for every hosted model).
const EFFORT_PERPLEXITY: &[&str] = &["minimal", "low", "medium", "high", "xhigh", "max"];

/// Legacy Grok 3 mini exposes only the two ends.
const EFFORT_LOW_HIGH: &[&str] = &["low", "high"];
const EFFORT_GROK: &[&str] = &["low", "medium", "high", "xhigh"];

/// Claude `output_config.effort` rungs by model generation. `xhigh` arrived with
/// Opus 4.7; Opus 4.5 predates `max`.
const EFFORT_CLAUDE: &[&str] = &["low", "medium", "high", "xhigh", "max"];
const EFFORT_CLAUDE_NO_XHIGH: &[&str] = &["low", "medium", "high", "max"];
const EFFORT_CLAUDE_OPUS_4_5: &[&str] = &["low", "medium", "high"];

/// Rungs this route accepts for `model`, weakest to strongest, read from the
/// provider where it publishes them and from the static table otherwise.
///
/// Sources, most specific first: what the provider itself reported (its live
/// `/models` listing, an agent's `thought_level` options; see
/// [`record_live_efforts`]), then the models.dev catalog nur already fetches
/// for pricing, then [`static_effort_levels`]. Routes whose adapter rewrites
/// effort (a binary toggle, a legacy thinking switch, a per-model 400) keep
/// the static rule, and a gateway only offers discovered rungs its wire takes.
///
/// Empty means there is no effort control at all: callers omit the field
/// rather than send a value the endpoint will reject.
pub fn effort_levels(provider_id: &str, model: &str) -> &'static [&'static str] {
    let fixed = static_effort_levels(provider_id, model);
    match effort_discovery(provider_id) {
        EffortDiscovery::Off => fixed,
        EffortDiscovery::Direct => discovered_efforts(provider_id, model).unwrap_or(fixed),
        EffortDiscovery::WithinStatic => match discovered_efforts(provider_id, model) {
            Some(found) => intern_ladder(found.iter().copied().filter(|rung| fixed.contains(rung))),
            None => fixed,
        },
    }
}

/// How far a route trusts discovered effort rungs.
enum EffortDiscovery {
    /// The adapter rewrites effort per route; keep the static rule.
    Off,
    /// First-party APIs that take the rung names as published.
    Direct,
    /// Pass-through gateways: discovered rungs, but only ones the OpenAI-shaped
    /// field they forward accepts.
    WithinStatic,
}

fn effort_discovery(provider_id: &str) -> EffortDiscovery {
    match provider_id {
        "openai" | "openai-cc" | "anthropic" | "google" | "google-oauth" | "antigravity"
        | "xai" | "openrouter" => EffortDiscovery::Direct,
        // No effort field at all, or an adapter that translates rungs.
        "minimax" | "meta" | "ollama" | "llamacpp" | "lmstudio" | "github-copilot"
        | "github-models" | "nous" | "paperinstruments" | "refuseless" | "morph" | "perplexity"
        | "groq" | "mistral" | "together" | "fireworks" | "cohere" | "kimi" | "moonshot"
        | "zhipu" | "deepseek" | "qwen" | "vllm" => EffortDiscovery::Off,
        _ => EffortDiscovery::WithinStatic,
    }
}

/// Live rungs the provider reported, else the models.dev catalog's.
fn discovered_efforts(provider_id: &str, model: &str) -> Option<&'static [&'static str]> {
    if let Some(live) = live_efforts()
        .read()
        .ok()?
        .get(&live_key(provider_id, model))
    {
        return Some(live);
    }
    let values = crate::pricing::catalog_efforts(provider_id, model)?;
    Some(intern_ladder(values.iter().map(String::as_str)))
}

fn live_key(provider_id: &str, model: &str) -> String {
    format!("{provider_id}::{}", bare_model_id(model))
}

fn live_efforts(
) -> &'static std::sync::RwLock<std::collections::HashMap<String, &'static [&'static str]>> {
    static LIVE: std::sync::OnceLock<
        std::sync::RwLock<std::collections::HashMap<String, &'static [&'static str]>>,
    > = std::sync::OnceLock::new();
    LIVE.get_or_init(Default::default)
}

/// Record the effort rungs a provider reported for `model` (its `/models`
/// listing, an agent's options). Names nur does not know are dropped; an empty
/// list records "no effort control".
pub fn record_live_efforts(provider_id: &str, model: &str, values: &[String]) {
    let ladder = intern_ladder(values.iter().map(String::as_str));
    if let Ok(mut map) = live_efforts().write() {
        map.insert(live_key(provider_id, model), ladder);
    }
}

/// Pull per-model effort rungs out of a `/models` response body: OpenRouter's
/// `reasoning.supported_efforts`, a top-level `supported_efforts` (Nous
/// Portal), Copilot-style `capabilities.supports.reasoning_effort` arrays.
/// Models that publish nothing are left to the other sources.
pub fn record_efforts_from_listing(provider_id: &str, body: &str) {
    let Ok(json) = serde_json::from_str::<serde_json::Value>(body) else {
        return;
    };
    let entries = json
        .get("data")
        .or_else(|| json.get("models"))
        .and_then(|v| v.as_array())
        .or_else(|| json.as_array());
    let Some(entries) = entries else {
        return;
    };
    for entry in entries {
        let Some(id) = entry.get("id").and_then(|v| v.as_str()) else {
            continue;
        };
        let efforts = entry
            .pointer("/reasoning/supported_efforts")
            .or_else(|| entry.get("supported_efforts"))
            .or_else(|| entry.pointer("/capabilities/supports/reasoning_effort"))
            .and_then(|v| v.as_array());
        if let Some(efforts) = efforts {
            let values: Vec<String> = efforts
                .iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect();
            record_live_efforts(provider_id, id, &values);
        }
    }
}

/// A rung set as a static slice in ladder order, interned so every surface
/// can keep returning `&'static [&'static str]`. Unknown names are dropped.
fn intern_ladder<'a>(values: impl Iterator<Item = &'a str>) -> &'static [&'static str] {
    let mut rungs: Vec<&'static str> = values
        .filter_map(|v| {
            let name = canonical_effort(v);
            EFFORT_LADDER
                .iter()
                .copied()
                .find(|rung| *rung == name && *rung != "ultracode")
        })
        .collect();
    rungs.sort_by_key(|rung| EFFORT_LADDER.iter().position(|l| l == rung));
    rungs.dedup();
    static INTERNED: std::sync::OnceLock<std::sync::Mutex<Vec<&'static [&'static str]>>> =
        std::sync::OnceLock::new();
    let mut table = INTERNED
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if let Some(found) = table.iter().find(|ladder| **ladder == rungs.as_slice()) {
        return found;
    }
    let leaked: &'static [&'static str] = Box::leak(rungs.into_boxed_slice());
    table.push(leaked);
    leaked
}

/// The hand-kept rung table: the fallback when no source reports rungs, and
/// the rule for routes whose adapter rewrites effort.
pub fn static_effort_levels(provider_id: &str, model: &str) -> &'static [&'static str] {
    match provider_id {
        // MiniMax's Anthropic-compatible route has no effort control, and Meta's
        // Model API has no verified reasoning-effort control: nothing goes on
        // the wire. Local runtimes (except vLLM) likewise omit it.
        // Gemini's native Cloud Code path takes `thinkingLevel` (see
        // `gemini_thinking_level`); its OpenAI-compat host takes
        // `reasoning_effort` (see `apply_chat_effort`).
        "minimax" | "meta" | "ollama" | "llamacpp" | "lmstudio" => &[],
        "google" | "antigravity" | "google-oauth" if gemini_takes_xhigh(model) => {
            EFFORT_GEMINI_XHIGH
        }
        "google" | "antigravity" | "google-oauth" => EFFORT_GEMINI,
        "anthropic" => claude_effort_levels(model),
        "xai" => {
            let model = model.to_ascii_lowercase();
            if model.starts_with("grok-3-mini") {
                EFFORT_LOW_HIGH
            } else if model.starts_with("grok-4.5") {
                EFFORT_CLAUDE_OPUS_4_5
            } else {
                EFFORT_GROK
            }
        }
        "openai" | "openai-cc" if model == "gpt-5.6" || model.starts_with("gpt-5.6-") => {
            EFFORT_OPENAI_MAX
        }
        "openai" | "openai-cc" if model.starts_with("gpt-6") => EFFORT_OPENAI_GPT6,
        // Copilot forwards `reasoning.effort` to its GPT-5+ (Responses) models
        // and 400s it everywhere else ("model gpt-4.1-2025-04-14 does not
        // support reasoning effort"), Claude and Gemini included.
        "github-copilot" | "github-models" => {
            let model = model.to_ascii_lowercase();
            if model.starts_with("gpt-6") {
                EFFORT_OPENAI_GPT6
            } else if model == "gpt-5.6" || model.starts_with("gpt-5.6-") {
                EFFORT_OPENAI_MAX
            } else if model.starts_with("gpt-5") {
                EFFORT_OPENAI
            } else {
                &[]
            }
        }
        "nous" | "paperinstruments" => EFFORT_NOUS,
        "refuseless" if model.starts_with("deepseek-v4.1-flash-") => EFFORT_REFUSELESS_DEEPSEEK,
        "refuseless"
            if matches!(
                model,
                "glm-5.3-abliterated" | "glm-5.3-flash-abliterated" | "minimax-m3.1-flash"
            ) =>
        {
            EFFORT_NOUS
        }
        "refuseless" => &[],
        "morph" if is_morph_deepseek(model) => EFFORT_MORPH_DEEPSEEK,
        "morph" => EFFORT_MORPH,
        "perplexity" => EFFORT_PERPLEXITY,
        "openrouter" => EFFORT_OPENROUTER,
        "groq" if model_supports_groq_gpt_oss(model) => EFFORT_GPT_OSS,
        "groq" => EFFORT_BINARY_HIGH,
        "mistral" if model_supports_mistral_reasoning(model) => EFFORT_BINARY_HIGH,
        "mistral" => &[],
        "together" if is_together_gpt_oss(model) => EFFORT_GPT_OSS,
        "together" if is_together_deepseek_pro(model) => EFFORT_NOUS,
        "together" => EFFORT_GPT_OSS,
        "fireworks" => EFFORT_FIREWORKS,
        "cohere" => EFFORT_COHERE,
        "kimi" | "moonshot" if is_kimi_k3(model) => EFFORT_KIMI_K3,
        "kimi" | "moonshot" => EFFORT_LOW_HIGH,
        "zhipu" => EFFORT_KIMI_K3,
        "deepseek" => EFFORT_DEEPSEEK_CHAT,
        "qwen" => EFFORT_BINARY_HIGH,
        "vllm" => EFFORT_OPENAI,
        _ => passthrough_effort_levels(model),
    }
}

/// Rungs for a route that forwards an OpenAI-shaped `reasoning_effort` to
/// whatever model it hosts: the OpenAI enum, narrowed to what the model family
/// accepts. A gateway serving Claude or Gemini must not be offered `minimal`
/// (neither takes it) or `xhigh` on a model without it; GPT-6 rejects `minimal`.
fn passthrough_effort_levels(model: &str) -> &'static [&'static str] {
    const LOW_TO_HIGH: &[&str] = &["low", "medium", "high"];
    const LOW_TO_XHIGH: &[&str] = &["low", "medium", "high", "xhigh"];
    let bare = bare_model_id(model);
    if bare.starts_with("claude") {
        return match claude_effort_levels(&bare) {
            [] => &[],
            levels if levels.contains(&"xhigh") => LOW_TO_XHIGH,
            _ => LOW_TO_HIGH,
        };
    }
    if bare.starts_with("gemini") {
        return if gemini_takes_xhigh(&bare) {
            LOW_TO_XHIGH
        } else {
            LOW_TO_HIGH
        };
    }
    if bare.starts_with("gpt-6") {
        return LOW_TO_XHIGH;
    }
    if bare.starts_with("grok-3-mini") {
        return EFFORT_LOW_HIGH;
    }
    EFFORT_OPENAI
}

/// The rung a route actually receives for the saved effort, or `None` when
/// nothing goes on the wire. `levels` is the route's ladder as the client
/// sees it (`ApiClient::effort_levels`: empty when it sends no effort field).
/// Every surface that shows effort reads this, so what is shown is what is
/// sent.
pub fn effective_effort(levels: &[&'static str], saved: &str) -> Option<String> {
    nearest_in(levels, saved)
}

/// The effort choices to offer on a route: the rungs it accepts, then
/// `ultracode` (its strongest rung plus subagent fan-out), which works
/// everywhere because the fan-out does not depend on the wire field.
pub fn effort_menu(levels: &[&'static str]) -> Vec<&'static str> {
    let mut menu = levels.to_vec();
    menu.push("ultracode");
    menu
}

/// Short effort tag for status lines: the rung sent, `ultracode` when that is
/// the saved mode, or `default` when the route takes no effort field and the
/// model's own default applies.
pub fn effort_display(levels: &[&'static str], saved: &str) -> String {
    if canonical_effort(saved) == "ultracode" {
        return "ultracode".into();
    }
    effective_effort(levels, saved).unwrap_or_else(|| "default".into())
}

/// Claude's effort rungs for `model`, after the Messages adapter's alias
/// resolution (`sonnet` → `claude-sonnet-5`). Empty where the model has no
/// effort control (Haiku, Sonnet 4.5 and older): sending one is a 400.
pub fn claude_effort_levels(model: &str) -> &'static [&'static str] {
    let id = crate::api::anthropic::normalize_model_id(model).to_ascii_lowercase();
    let mut parts = id.split(['-', '.']);
    if !parts.any(|part| part == "claude") {
        return &[];
    }
    let family = parts.next().unwrap_or("");
    // Dated snapshots (`-20251101`) are not a minor version.
    let mut version = parts
        .map_while(|part| part.parse::<u32>().ok())
        .filter(|n| *n < 100);
    let major = version.next().unwrap_or(0);
    let minor = version.next().unwrap_or(0);
    match family {
        "mythos" if id == "claude-mythos-preview" => EFFORT_CLAUDE_NO_XHIGH,
        "fable" | "mythos" => EFFORT_CLAUDE,
        "opus" | "sonnet" if major >= 5 || (major == 4 && minor >= 7) => EFFORT_CLAUDE,
        "opus" | "sonnet" if major == 4 && minor == 6 => EFFORT_CLAUDE_NO_XHIGH,
        "opus" if major == 4 && minor == 5 => EFFORT_CLAUDE_OPUS_4_5,
        _ => &[],
    }
}

/// Does this route take a reasoning-effort name on the wire?
pub fn supports_effort(provider_id: &str, model: &str) -> bool {
    !effort_levels(provider_id, model).is_empty()
}

/// A typed effort name as a ladder rung: case, padding, and the aliases people
/// use (`med`, `extra`, `ultra`). Unknown names pass through unchanged.
pub fn canonical_effort(input: &str) -> String {
    let name = input.trim().to_ascii_lowercase();
    match name.as_str() {
        "med" => "medium".to_string(),
        "extra" | "x-high" | "extra-high" | "extrahigh" => "xhigh".to_string(),
        "maximum" => "max".to_string(),
        "ultra" | "ultra-code" => "ultracode".to_string(),
        _ => name,
    }
}

/// The rung this route will actually accept for a requested `want`.
///
/// - `None` when the route has no effort control (omit the field entirely).
/// - The request unchanged when the route lists it, **or** when the level is
///   one nur does not know: an unknown name is far more likely to be a rung the
///   vendor just added than a typo, and refusing it would make nur the reason a
///   new capability is unreachable.
/// - Otherwise the closest rung it does support, by position on [`EFFORT_LADDER`]
///   (so `xhigh` on a low/high provider lands on `high`, and `max` or
///   `ultracode` land on the route's strongest rung). Ties round **up**:
///   `medium` is equidistant from `low` and `high` on a two-rung provider, and
///   quietly downgrading every session there is a worse failure than spending a
///   little more.
pub fn nearest_effort(provider_id: &str, model: &str, want: &str) -> Option<String> {
    nearest_in(effort_levels(provider_id, model), want)
}

/// [`nearest_effort`] over an explicit ladder.
pub fn nearest_in(levels: &[&'static str], want: &str) -> Option<String> {
    let mut want = canonical_effort(want);
    if levels.is_empty() {
        return None;
    }
    if want.is_empty() {
        want = "medium".to_string();
    }
    if levels.contains(&want.as_str()) {
        return Some(want);
    }
    let Some(rank) = EFFORT_LADDER.iter().position(|l| *l == want) else {
        // Unknown to nur — forward it and let the provider decide.
        return Some(want);
    };
    let nearest = levels
        .iter()
        .filter_map(|l| EFFORT_LADDER.iter().position(|x| x == l).map(|i| (i, *l)))
        .min_by_key(|(i, _)| (i.abs_diff(rank), std::cmp::Reverse(*i)))
        .map(|(_, l)| l.to_string());
    nearest.or(Some(want))
}

/// Fixed inference backends bound to first-party OAuth access tokens.
pub fn oauth_base_url(provider_id: &str) -> Option<&'static str> {
    match provider_id {
        "openai" => Some(OPENAI_OAUTH_BASE_URL),
        "xai" => Some(XAI_OAUTH_BASE_URL),
        "kimi" => Some(KIMI_CODE_BASE_URL),
        "zhipu" => Some(ZHIPU_CODING_BASE_URL),
        _ => None,
    }
}

/// Where a provider actually answers, given whether the credential in hand is an
/// OAuth access token or a plain API key.
///
/// The catalog row describes the *API-key* endpoint. A first-party OAuth session
/// frequently speaks a different host, wire format, and model line:
/// ChatGPT tokens hit the Codex backend, Grok Build tokens hit the CLI proxy in
/// Responses shape, and Google `ya29.` tokens are rejected by the
/// generativelanguage OpenAI-compat host and must go to Cloud Code.
///
/// Every place that builds a client for a provider *other than the active one*
/// (cross-provider subagents, failover) must go through this, or it silently
/// aims an OAuth token at the key-only endpoint and eats a 401.
pub fn endpoint_for_credential(
    p: &Provider,
    is_oauth: bool,
) -> (&'static str, ApiStyle, &'static str) {
    if !is_oauth {
        return (p.base_url, p.style, p.default_model);
    }
    let base = oauth_base_url(p.id).unwrap_or(p.base_url);
    if p.id == "xai" {
        // The Grok Build proxy is Responses-shaped and serves the current
        // flagship id, not whatever the key-side catalog row happens to hold.
        return (base, ApiStyle::Responses, XAI_DEFAULT_MODEL);
    }
    if p.id == "zhipu" {
        return (base, p.style, ZHIPU_CODING_DEFAULT_MODEL);
    }
    (base, p.style, p.default_model)
}

/// Grok CLI version string for `x-grok-client-version` (subscription OAuth proxy).
///
/// Order: `NUR_XAI_CLI_VERSION` / `XAI_GROK_CLI_VERSION` env → `~/.grok/version.json`
/// → [`XAI_GROK_CLI_DEFAULT_VERSION`]. Always ≥ [`XAI_GROK_CLI_MIN_VERSION`].
pub fn xai_grok_cli_version() -> String {
    for var in ["NUR_XAI_CLI_VERSION", "XAI_GROK_CLI_VERSION"] {
        if let Ok(value) = std::env::var(var) {
            let value = value.trim();
            if !value.is_empty() {
                return value.to_string();
            }
        }
    }
    if let Some(home) = crate::config::home_dir() {
        let path = home.join(".grok").join("version.json");
        if let Ok(text) = std::fs::read_to_string(path) {
            if let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) {
                for field in ["version", "stable_version", "latest_version"] {
                    if let Some(version) = value.get(field).and_then(|v| v.as_str()) {
                        let version = version.trim();
                        // An install older than the proxy floor would get a
                        // 426; the env overrides above stay the user's call.
                        if !version.is_empty()
                            && version_at_least(version, XAI_GROK_CLI_MIN_VERSION)
                        {
                            return version.to_string();
                        }
                    }
                }
            }
        }
    }
    XAI_GROK_CLI_DEFAULT_VERSION.to_string()
}

/// Dotted numeric version comparison; a part that is not a number counts as 0.
fn version_at_least(version: &str, floor: &str) -> bool {
    let parts = |v: &str| -> Vec<u32> {
        v.split('.')
            .map(|p| p.trim().parse().unwrap_or(0))
            .collect()
    };
    parts(version) >= parts(floor)
}

/// The full catalog. First entry (`meta` = Meta Model API vendor) is the default.
pub const PROVIDERS: &[Provider] = &[
    // ── default vendor (Meta company API — not the NurCLI product name) ──
    Provider {
        id: "meta",
        name: "Meta Model API",
        base_url: "https://api.meta.ai/v1",
        default_model: META_DEFAULT_MODEL,
        env_key: "META_API_KEY",
        style: R,
        note: "Muse Spark · key or Muse Code browser",
        key_optional: false,
        browser_auth: true,
    },
    // ── frontier direct APIs ─────────────────────────────────────────────
    Provider {
        id: "openai",
        name: "OpenAI",
        base_url: "https://api.openai.com/v1",
        default_model: "gpt-6.1-sol",
        env_key: "OPENAI_API_KEY",
        style: R,
        note: "GPT · API key or ChatGPT OAuth",
        key_optional: false,
        browser_auth: true,
    },
    Provider {
        id: "openai-cc",
        name: "OpenAI (Chat Completions)",
        base_url: "https://api.openai.com/v1",
        default_model: "gpt-6.1-sol",
        env_key: "OPENAI_API_KEY",
        style: CC,
        note: "GPT · legacy chat endpoint",
        key_optional: false,
        browser_auth: false,
    },
    Provider {
        id: "anthropic",
        name: "Anthropic",
        base_url: "https://api.anthropic.com/v1",
        default_model: "claude-sonnet-5-5",
        env_key: "ANTHROPIC_API_KEY",
        style: AM,
        note: "Claude Messages API · key or browser OAuth",
        key_optional: false,
        browser_auth: true,
    },
    Provider {
        id: "google",
        name: "Google Gemini",
        base_url: "https://generativelanguage.googleapis.com/v1beta/openai",
        // `gemini-3-pro` appears in neither Google's model list nor its
        // deprecation table; `gemini-3-pro-preview` shut down 2026-03-09 naming
        // this as the replacement. Note gateways expose a bare `gemini-3.1-pro`,
        // but the first-party API requires the `-preview` suffix.
        default_model: GOOGLE_DEFAULT_MODEL,
        env_key: "GEMINI_API_KEY",
        style: CC,
        note: "Gemini · AI Studio key, or gcloud via Vertex AI",
        key_optional: false,
        browser_auth: true,
    },
    Provider {
        id: "antigravity",
        name: "Antigravity",
        // Served by Google's `agy acp` under agy's own sign-in (see
        // `api::agy_acp`); nothing is sent to this host by nur.
        base_url: ANTIGRAVITY_CLOUD_CODE_BASE_URL,
        default_model: ANTIGRAVITY_DEFAULT_MODEL,
        env_key: "GEMINI_API_KEY",
        style: GCC,
        note: "Gemini plan via Google's agy CLI (ACP)",
        key_optional: false,
        browser_auth: true,
    },
    Provider {
        id: "xai",
        name: "xAI Grok",
        base_url: "https://api.x.ai/v1",
        default_model: XAI_DEFAULT_MODEL,
        env_key: "XAI_API_KEY",
        style: CC,
        note: "Grok · key or browser",
        key_optional: false,
        browser_auth: true,
    },
    Provider {
        id: "deepseek",
        name: "DeepSeek",
        base_url: "https://api.deepseek.com/v1",
        // DeepSeek retires the `deepseek-chat` / `deepseek-reasoner` aliases on
        // 2026-07-24 15:59 UTC. `deepseek-chat` was exactly the non-thinking
        // mode of this model, so the swap is behaviour-neutral.
        default_model: DEEPSEEK_DEFAULT_MODEL,
        env_key: "DEEPSEEK_API_KEY",
        style: CC,
        note: "V4 Flash/Pro · key or DeepSeek Harness",
        key_optional: false,
        browser_auth: true,
    },
    Provider {
        id: "mistral",
        name: "Mistral",
        base_url: "https://api.mistral.ai/v1",
        default_model: "mistral-large-latest",
        env_key: "MISTRAL_API_KEY",
        style: CC,
        note: "Mistral · Codestral",
        key_optional: false,
        browser_auth: false,
    },
    Provider {
        id: "cohere",
        name: "Cohere",
        base_url: "https://api.cohere.ai/compatibility/v1",
        default_model: "command-a-03-2025",
        env_key: "COHERE_API_KEY",
        style: CC,
        note: "Command",
        key_optional: false,
        browser_auth: false,
    },
    Provider {
        id: "ai21",
        name: "AI21",
        base_url: "https://api.ai21.com/studio/v1",
        default_model: "jamba-large",
        env_key: "AI21_API_KEY",
        style: CC,
        note: "Jamba",
        key_optional: false,
        browser_auth: false,
    },
    Provider {
        id: "reka",
        name: "Reka",
        base_url: "https://api.reka.ai/v1",
        default_model: "reka-core",
        env_key: "REKA_API_KEY",
        style: CC,
        note: "Reka Core / Flash",
        key_optional: false,
        browser_auth: false,
    },
    Provider {
        id: "inception",
        name: "Inception (Mercury)",
        base_url: "https://api.inceptionlabs.ai/v1",
        // Inception's catalog now returns exactly one model; `mercury-coder`
        // is gone.
        default_model: INCEPTION_DEFAULT_MODEL,
        env_key: "INCEPTION_API_KEY",
        style: CC,
        note: "Mercury · diffusion LLM",
        key_optional: false,
        browser_auth: false,
    },
    Provider {
        id: "writer",
        name: "Writer (Palmyra)",
        base_url: "https://api.writer.com/v1",
        default_model: "palmyra-x5",
        env_key: "WRITER_API_KEY",
        style: CC,
        note: "Palmyra · enterprise",
        key_optional: false,
        browser_auth: false,
    },
    Provider {
        id: "upstage",
        name: "Upstage (Solar)",
        // Current AI Studio examples use the unified `/v1` OpenAI-compatible
        // base. The former `/v1/solar` route is the retired pre-unification API.
        base_url: "https://api.upstage.ai/v1",
        default_model: "solar-pro3",
        env_key: "UPSTAGE_API_KEY",
        style: CC,
        note: "Solar",
        key_optional: false,
        browser_auth: false,
    },
    Provider {
        id: "thinkingmachines",
        name: "Thinking Machines",
        base_url: "https://tinker.thinkingmachines.dev/services/tinker-prod/oai/api/v1",
        default_model: "thinkingmachines/Inkling",
        env_key: "TINKER_API_KEY",
        style: CC,
        note: "Tinker · Inkling + open models · /model = live list for your key",
        key_optional: false,
        browser_auth: false,
    },
    // Poolside's own models (Laguna M.1 / XS 2.1), OpenAI-compatible. Self-hosted
    // enterprise deployments serve the same API under `https://<domain>/openai/v1`
    // — point `base_url` there in `/login`. Free developer keys: platform.poolside.ai.
    Provider {
        id: "poolside",
        name: "Poolside",
        base_url: POOLSIDE_BASE_URL,
        default_model: "poolside/laguna-s-2.1",
        env_key: "POOLSIDE_API_KEY",
        style: CC,
        note: "Laguna · agentic coding · /model = live list",
        key_optional: false,
        browser_auth: false,
    },
    Provider {
        id: "paperinstruments",
        name: "Paper Instruments",
        base_url: PAPERINSTRUMENTS_BASE_URL,
        default_model: PAPERINSTRUMENTS_DEFAULT_MODEL,
        env_key: "PAPERINSTRUMENTS_API_KEY",
        style: CC,
        note: "Ultramarine 1 Flash · finance, law, consulting, ops",
        key_optional: false,
        browser_auth: false,
    },
    Provider {
        id: "sakana",
        name: "Sakana AI",
        base_url: "https://api.sakana.ai/v1",
        default_model: "fugu-ultra",
        env_key: "SAKANA_API_KEY",
        style: CC,
        note: "Fugu",
        key_optional: false,
        browser_auth: false,
    },
    Provider {
        id: "reflection",
        name: "Reflection AI",
        base_url: "https://api.reflection.ai/openai/v1",
        default_model: "Beam-1.0-501B-A23B",
        env_key: "REFLECTION_API_KEY",
        style: CC,
        note: "Beam",
        key_optional: false,
        browser_auth: false,
    },
    Provider {
        id: "sarvam",
        name: "Sarvam AI",
        base_url: "https://api.sarvam.ai/v2",
        default_model: "deepseekv4.1-flash-1017",
        env_key: "SARVAM_API_KEY",
        style: CC,
        note: "India-hosted models",
        key_optional: false,
        browser_auth: false,
    },
    // ── cloud / subscription SSO ─────────────────────────────────────────
    Provider {
        id: "huggingface",
        name: "Hugging Face",
        base_url: "https://router.huggingface.co/v1",
        default_model: "meta-llama/Llama-3.3-70B-Instruct",
        env_key: "HF_TOKEN",
        style: CC,
        note: "Inference Providers · access token",
        key_optional: false,
        browser_auth: false,
    },
    Provider {
        id: "azure",
        name: "Azure OpenAI",
        base_url: "https://YOUR_RESOURCE.openai.azure.com/openai/v1",
        default_model: "gpt-5.5",
        env_key: "AZURE_OPENAI_API_KEY",
        style: CC,
        note: "Entra SSO · az login",
        key_optional: false,
        browser_auth: true,
    },
    Provider {
        id: "bedrock",
        name: "Amazon Bedrock",
        // Bedrock is per-region and its OpenAI-compatible endpoint requires the
        // region in the host. Hard-coding us-east-1 hides that. We ship a
        // templated host so `/login` makes the placeholder obvious.
        // Also: the previous default `amazon.nova-pro-v1:0` has no region prefix
        // and its console card marks Chat Completions unsupported, while our
        // catalog declared CC. `us.amazon.nova-lite-v1:0` is cross-region
        // prefixed and does list Chat Completions as supported. Users wanting
        // Nova Pro or Claude should `/model` to their accessible id.
        base_url: "https://bedrock-runtime.YOUR_REGION.amazonaws.com/openai/v1",
        default_model: "us.amazon.nova-lite-v1:0",
        env_key: "AWS_BEARER_TOKEN_BEDROCK",
        style: CC,
        note: "Bedrock API key · set YOUR_REGION in base URL · /model for your id",
        key_optional: false,
        browser_auth: false,
    },
    // ── inference clouds ─────────────────────────────────────────────────
    Provider {
        id: "groq",
        name: "Groq",
        base_url: "https://api.groq.com/openai/v1",
        default_model: "openai/gpt-oss-120b",
        env_key: "GROQ_API_KEY",
        style: CC,
        note: "LPU · very fast",
        key_optional: false,
        browser_auth: false,
    },
    Provider {
        id: "liquidinference",
        name: "Liquid Inference",
        // Auction exchange: every provider quoting the model bids, the winning
        // quote caps the price before the first token. OpenAI-format base;
        // the same host also serves Anthropic Messages at `/v1/messages`.
        // `liquid.auto:balanced` lets the exchange pick by score and charge;
        // `:smartest` / `:fastest` / `:cheapest` suffixes re-rank any model.
        base_url: LIQUID_INFERENCE_BASE_URL,
        default_model: "liquid.auto:balanced",
        env_key: "LIQUID_API_KEY",
        style: CC,
        note: "inference auction · price cap per request",
        key_optional: false,
        browser_auth: false,
    },
    Provider {
        id: "cerebras",
        name: "Cerebras",
        base_url: "https://api.cerebras.ai/v1",
        // Cerebras shut `llama-3.3-70b` down on 2026-02-16 and names GPT OSS
        // 120B as the replacement; it is their only Production-tier model
        // (`gemma-4-31b` / `zai-glm-4.7` are preview-only).
        default_model: "gpt-oss-120b",
        env_key: "CEREBRAS_API_KEY",
        style: CC,
        note: "wafer-scale · fastest",
        key_optional: false,
        browser_auth: false,
    },
    Provider {
        id: "together",
        name: "Together AI",
        base_url: "https://api.together.xyz/v1",
        default_model: "meta-llama/Llama-3.3-70B-Instruct-Turbo",
        env_key: "TOGETHER_API_KEY",
        style: CC,
        note: "open models cloud",
        key_optional: false,
        browser_auth: false,
    },
    Provider {
        id: "fireworks",
        name: "Fireworks AI",
        base_url: "https://api.fireworks.ai/inference/v1",
        default_model: "accounts/fireworks/models/glm-5p3",
        env_key: "FIREWORKS_API_KEY",
        style: CC,
        note: "fast open models",
        key_optional: false,
        browser_auth: false,
    },
    Provider {
        id: "refuseless",
        name: "Refuseless",
        base_url: "https://api.refuseless.com/v1",
        default_model: "glm-5.3-abliterated",
        env_key: "REFUSELESS_API_KEY",
        style: CC,
        note: "hosted open-weight models",
        key_optional: false,
        browser_auth: false,
    },
    Provider {
        id: "deepinfra",
        name: "DeepInfra",
        base_url: "https://api.deepinfra.com/v1/openai",
        // DeepInfra serves this model only under the `-Turbo` spelling; the bare
        // id is absent from its catalog. Same model, host-specific name.
        default_model: "meta-llama/Llama-3.3-70B-Instruct-Turbo",
        env_key: "DEEPINFRA_API_KEY",
        style: CC,
        note: "cheap open models",
        key_optional: false,
        browser_auth: false,
    },
    Provider {
        id: "novita",
        name: "NovitaAI",
        base_url: "https://api.novita.ai/openai",
        default_model: "minimaxai/minimax-m1-80k",
        env_key: "NOVITA_API_KEY",
        style: CC,
        note: "open models cloud",
        key_optional: false,
        browser_auth: false,
    },
    Provider {
        id: "hyperbolic",
        name: "Hyperbolic",
        base_url: HYPERBOLIC_BASE_URL,
        default_model: "meta-llama/Llama-3.3-70B-Instruct",
        env_key: "HYPERBOLIC_API_KEY",
        style: CC,
        note: "open models · cheap",
        key_optional: false,
        browser_auth: false,
    },
    Provider {
        id: "nebius",
        name: "Nebius Token Factory",
        base_url: "https://api.tokenfactory.nebius.com/v1",
        default_model: "Qwen/Qwen3.5-397B-A17B-fast",
        env_key: "NEBIUS_API_KEY",
        style: CC,
        note: "open models cloud",
        key_optional: false,
        browser_auth: false,
    },
    Provider {
        id: "sambanova",
        name: "SambaNova",
        base_url: "https://api.sambanova.ai/v1",
        default_model: "Meta-Llama-3.3-70B-Instruct",
        env_key: "SAMBANOVA_API_KEY",
        style: CC,
        note: "RDU · fast",
        key_optional: false,
        browser_auth: false,
    },
    Provider {
        id: "nvidia",
        name: "NVIDIA NIM",
        base_url: "https://integrate.api.nvidia.com/v1",
        default_model: NVIDIA_DEFAULT_MODEL,
        env_key: "NVIDIA_API_KEY",
        style: CC,
        note: "build.nvidia.com",
        key_optional: false,
        browser_auth: false,
    },
    Provider {
        id: "perplexity",
        name: "Perplexity",
        // Sonar's Chat Completions endpoint was retired on 2026-09-27; the
        // Agent API speaks Responses (`api::perplexity` fits it to the wire).
        base_url: "https://api.perplexity.ai/v1",
        default_model: "perplexity/sonar",
        env_key: "PERPLEXITY_API_KEY",
        style: R,
        note: "Agent API · Sonar + frontier models",
        key_optional: false,
        browser_auth: false,
    },
    Provider {
        id: "baseten",
        name: "Baseten",
        base_url: "https://inference.baseten.co/v1",
        default_model: "zai-org/GLM-5.3",
        env_key: "BASETEN_API_KEY",
        style: CC,
        note: "model APIs · fast",
        key_optional: false,
        browser_auth: false,
    },
    Provider {
        id: "friendli",
        name: "Friendli",
        base_url: "https://api.friendli.ai/serverless/v1",
        // Friendli's serverless catalog is down to 7 models and no longer
        // carries any Meta/Llama entry; this is the general-purpose instruct
        // model among the survivors.
        default_model: "zai-org/GLM-5.3",
        env_key: "FRIENDLI_TOKEN",
        style: CC,
        note: "serverless endpoints",
        key_optional: false,
        browser_auth: false,
    },
    Provider {
        id: "chutes",
        name: "Chutes",
        base_url: "https://llm.chutes.ai/v1",
        // Every id in Chutes' catalog now carries a `-TEE` suffix (trusted
        // execution), so the bare id cannot resolve at all.
        default_model: "deepseek-ai/DeepSeek-V3.2-TEE",
        env_key: "CHUTES_API_TOKEN",
        style: CC,
        note: "decentralized inference",
        key_optional: false,
        browser_auth: false,
    },
    Provider {
        id: "venice",
        name: "Venice AI",
        base_url: "https://api.venice.ai/api/v1",
        // GLM 5.3 on Venice: function calling, reasoning and a 1M context
        // per its /models (2026-10-29); GLM 5.1 there stops at 200K.
        default_model: "z-ai-glm-5-3",
        env_key: "VENICE_API_KEY",
        style: CC,
        note: "private · uncensored",
        key_optional: false,
        browser_auth: false,
    },
    Provider {
        id: "morph",
        name: "Morph",
        base_url: MORPH_BASE_URL,
        default_model: MORPH_DEFAULT_MODEL,
        env_key: "MORPH_API_KEY",
        style: CC,
        note: "GLM-5.3 · Kimi K3 · DeepSeek V4.1 Flash · 1M context",
        key_optional: false,
        browser_auth: false,
    },
    Provider {
        id: "siliconflow",
        name: "SiliconFlow",
        base_url: "https://api.siliconflow.com/v1",
        default_model: "zai-org/GLM-5.3",
        env_key: "SILICONFLOW_API_KEY",
        style: CC,
        note: "GLM, DeepSeek, Qwen",
        key_optional: false,
        browser_auth: false,
    },
    Provider {
        id: "byteplus",
        name: "BytePlus ModelArk",
        base_url: "https://ark.ap-southeast.bytepluses.com/api/v3",
        default_model: "deepseek-v4-1-flash-261017",
        env_key: "BYTEPLUS_API_KEY",
        style: CC,
        note: "Seed, DeepSeek, GLM",
        key_optional: false,
        browser_auth: false,
    },
    Provider {
        id: "digitalocean",
        name: "DigitalOcean Gradient",
        base_url: "https://inference.do-ai.run/v1",
        default_model: "openai-gpt-6.2-sol",
        env_key: "DIGITALOCEAN_ACCESS_TOKEN",
        style: CC,
        note: "GPT, Claude, open models",
        key_optional: false,
        browser_auth: false,
    },
    Provider {
        id: "ovhcloud",
        name: "OVHcloud AI Endpoints",
        base_url: "https://oai.endpoints.kepler.ai.cloud.ovh.net/v1",
        default_model: "deepseek-v4.1-flash-1017",
        env_key: "OVHCLOUD_API_KEY",
        style: CC,
        note: "EU-hosted open models",
        key_optional: false,
        browser_auth: false,
    },
    Provider {
        id: "scaleway",
        name: "Scaleway Generative APIs",
        base_url: "https://api.scaleway.ai/v1",
        default_model: "deepseek-v4.1-flash-1017",
        env_key: "SCALEWAY_API_KEY",
        style: CC,
        note: "EU-hosted open models",
        key_optional: false,
        browser_auth: false,
    },
    Provider {
        id: "crusoe",
        name: "Crusoe",
        base_url: "https://api.inference.crusoecloud.com/v1",
        default_model: "deepseek-ai/DeepSeek-V4.1-Flash",
        env_key: "CRUSOE_API_KEY",
        style: CC,
        note: "open models",
        key_optional: false,
        browser_auth: false,
    },
    Provider {
        id: "wandb",
        name: "W&B Inference (CoreWeave)",
        base_url: "https://api.inference.wandb.ai/v1",
        default_model: "deepseek-ai/DeepSeek-V4.1-Flash-1017",
        env_key: "WANDB_API_KEY",
        style: CC,
        note: "open models",
        key_optional: false,
        browser_auth: false,
    },
    Provider {
        id: "vultr",
        name: "Vultr Serverless Inference",
        base_url: "https://api.vultrinference.com/v1",
        default_model: "deepseek-v4.1-flash",
        env_key: "VULTR_API_KEY",
        style: CC,
        note: "open models",
        key_optional: false,
        browser_auth: false,
    },
    Provider {
        id: "gmicloud",
        name: "GMI Cloud",
        base_url: "https://api.gmi-serving.com/v1",
        default_model: "Qwen/Qwen3.8-Max",
        env_key: "GMICLOUD_API_KEY",
        style: CC,
        note: "open models",
        key_optional: false,
        browser_auth: false,
    },
    Provider {
        id: "prime",
        name: "Prime Intellect",
        base_url: "https://api.pinference.ai/api/v1",
        default_model: "openai/gpt-6.2-sol",
        env_key: "PRIME_API_KEY",
        style: CC,
        note: "frontier and open models",
        key_optional: false,
        browser_auth: false,
    },
    Provider {
        id: "nearai",
        name: "NEAR AI Cloud",
        base_url: "https://cloud-api.near.ai/v1",
        default_model: "openai/gpt-6.2-sol",
        env_key: "NEARAI_API_KEY",
        style: CC,
        note: "private inference",
        key_optional: false,
        browser_auth: false,
    },
    // ── Chinese labs ─────────────────────────────────────────────────────
    Provider {
        id: "kimi",
        name: "Kimi Code (kimi.com)",
        base_url: KIMI_CODE_BASE_URL,
        default_model: "kimi-for-coding",
        env_key: "KIMI_API_KEY",
        style: CC,
        note: "Coding plan · API key or browser OAuth",
        key_optional: false,
        browser_auth: true,
    },
    Provider {
        id: "moonshot",
        name: "Moonshot AI",
        base_url: "https://api.moonshot.ai/v1",
        default_model: "kimi-k3",
        env_key: "MOONSHOT_API_KEY",
        style: CC,
        note: "Kimi · platform API",
        key_optional: false,
        browser_auth: false,
    },
    Provider {
        id: "zhipu",
        name: "Z.AI",
        base_url: ZHIPU_BASE_URL,
        // General prepaid/resource-package route. Coding Plan / ZCode OAuth
        // uses `ZHIPU_CODING_BASE_URL` + `glm-5.3` via `endpoint_for_credential`.
        default_model: ZHIPU_DEFAULT_MODEL,
        env_key: "ZAI_API_KEY",
        style: CC,
        note: "GLM · key or ZCode / Coding Plan",
        key_optional: false,
        browser_auth: true,
    },
    Provider {
        id: "qwen",
        name: "Alibaba Qwen (DashScope)",
        base_url: "https://dashscope-intl.aliyuncs.com/compatible-mode/v1",
        default_model: "qwen-max",
        env_key: "DASHSCOPE_API_KEY",
        style: CC,
        note: "Qwen",
        key_optional: false,
        browser_auth: false,
    },
    Provider {
        id: "minimax",
        name: "MiniMax (minimaxi.com)",
        base_url: "https://api.minimaxi.com/anthropic/v1",
        // Casing and availability are verbatim from MiniMax's direct model list.
        // M3 is available through some gateways, not this minimaxi.com route.
        default_model: "MiniMax-M3.1-Flash",
        env_key: "MINIMAX_API_KEY",
        style: AM,
        note: "China API · Anthropic-compatible",
        key_optional: false,
        browser_auth: false,
    },
    Provider {
        id: "stepfun",
        name: "StepFun (China)",
        base_url: "https://api.stepfun.ai/v1",
        // First-party docs recommend the 2603 agent/coding optimization and do
        // not list the previously configured step-3.7-flash id.
        default_model: "step-3.5-flash-2603",
        env_key: "STEPFUN_API_KEY",
        style: CC,
        note: "Step models",
        key_optional: false,
        browser_auth: false,
    },
    Provider {
        id: "baichuan",
        name: "Baichuan",
        base_url: "https://api.baichuan-ai.com/v1",
        default_model: "Baichuan4",
        env_key: "BAICHUAN_API_KEY",
        style: CC,
        note: "Baichuan",
        key_optional: false,
        browser_auth: false,
    },
    Provider {
        id: "xiaomi",
        name: "Xiaomi MiMo",
        base_url: "https://api.xiaomimimo.com/v1",
        default_model: "mimo-v2.6-pro",
        env_key: "XIAOMI_API_KEY",
        style: CC,
        note: "MiMo",
        key_optional: false,
        browser_auth: false,
    },
    Provider {
        id: "longcat",
        name: "Meituan LongCat",
        base_url: "https://api.longcat.chat/openai/v1",
        default_model: "LongCat-2.5",
        env_key: "LONGCAT_API_KEY",
        style: CC,
        note: "LongCat",
        key_optional: false,
        browser_auth: false,
    },
    // ── aggregators / routers (OpenAI-compatible) ────────────────────────
    Provider {
        id: "openrouter",
        name: "OpenRouter",
        base_url: "https://openrouter.ai/api/v1",
        default_model: "openai/gpt-5.5",
        env_key: "OPENROUTER_API_KEY",
        style: CC,
        note: "400+ models, one key",
        key_optional: false,
        browser_auth: false,
    },
    Provider {
        id: "experiential",
        name: "Experiential Labs",
        base_url: "https://api.experientiallabs.ai/v1",
        // Bare slugs (no vendor prefix): the gateway routes each one through
        // its own provider waterfall. Also speaks Responses, /messages and
        // the System One judgment schema on the same xpl_ key.
        default_model: "claude-sonnet-5",
        env_key: "EXPLABS_API_KEY",
        style: CC,
        note: "1,100+ models · BYOK or credits · serves Jev too",
        key_optional: false,
        browser_auth: false,
    },
    Provider {
        id: "opendesign",
        name: "OpenDesign",
        // The console's "Connection setup" derives this from the site host
        // (`amr-link.open-design.ai` + `/v1` for the OpenAI formats); the
        // `api.amr.dev` host quoted on the public docs page does not resolve.
        // Keys come from https://open-design.ai/cloud/api-keys and spend the
        // same plan credits as the desktop app.
        base_url: "https://amr-link.open-design.ai/v1",
        // Design Plan model included on every tier (Go upward) with a doubled
        // allowance; dotted versions are how the gateway spells its ids.
        default_model: "deepseek-v4.1-flash",
        env_key: "OPENDESIGN_API_KEY",
        style: CC,
        note: "open-design.ai plan credits · Chat Completions / Responses / Messages",
        key_optional: false,
        browser_auth: false,
    },
    Provider {
        id: "commandcode",
        name: "Command Code",
        base_url: COMMANDCODE_BASE_URL,
        // Verbatim from the Provider API's own curl example. Deliberately NOT
        // a Claude id: the gateway 400s any Claude model sent to
        // /chat/completions (Claude belongs on /messages, which the client
        // routes per model).
        default_model: "deepseek/deepseek-v4-flash",
        env_key: "COMMAND_CODE_API_KEY",
        style: CC,
        note: "70+ models · browser sign-in · Claude auto-routes to /messages",
        key_optional: false,
        // First-party browser sign-in: the same studio OAuth flow the `cmd`
        // CLI drives (loopback POST callback), no vendor binary required. A
        // `~/.commandcode/auth.json` from `cmd login` is imported too.
        browser_auth: true,
    },
    Provider {
        id: "cline",
        name: "Cline",
        base_url: CLINE_BASE_URL,
        // Verbatim from Cline's live catalog (`GET /api/v1/models` on
        // 2026-09, 444 ids) and the same model nur's own `anthropic` row
        // defaults to, so switching rows keeps the model constant. Cline
        // namespaces every id as `vendor/model` — the docs' hyphenated
        // `anthropic/claude-sonnet-4-6` example is stale; the live id uses a
        // dot. `/model` lists the live catalog for your account.
        default_model: "anthropic/claude-sonnet-5",
        env_key: "CLINE_API_KEY",
        style: CC,
        // Cline serves Chat Completions for every model behind one key, so no
        // per-model endpoint routing is needed (`api::client::routed_for_model`
        // has no `cline` arm by design).
        note: "Cline account sign-in or API key · 440+ models",
        key_optional: false,
        // Cline account sign-in (`cline auth cline`) mints an account token the
        // same endpoint accepts; nur drives the vendor CLI, exactly like
        // cursor / opencode, and also imports an existing `~/.cline` session.
        browser_auth: true,
    },
    Provider {
        id: "requesty",
        name: "Requesty",
        base_url: "https://router.requesty.ai/v1",
        default_model: "openai/gpt-5.5",
        env_key: "REQUESTY_API_KEY",
        style: CC,
        note: "LLM router",
        key_optional: false,
        browser_auth: false,
    },
    Provider {
        id: "glama",
        name: "Glama",
        base_url: GLAMA_BASE_URL,
        // Glama date-pins OpenAI ids (`openai/gpt-5.5-2026-04-23`); the 5.6 tier
        // is the only undated OpenAI family, so it will not re-rot.
        default_model: "openai/gpt-5.6-terra",
        env_key: "GLAMA_API_KEY",
        style: CC,
        note: "gateway + MCP",
        key_optional: false,
        browser_auth: false,
    },
    Provider {
        id: "portkey",
        name: "Portkey",
        base_url: "https://api.portkey.ai/v1",
        // Portkey routes via virtual-key slugs: model ids are `@<slug>/<model>`.
        // The slug is per-user (defined when you create a virtual key), so no
        // single hard-coded id is universally right. We ship the canonical form
        // `@openai/gpt-5.5` as an example; users must set their real slug via
        // `/model @<your-slug>/...`. Previous bare `gpt-5.5` was a silent mismatch.
        default_model: "@openai/gpt-5.5",
        env_key: "PORTKEY_API_KEY",
        style: CC,
        note: "AI gateway · model is @<virtual-key-slug>/<model> — set your slug in /model",
        key_optional: false,
        browser_auth: false,
    },
    Provider {
        id: "litellm",
        name: "LiteLLM Proxy",
        base_url: "http://localhost:4000/v1",
        default_model: "gpt-5.5",
        env_key: "LITELLM_API_KEY",
        style: CC,
        note: "self-hosted router",
        key_optional: true,
        browser_auth: false,
    },
    Provider {
        id: "vercel",
        name: "Vercel AI Gateway",
        base_url: "https://ai-gateway.vercel.sh/v1",
        default_model: "openai/gpt-5.5",
        env_key: "AI_GATEWAY_API_KEY",
        style: CC,
        note: "one key, many models",
        key_optional: false,
        browser_auth: false,
    },
    Provider {
        id: "cloudflare",
        name: "Cloudflare AI Gateway",
        // Cloudflare's current OpenAI-compatible REST API is account-scoped.
        // The older gateway.ai.cloudflare.com compatibility API is deprecated.
        // `/login` exposes the placeholder for editing before the first call.
        base_url: "https://api.cloudflare.com/client/v4/accounts/YOUR_ACCOUNT_ID/ai/v1",
        default_model: "openai/gpt-5.5",
        env_key: "CLOUDFLARE_API_TOKEN",
        style: CC,
        note: "gateway + caching · set ACCOUNT_ID in base URL via /login",
        key_optional: false,
        browser_auth: false,
    },
    Provider {
        id: "featherless",
        name: "Featherless",
        base_url: "https://api.featherless.ai/v1",
        // Featherless documents native function calling for Qwen 3 families.
        // The previous Llama 3.1 default required a JSON-prompt workaround and
        // could not reliably drive Nur's tool loop.
        default_model: "Qwen/Qwen3.5-397B-A17B",
        env_key: "FEATHERLESS_API_KEY",
        style: CC,
        note: "any HF model",
        key_optional: false,
        browser_auth: false,
    },
    Provider {
        id: "nano-gpt",
        name: "NanoGPT",
        base_url: "https://nano-gpt.com/api/v1",
        // NanoGPT namespaces modern models; the bare id is not in its catalog.
        default_model: "openai/gpt-5.6-terra",
        env_key: "NANOGPT_API_KEY",
        style: CC,
        note: "pay-per-prompt",
        key_optional: false,
        browser_auth: false,
    },
    Provider {
        id: "opencode",
        name: "OpenCode",
        base_url: OPENCODE_ZEN_BASE_URL,
        // Zen still serves `claude-sonnet-4`, so this was never a 404 — just a
        // two-generation-old default that failover also aimed at (`plan_targets`
        // seeds from `default_model`). Verified present in the live Zen catalog
        // (`GET https://opencode.ai/zen/v1/models`) and matches the id
        // `anthropic::DEFAULT_SONNET` normalises to, so the two agree.
        default_model: "claude-sonnet-5",
        env_key: "OPENCODE_API_KEY",
        style: CC,
        note: "coding-model gateway · OpenCode Console sign-in or API key",
        key_optional: false,
        browser_auth: true,
    },
    Provider {
        id: "nous",
        name: "Nous Portal",
        base_url: NOUS_PORTAL_BASE_URL,
        // Ox Alpha is Nous's own flagship reasoning model (free tier, 1M ctx,
        // tool calling). Agentic per the Portal's own guidance; the paid
        // frontier picks (claude/gpt/gemini slugs) are one `/model` away and
        // the live picker lists all 370+.
        default_model: "stealth/ox-alpha",
        env_key: "NOUS_API_KEY",
        style: CC,
        note: "300+ models incl free · hermes signin or NOUS_API_KEY",
        key_optional: false,
        browser_auth: true,
    },
    Provider {
        id: "github-models",
        name: "GitHub Models",
        // GitHub retired GitHub Models on 2026-07-30 (playground, catalog,
        // inference and BYOK; models.github.ai now answers a bare "OK" to
        // every path). The same GitHub sign-in reaches Copilot's inference
        // API, so this route speaks Copilot: see [`is_copilot_route`].
        base_url: GITHUB_COPILOT_BASE_URL,
        default_model: GITHUB_COPILOT_DEFAULT_MODEL,
        env_key: "GITHUB_TOKEN",
        style: CC,
        note: "gh CLI or PAT · via Copilot",
        key_optional: false,
        browser_auth: true,
    },
    Provider {
        id: "github-copilot",
        name: "GitHub Copilot",
        base_url: GITHUB_COPILOT_BASE_URL,
        default_model: GITHUB_COPILOT_DEFAULT_MODEL,
        env_key: "COPILOT_GITHUB_TOKEN",
        style: CC,
        note: "Copilot subscription · gh OAuth or fine-grained PAT",
        key_optional: false,
        browser_auth: true,
    },
    Provider {
        id: "cursor",
        name: "Cursor",
        // Catalog placeholder = Cursor Agent host. Nur does not call this as
        // OpenAI Chat Completions; chat runs through `cursor-agent -p` after
        // `cursor-agent login` (no pasted API key required).
        base_url: CURSOR_AGENT_ENDPOINT,
        default_model: "auto",
        env_key: "CURSOR_API_KEY",
        style: CC,
        note: "cursor-agent login · CLI chat (no API key required)",
        key_optional: false,
        browser_auth: true,
    },
    Provider {
        id: "factory",
        name: "Factory Droid",
        // Catalog placeholder = Factory's app host. Nur never calls it over
        // HTTP: chat runs through `droid exec --output-format json` with the
        // CLI's own sign-in (`droid`) or FACTORY_API_KEY. Model ids come from
        // the installed CLI (`droid_cli::list_models`); the default is one
        // every recent build serves (the docs catalog runs ahead of the CLI,
        // so `claude-sonnet-5-5` was rejected by droid 0.196).
        base_url: crate::api::droid_cli::FACTORY_APP_URL,
        default_model: "claude-sonnet-5",
        env_key: "FACTORY_API_KEY",
        style: CC,
        note: "droid sign-in (OAuth) · CLI chat, no API key required",
        key_optional: true,
        browser_auth: true,
    },
    Provider {
        id: "helicone",
        name: "Helicone AI Gateway",
        base_url: "https://ai-gateway.helicone.ai/v1",
        // Helicone is the inverted case: every id on the `/v1` gateway is BARE
        // (0 of 111 contain a slash), so a namespaced id cannot route here.
        // Its newest OpenAI tier is 5.4 - this gateway lags the others.
        default_model: "gpt-5.4",
        env_key: "HELICONE_API_KEY",
        style: CC,
        note: "gateway + observability",
        key_optional: false,
        browser_auth: false,
    },
    Provider {
        id: "aimlapi",
        name: "AI/ML API",
        base_url: "https://api.aimlapi.com/v1",
        // AI/ML API namespaces its catalog; the bare id does not resolve.
        default_model: "openai/gpt-5.6-terra",
        env_key: "AIMLAPI_KEY",
        style: CC,
        note: "300+ models, one key",
        key_optional: false,
        browser_auth: false,
    },
    Provider {
        id: "kilo",
        name: "Kilo Gateway",
        base_url: "https://api.kilo.ai/api/gateway",
        default_model: "anthropic/claude-sonnet-5.5",
        env_key: "KILO_API_KEY",
        style: CC,
        note: "Kilo Code account",
        key_optional: false,
        browser_auth: false,
    },
    Provider {
        id: "poe",
        name: "Poe",
        base_url: "https://api.poe.com/v1",
        default_model: "google/gemini-3.8-flash",
        env_key: "POE_API_KEY",
        style: CC,
        note: "Poe subscription points",
        key_optional: false,
        browser_auth: false,
    },
    // ── local servers (key optional) ─────────────────────────────────────
    Provider {
        id: "ollama",
        name: "Ollama (local)",
        base_url: "http://localhost:11434/v1",
        default_model: "local-model",
        env_key: "OLLAMA_API_KEY",
        style: CC,
        note: "localhost:11434",
        key_optional: true,
        browser_auth: false,
    },
    Provider {
        id: "lmstudio",
        name: "LM Studio (local)",
        base_url: "http://localhost:1234/v1",
        default_model: "local-model",
        env_key: "LMSTUDIO_API_KEY",
        style: CC,
        note: "localhost:1234",
        key_optional: true,
        browser_auth: false,
    },
    Provider {
        id: "llamacpp",
        name: "llama.cpp (local)",
        base_url: "http://localhost:8080/v1",
        default_model: "local-model",
        env_key: "LLAMACPP_API_KEY",
        style: CC,
        note: "llama-server",
        key_optional: true,
        browser_auth: false,
    },
    Provider {
        id: "vllm",
        name: "vLLM (local)",
        base_url: "http://localhost:8000/v1",
        default_model: "local-model",
        env_key: "VLLM_API_KEY",
        style: CC,
        note: "OpenAI server",
        key_optional: true,
        browser_auth: false,
    },
    Provider {
        id: "jan",
        name: "Jan (local)",
        base_url: "http://localhost:1337/v1",
        default_model: "local-model",
        env_key: "JAN_API_KEY",
        style: CC,
        note: "localhost:1337",
        key_optional: true,
        browser_auth: false,
    },
];

/// Look up a provider by id.
pub fn by_id(id: &str) -> Option<&'static Provider> {
    PROVIDERS
        .iter()
        .find(|p| p.id == id)
        // Sidecar entries (TypeSafe/Jev) are not part of the chat catalog, but
        // they are still credential-bearing providers: `/login`, `nur auth
        // login --provider typesafe` and the key store all resolve them here.
        .or_else(|| SIDECAR_PROVIDERS.iter().find(|p| p.id == id))
}

/// Map a natural-language provider name to a catalog provider. Accepts catalog
/// ids, display names, and a broad table of common aliases and model-family
/// nicknames, so phrases like "deploy a subagent on gemini", "use grok",
/// "spawn a claude subagent", "google antigravity", or "antigravity subagent"
/// all resolve to the right provider.
///
/// This is the single source of truth used both by the subagent target
/// resolver (cross-provider deployment via the `agent` tool) and by
/// `/login <provider>` in the TUI. Resolution order, most specific first:
///   1. exact catalog id ("openai", "xai", "antigravity", …)
///   2. curated alias / model-family table
///   3. exact display-name match ("Anthropic", "OpenAI", …)
///   4. token-aware fuzzy match against display names (whole-word equality)
pub fn resolve_provider_alias(raw: &str) -> Option<&'static Provider> {
    let mut q = raw.trim().to_ascii_lowercase();
    // Strip filler words a model (or user) might tack on ("the gemini provider",
    // "antigravity subagent", "run on grok") so the core token survives.
    for junk in [
        " provider",
        " subagent",
        " agent",
        " model",
        " api",
        "provider ",
        "run on ",
        "use ",
        "on ",
        "the ",
    ] {
        q = q.replace(junk, " ");
    }
    let q = q.trim();

    // 1. Try the whole (cleaned) string as a single token first — direct id,
    //    alias table, then exact display name.
    if let Some(p) = resolve_provider_token(q) {
        return Some(p);
    }

    // 2. Multi-word query ("google antigravity", "grok 4 fast"): scan each token
    //    and pick the FIRST that resolves. The alias table lists the most
    //    specific token first for a given family, but tokens are scanned in
    //    order, so a more specific qualifier that appears later still wins over
    //    a generic leading word only when the leading word does NOT resolve.
    //    To keep "google antigravity" → antigravity (the specific provider),
    //    we prefer a token that maps to a NON-`google` provider when present.
    let tokens: Vec<&str> = q
        .split(|c: char| c.is_whitespace())
        .filter(|t| !t.is_empty())
        .collect();
    if tokens.len() > 1 {
        // First pass: any token that resolves to something other than a bare
        // gateway/aggregator generic — prefer the most specific hit.
        let mut generic: Option<&'static Provider> = None;
        for t in &tokens {
            if let Some(p) = resolve_provider_token(t) {
                // "antigravity" is more specific than the generic "google" it
                // sits alongside; prefer a non-google resolution when mixed.
                if p.id == "google" {
                    generic.get_or_insert(p);
                } else {
                    return Some(p);
                }
            }
        }
        if let Some(p) = generic {
            return Some(p);
        }
    }

    // 3. Token-aware fuzzy match: a whole word of a display name equals the
    //    query (avoids "meta" over-matching every name via naive substring).
    if !q.is_empty() {
        if let Some(p) = PROVIDERS.iter().find(|p| {
            p.name
                .to_ascii_lowercase()
                .split(|c: char| !c.is_alphanumeric())
                .any(|word| !word.is_empty() && word == q)
        }) {
            return Some(p);
        }
    }
    None
}

/// Resolve a SINGLE cleaned token to a catalog provider: exact id → curated
/// alias / model-family table → exact display-name match. Returns `None` if the
/// token names nothing recognizable.
fn resolve_provider_token(q: &str) -> Option<&'static Provider> {
    if q.is_empty() {
        return None;
    }
    // Exact catalog id (e.g. "antigravity", "google", "openai-cc").
    if let Some(p) = by_id(q) {
        return Some(p);
    }
    // Curated alias + model-family table → canonical catalog id. Model
    // nicknames (flash/pro/sonnet/opus/o-series/…) map to the provider that
    // serves them; the subagent then falls back to that provider's default
    // model when the exact model string doesn't exist.
    if let Some(p) = PROVIDER_ALIASES
        .iter()
        .find(|(alias, _)| *alias == q)
        .and_then(|(_, id)| by_id(id))
    {
        return Some(p);
    }
    // Exact display-name match ("Anthropic", "OpenAI", "Antigravity", …).
    PROVIDERS.iter().find(|p| p.name.to_ascii_lowercase() == q)
}

/// Every spelling nur accepts for a catalog id, defined once. `auth login`,
/// `provider =` in config, `fallback_providers`, `/login`, the `agent` tool and
/// the import sources all resolve through this table, so a name that works in
/// one place works in all of them. A route a vendor markets under its own
/// name (ChatGPT/Codex, OpenCode Go, Claude Code) is an alias of the catalog
/// id whose credential it shares: the base URL and model, not the id, pick the
/// endpoint.
pub const PROVIDER_ALIASES: &[(&str, &str)] = &[
    // xAI Grok
    ("grok", "xai"),
    ("x", "xai"),
    ("x.ai", "xai"),
    ("grok-4", "xai"),
    ("grok4", "xai"),
    ("grok-4.5", "xai"),
    ("grok-code", "xai"),
    ("grok-fast", "xai"),
    ("grok-cli", "xai"),
    ("xai-oauth", "xai"),
    // Google Gemini (first-party API / gcloud SSO)
    ("gemini", "google"),
    ("google-gemini", "google"),
    ("google-oauth", "google"),
    ("gemini-cli", "google"),
    ("google-gemini-cli", "google"),
    ("bard", "google"),
    ("flash", "google"),
    ("pro", "google"),
    ("gemini-flash", "google"),
    ("gemini-pro", "google"),
    ("gemini-3", "google"),
    ("gemini-3.1", "google"),
    ("gemini3", "google"),
    // Antigravity is its OWN provider (agy CLI OAuth + project id). Keep it
    // distinct from `google` so its stored credentials are used.
    ("agy", "antigravity"),
    ("gravity", "antigravity"),
    ("google-antigravity", "antigravity"),
    // Anthropic Claude (model nicknames included)
    ("claude", "anthropic"),
    ("claude-code", "anthropic"),
    ("sonnet", "anthropic"),
    ("opus", "anthropic"),
    ("haiku", "anthropic"),
    ("claude-sonnet", "anthropic"),
    ("claude-opus", "anthropic"),
    ("claude-haiku", "anthropic"),
    // OpenAI: the ChatGPT subscription and the Codex CLI are the same login.
    ("gpt", "openai"),
    ("chatgpt", "openai"),
    ("codex", "openai"),
    ("openai-codex", "openai"),
    ("openai-codex-device", "openai"),
    ("codex-cli", "openai"),
    ("oai", "openai"),
    ("o1", "openai"),
    ("o3", "openai"),
    ("o4", "openai"),
    ("gpt-5", "openai"),
    ("gpt5", "openai"),
    ("gpt-4", "openai"),
    ("gpt4", "openai"),
    ("gpt-cc", "openai-cc"),
    ("openai-chat", "openai-cc"),
    // DeepSeek
    ("ds", "deepseek"),
    ("deep-seek", "deepseek"),
    ("r1", "deepseek"),
    ("deepseek-r1", "deepseek"),
    ("deepseek-v3", "deepseek"),
    ("deepseek-v4", "deepseek"),
    ("dsh", "deepseek"),
    ("deepseek-harness", "deepseek"),
    // Mistral
    ("lechat", "mistral"),
    ("mixtral", "mistral"),
    ("codestral", "mistral"),
    // Kimi / Moonshot (distinct catalog ids)
    ("kimi-code", "kimi"),
    ("k2", "kimi"),
    ("kimi-k2", "kimi"),
    ("moonshot-ai", "moonshot"),
    // Meta (default vendor) / Muse Code
    ("llama", "meta"),
    ("meta-ai", "meta"),
    ("muse", "meta"),
    ("muse-code", "meta"),
    ("muse-spark", "meta"),
    // Chinese labs
    ("dashscope", "qwen"),
    ("alibaba", "qwen"),
    ("tongyi", "qwen"),
    ("alibaba-coding-plan", "qwen"),
    ("z.ai", "zhipu"),
    ("zai", "zhipu"),
    ("glm", "zhipu"),
    ("chatglm", "zhipu"),
    ("zcode", "zhipu"),
    ("glm-5.3", "zhipu"),
    ("glm-5.2", "zhipu"),
    ("zai-coding-plan", "zhipu"),
    // Paper Instruments (Ultramarine)
    ("paper-instruments", "paperinstruments"),
    ("paper", "paperinstruments"),
    ("ultramarine", "paperinstruments"),
    ("ultramarine-1-flash", "paperinstruments"),
    // Morph (general inference)
    ("morphllm", "morph"),
    ("morph-llm", "morph"),
    ("morph-ai", "morph"),
    ("abab", "minimax"),
    ("minimax-code", "minimax"),
    ("step", "stepfun"),
    // Aggregators / routers
    ("or", "openrouter"),
    ("command-code", "commandcode"),
    ("commandcode.ai", "commandcode"),
    ("cmd", "commandcode"),
    // Cline the coder agent's own gateway; `cline` doubles as its CLI name.
    ("cline-bot", "cline"),
    ("clinebot", "cline"),
    ("cline.ai", "cline"),
    ("cline.bot", "cline"),
    // OpenCode: Zen (pay per token) and Go (subscription) share one account
    // and one credential; the model id / base URL selects the endpoint.
    ("zen", "opencode"),
    ("opencode-zen", "opencode"),
    ("opencode-go", "opencode"),
    ("cursor-agent", "cursor"),
    ("cursoragent", "cursor"),
    ("droid", "factory"),
    ("factory-droid", "factory"),
    ("factory.ai", "factory"),
    ("droid-exec", "factory"),
    ("liquid-inference", "liquidinference"),
    ("liquid", "liquidinference"),
    ("inference.ai.exchange", "liquidinference"),
    ("together-ai", "together"),
    ("togetherai", "together"),
    ("fireworks-ai", "fireworks"),
    ("pplx", "perplexity"),
    // Local servers
    ("local", "ollama"),
    ("lm-studio", "lmstudio"),
    ("llama.cpp", "llamacpp"),
    ("llama-cpp", "llamacpp"),
];

/// Every name `resolve_provider_alias` accepts as a whole token: catalog ids,
/// sidecar ids and the alias table. Used for help output and "closest match".
pub fn known_provider_names() -> Vec<&'static str> {
    let mut names: Vec<&'static str> = PROVIDERS.iter().map(|p| p.id).collect();
    names.extend(SIDECAR_PROVIDERS.iter().map(|p| p.id));
    names.extend(PROVIDER_ALIASES.iter().map(|(alias, _)| *alias));
    names
}

/// Levenshtein distance; small inputs only (provider names).
fn edit_distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut cur = vec![0; b.len() + 1];
    for (i, ca) in a.iter().enumerate() {
        cur[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let cost = usize::from(ca != cb);
            cur[j + 1] = (prev[j + 1] + 1).min(cur[j] + 1).min(prev[j] + cost);
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    prev[b.len()]
}

/// The catalog id whose spelling (id or alias) is nearest to `raw`, when it is
/// near enough to be a plausible typo. Substring hits (`opencod` → `opencode`)
/// count as near.
pub fn closest_provider(raw: &str) -> Option<&'static Provider> {
    let q = raw.trim().to_ascii_lowercase();
    if q.is_empty() {
        return None;
    }
    let mut best: Option<(usize, &'static str)> = None;
    for name in known_provider_names() {
        // Substring hits count only for names long enough not to appear inside
        // random input (`x`, `or`, `o3` would otherwise match everything).
        let d =
            if name.len() >= 4 && q.len() >= 4 && (name.contains(q.as_str()) || q.contains(name)) {
                1
            } else {
                edit_distance(&q, name)
            };
        if best.is_none_or(|(bd, _)| d < bd) {
            best = Some((d, name));
        }
    }
    let (distance, name) = best?;
    // One edit per four characters is a typo; more is a different word.
    if distance > (q.chars().count() / 4).max(2) {
        return None;
    }
    resolve_provider_token(name)
}

/// Error text for a provider name nothing recognises: the closest spelling,
/// then the full list of catalog ids. Shared by `auth login`, config loading,
/// `fallback_providers`, subagent routing and `auth import`.
pub fn unknown_provider_message(raw: &str) -> String {
    let mut out = format!("unknown provider '{}'.", raw.trim());
    if let Some(p) = closest_provider(raw) {
        out.push_str(&format!(" Did you mean '{}' ({})?", p.id, p.name));
    }
    let ids: Vec<&str> = PROVIDERS.iter().map(|p| p.id).collect();
    out.push_str(&format!(
        " Valid ids: {}. Aliases such as chatgpt, codex, claude, gemini, opencode-go also work; \
         `nur auth login --help` lists every provider with its sign-in methods.",
        ids.join(", ")
    ));
    out
}

/// Vendor CLIs whose finished sign-in `nur auth import --from <cli>` can copy,
/// and the catalog id each one logs into. The first entry per provider is the
/// name `auth login --help` shows.
pub const IMPORT_SOURCES: &[(&str, &str)] = &[
    ("codex", "openai"),
    ("claude", "anthropic"),
    ("claude-code", "anthropic"),
    ("antigravity", "antigravity"),
    ("agy", "antigravity"),
    ("gcloud", "google"),
    ("gemini", "google"),
    ("grok", "xai"),
    ("kimi", "kimi"),
    ("cursor", "cursor"),
    ("cursor-agent", "cursor"),
    ("opencode", "opencode"),
    ("cline", "cline"),
    ("commandcode", "commandcode"),
    ("cmd", "commandcode"),
    ("qwen", "qwen"),
    ("droid", "factory"),
    ("factory", "factory"),
    ("gh", "github-models"),
    ("github", "github-models"),
    ("copilot", "github-copilot"),
    ("az", "azure"),
    ("azure", "azure"),
    ("hermes", "nous"),
    ("muse", "meta"),
    ("zcode", "zhipu"),
    ("dsh", "deepseek"),
];

/// Resolve an `auth import --from` source name to the catalog provider it signs
/// into. Catalog ids and aliases are accepted too, so `--from openai` works.
pub fn import_source_provider(raw: &str) -> Option<&'static Provider> {
    let q = raw.trim().to_ascii_lowercase();
    IMPORT_SOURCES
        .iter()
        .find(|(name, _)| *name == q)
        .and_then(|(_, id)| by_id(id))
        .or_else(|| resolve_provider_alias(&q))
}

/// The vendor CLI names `auth import --from` accepts for a provider, in help
/// order.
pub fn import_source_names(provider_id: &str) -> Vec<&'static str> {
    IMPORT_SOURCES
        .iter()
        .filter(|(_, id)| *id == provider_id)
        .map(|(name, _)| *name)
        .collect()
}

/// `nur auth login --help` tail: every provider with the ways it can sign in.
/// Built at startup from the catalog so it cannot drift from it.
pub fn login_help_text() -> String {
    let mut out = String::from("Providers (id · sign-in methods; aliases in brackets):\n");
    let width = PROVIDERS.iter().map(|p| p.id.len()).max().unwrap_or(8);
    for p in PROVIDERS {
        let mut methods: Vec<String> = Vec::new();
        if p.key_optional {
            methods.push("no key needed".into());
        } else {
            methods.push("--key".into());
        }
        if p.browser_auth {
            methods.push("--browser".into());
        }
        let sources = import_source_names(p.id);
        if !sources.is_empty() {
            methods.push(format!("import --from {}", sources.join("|")));
        }
        let aliases: Vec<&str> = PROVIDER_ALIASES
            .iter()
            .filter(|(alias, id)| *id == p.id && !alias.contains('.') && alias.len() > 2)
            .map(|(alias, _)| *alias)
            .take(4)
            .collect();
        let alias_note = if aliases.is_empty() {
            String::new()
        } else {
            format!("  [{}]", aliases.join(", "))
        };
        out.push_str(&format!(
            "  {:<width$}  {}{}\n",
            p.id,
            methods.join(" · "),
            alias_note,
            width = width
        ));
    }
    out.push_str(
        "\nSubscription routes (openai --browser, anthropic --browser, antigravity, xai, \
         github-copilot) present nur under that vendor's own client identity; see \
         docs/authentication.md#client-identity. Importing a vendor CLI session copies its \
         refresh token: `nur auth import --from codex`.",
    );
    out
}

/// How a route presents itself to the provider when it carries a first-party
/// subscription credential. `None` for routes that send nur's own identity.
/// Shown at login (consent) and documented in `docs/authentication.md`.
pub fn client_identity(provider_id: &str) -> Option<&'static str> {
    match provider_id {
        "openai" => Some(
            "the Codex CLI (header `originator: codex_cli_rs`, User-Agent `codex_cli_rs/<nur version>`)",
        ),
        "anthropic" => Some(
            "Claude Code (User-Agent `claude-cli/<nur version>`, `x-app: cli`, Claude Code beta headers)",
        ),
        "google" | "antigravity" | "google-oauth" => Some(
            "the Gemini CLI / Antigravity (User-Agent `google-api-nodejs-client`, `X-Goog-Api-Client`, `Client-Metadata`)",
        ),
        "xai" => Some("the Grok CLI (`X-XAI-Token-Auth: xai-grok-cli`, User-Agent `xai-grok-workspace`)"),
        "opencode" => Some(
            "the OpenCode CLI (OpenCode Console sign-in as client `opencode-cli`; requests keep nur's own User-Agent)",
        ),
        "github-copilot" => Some(
            "VS Code Copilot Chat (`Editor-Version`, `Copilot-Integration-Id`, User-Agent `GitHubCopilotChat`)",
        ),
        _ => None,
    }
}

/// One line about who pays for `model` on this route, shown after login so a
/// user with a subscription does not run defaults on a per-token endpoint.
pub fn billing_note(provider_id: &str, via_oauth: bool, base_url: &str, model: &str) -> String {
    let name = by_id(provider_id).map(|p| p.name).unwrap_or(provider_id);
    if by_id(provider_id).is_some_and(|p| p.key_optional) && !via_oauth {
        return format!("{name}: local or keyless, no per-token charge");
    }
    if provider_id == "opencode" {
        if is_opencode_free_model(model) {
            return "OpenCode Zen free tier, no charge".into();
        }
        if is_opencode_go_base(base_url) || is_opencode_go_model(model) {
            return "OpenCode Go subscription (monthly quota, no per-token charge)".into();
        }
        return "OpenCode Zen, billed per token to your OpenCode balance - a Go subscriber \
                should pick a Go model (opencode-go/<id>) instead"
            .into();
    }
    if via_oauth {
        return format!("{name} subscription, no per-token charge");
    }
    format!("{name} API key, billed per token")
}

/// High-signal provider aliases scanned in free-text user turns / mid-turn steers.
/// Longest first so multi-word hits (`google antigravity`) win over bare tokens.
/// Intentionally omits ultra-generic single letters/words (`or`, `x`, `pro`, `local`)
/// that would false-positive ordinary English.
const TEXT_SCAN_ALIASES: &[&str] = &[
    "google antigravity",
    "claude sonnet",
    "claude opus",
    "claude haiku",
    "gemini flash",
    "gemini pro",
    "antigravity",
    "chatgpt",
    "deepseek",
    "openrouter",
    "commandcode",
    // Whole-word matched (see `contains_whole_phrase`), so ordinary English
    // "decline" / "incline" cannot fire this.
    "cline",
    "moonshot",
    "anthropic",
    "openai",
    "cursor-agent",
    "cursor",
    "gemini",
    "claude",
    "sonnet",
    "opus",
    "haiku",
    "grok",
    "xai",
    "mistral",
    "kimi",
    "qwen",
    "ollama",
    "agy",
    "gpt",
];

/// Scan free text for provider aliases the user (or a steer) named this turn.
/// Returns unique alias strings in first-seen order (the wording found in the text,
/// not necessarily the catalog id). Used to nudge the model to pass `agent.provider`.
pub fn named_providers_in_text(text: &str) -> Vec<String> {
    if text.trim().is_empty() {
        return Vec::new();
    }
    let lower = text.to_ascii_lowercase();
    let mut out: Vec<String> = Vec::new();
    let mut seen_ids: Vec<&'static str> = Vec::new();
    for alias in TEXT_SCAN_ALIASES {
        if !contains_whole_phrase(&lower, alias) {
            continue;
        }
        let Some(p) = resolve_provider_alias(alias) else {
            continue;
        };
        if seen_ids.contains(&p.id) {
            continue;
        }
        seen_ids.push(p.id);
        out.push((*alias).to_string());
    }
    out
}

/// Whole-phrase match: `phrase` appears in `hay` with non-alphanumeric boundaries.
fn contains_whole_phrase(hay: &str, phrase: &str) -> bool {
    let mut start = 0;
    while let Some(rel) = hay[start..].find(phrase) {
        let idx = start + rel;
        let before_ok = idx == 0 || !hay.as_bytes()[idx - 1].is_ascii_alphanumeric();
        let after = idx + phrase.len();
        let after_ok = after >= hay.len() || !hay.as_bytes()[after].is_ascii_alphanumeric();
        if before_ok && after_ok {
            return true;
        }
        start = idx + 1;
        if start >= hay.len() {
            break;
        }
    }
    false
}

/// High-signal cues that the user actually wants work **delegated to / run on**
/// another backend, as opposed to merely mentioning a model or provider in
/// passing ("the grok error", "5.6 sol is slow", "like claude does"). Bare
/// mentions must never spend tokens spawning a cross-provider subagent — that
/// was toxic UX. Deliberately excludes ultra-generic words ("use", "agent")
/// that appear constantly in ordinary coding requests.
const DELEGATION_CUES: &[&str] = &[
    // Verbs / unmistakable routing phrases only. Nouns such as "subagent",
    // "delegation", "orchestration", "swarm", and "in parallel" are ordinary
    // task subjects and caused toxic false routes (e.g. "fix OpenAI subagent
    // spawning" opened an OpenAI /login even though no delegation was asked).
    "spawn",
    "delegate",
    "dispatch",
    "deploy",
    "fan out",
    "fan-out",
    "hand off",
    "hand-off",
    "handoff",
    "route to",
    "route it",
    "farm out",
    "offload",
    "ask claude",
    "ask grok",
    "ask gemini",
    "ask chatgpt",
    "ask openai",
    "have claude",
    "have grok",
    "have gemini",
    "run on",
    "run it on",
    "run this on",
    "send to",
    "let claude",
    "let grok",
    "let gemini",
];

/// True when a clause carries an explicit delegation cue (see [`DELEGATION_CUES`]).
fn clause_has_delegation_cue(lower_clause: &str) -> bool {
    DELEGATION_CUES
        .iter()
        .any(|cue| contains_whole_phrase(lower_clause, cue))
}

/// Scan free text for providers the user is explicitly asking to **delegate**
/// work to (spawn a subagent on, ask/route/deploy, run on, …) — as opposed to a
/// bare mention. Only these should nudge cross-provider fan-out.
///
/// Detection is clause-scoped: a provider alias only counts when the *same*
/// clause (split on sentence/newline/comma boundaries) also carries a
/// delegation cue. So "I'm getting an error with grok" yields nothing, while
/// "spawn a grok subagent to audit failover" yields `["grok"]`.
pub fn delegated_providers_in_text(text: &str) -> Vec<String> {
    if text.trim().is_empty() {
        return Vec::new();
    }
    let mut out: Vec<String> = Vec::new();
    let mut seen: std::collections::HashSet<&'static str> = std::collections::HashSet::new();
    for clause in text.split(['.', '!', '?', ';', ',', '\n']) {
        let lower = clause.to_ascii_lowercase();
        if !clause_has_delegation_cue(&lower) {
            continue;
        }
        // Reuse the alias scanner, but only for clauses that carry a delegation
        // cue — so a bare mention in a cue-free clause never counts.
        for alias in named_providers_in_text(clause) {
            if let Some(p) = resolve_provider_alias(&alias) {
                // A sidecar (TypeSafe · Jev) is not somewhere work can be
                // delegated: it answers typed questions, it does not run turns.
                // "spawn a typesafe subagent" must not nudge a fan-out.
                if is_sidecar_provider(p.id) {
                    continue;
                }
                if seen.insert(p.id) {
                    out.push(alias);
                }
            }
        }
    }
    out
}

/// The default provider (Meta).
pub fn default_provider() -> &'static Provider {
    &PROVIDERS[0]
}

/// True for the localhost inference servers whose catalog `local-model` placeholder
/// provably 400s. `POST {"model":"local-model"}` was observed to 400 on a live
/// llama.cpp server on this machine, while a real id from `GET /v1/models` 200'd.
/// Those providers must lazy-resolve via `/models` instead of shipping a constant.
pub fn is_local_provider(id: &str) -> bool {
    matches!(
        id,
        "ollama" | "lmstudio" | "llamacpp" | "vllm" | "jan" | "litellm"
    )
}

/// Is this model id the placeholder that never resolves on a real local server?
pub fn is_placeholder_local_model(model: &str) -> bool {
    model.trim() == "local-model"
}

/// Data-handling posture of a provider, strongest → weakest. A hardened, honest
/// adaptation of Origin's ZDR/TEE tags for a **client** CLI: nur can't verify a
/// third party's deployment, so it only asserts `Local` (localhost = structurally
/// private) by default. `Tee` / `Zdr` are claims **you** make about your own
/// account or endpoint (set in the provider picker). `Standard` = assume
/// standard retention unless you know otherwise.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Privacy {
    /// Runs on your machine — prompts never leave localhost.
    Local,
    /// Trusted Execution Environment — hardware-encrypted enclave (Intel TDX/SGX).
    Tee,
    /// Zero Data Retention — a contractual promise not to retain or train.
    Zdr,
    /// Standard API terms — may retain (abuse monitoring, etc.).
    Standard,
}

impl Privacy {
    /// Higher = stronger privacy. Drives the failover floor.
    pub fn rank(self) -> u8 {
        match self {
            Privacy::Local => 3,
            Privacy::Tee => 2,
            Privacy::Zdr => 1,
            Privacy::Standard => 0,
        }
    }
    /// Short badge for the picker (empty for Standard — no clutter).
    pub fn tag(self) -> &'static str {
        match self {
            Privacy::Local => "LOCAL",
            Privacy::Tee => "TEE",
            Privacy::Zdr => "ZDR",
            Privacy::Standard => "",
        }
    }
    /// Canonical lowercase name (for saving overrides).
    pub fn as_str(self) -> &'static str {
        match self {
            Privacy::Local => "local",
            Privacy::Tee => "tee",
            Privacy::Zdr => "zdr",
            Privacy::Standard => "standard",
        }
    }
    /// Parse a config/override value (case-insensitive). Unknown → `None`.
    pub fn parse(s: &str) -> Option<Privacy> {
        match s.trim().to_ascii_lowercase().as_str() {
            "local" => Some(Privacy::Local),
            "tee" => Some(Privacy::Tee),
            "zdr" => Some(Privacy::Zdr),
            "standard" | "std" | "" => Some(Privacy::Standard),
            _ => None,
        }
    }
    /// Cycle to the next tier (picker toggle): Standard→Zdr→Tee→Local→Standard.
    pub fn next(self) -> Privacy {
        match self {
            Privacy::Standard => Privacy::Zdr,
            Privacy::Zdr => Privacy::Tee,
            Privacy::Tee => Privacy::Local,
            Privacy::Local => Privacy::Standard,
        }
    }
}

/// Built-in privacy tier per provider, from a review of each provider's public
/// data policy (retention + training). A user override always wins — see
/// [`effective_privacy`]. When a policy is unclear or a provider trains by
/// default, it stays `Standard` (the honest, conservative default).
pub fn builtin_privacy(id: &str) -> Privacy {
    match id {
        // Runs on your machine — prompts never leave localhost.
        "ollama" | "lmstudio" | "llamacpp" | "vllm" | "jan" => Privacy::Local,

        // Hardware-enclave inference with remote attestation + zero retention
        // (Venice runs on TEE partners NEAR AI / Phala; content never logged).
        "venice" => Privacy::Tee,

        // Business APIs that, by default, do NOT train on your data and offer or
        // default to zero data retention (verified from provider policy pages):
        //   openai/anthropic — no-train by default, ZDR available, short logs
        //   google — paid Gemini API is no-train
        //   xai — no-train by default, ZDR (enterprise)
        //   mistral (paid) · cohere · perplexity — no-train API data
        //   groq · cerebras · together · fireworks · deepinfra · hyperbolic ·
        //   nebius — inference clouds with ZDR / no-store defaults
        //   azure · bedrock — enterprise no-train + ZDR data handling
        //   openrouter · vercel — ZDR routing / gateway policy
        //   commandcode — documented no-train / no-sell, plus first-party ZDR
        //     routing (`x-cmd-zdr: 1`; Anthropic-route models ZDR at account
        //     level). Free/promo models may inherit upstream terms — the user
        //     can downgrade the tier in the picker if that matters.
        "openai" | "openai-cc" | "anthropic" | "google" | "xai" | "mistral" | "cohere"
        | "perplexity" | "groq" | "cerebras" | "together" | "fireworks" | "deepinfra"
        | "hyperbolic" | "nebius" | "azure" | "bedrock" | "openrouter" | "vercel"
        | "commandcode" => Privacy::Zdr,

        // Everything else stays Standard: trains by default (DeepSeek and the
        // Chinese labs, Meta's API), logs by default (observability gateways
        // like Portkey / Helicone / Cloudflare), decentralized/untrusted nodes
        // (Chutes), or no clear public ZDR/no-train commitment.
        _ => Privacy::Standard,
    }
}

/// Effective privacy for a provider id: a valid user override wins, else the
/// built-in default.
pub fn effective_privacy(
    overrides: &std::collections::HashMap<String, String>,
    id: &str,
) -> Privacy {
    overrides
        .get(id)
        .and_then(|s| Privacy::parse(s))
        .unwrap_or_else(|| builtin_privacy(id))
}

/// Catalog ids with `browser_auth: true`. Keep in sync with
/// `oauth::login_browser` / `refresh_tokens` match arms (enforced by tests).
pub fn oauth_browser_provider_ids() -> &'static [&'static str] {
    &[
        "openai",
        "xai",
        "kimi",
        "anthropic",
        "google",
        "antigravity",
        "azure",
        "github-models",
        "github-copilot",
        "cursor",
        "factory",
        "opencode",
        "meta",
        "deepseek",
        "zhipu",
        "nous",
        "commandcode",
        "cline",
    ]
}

/// Environment variables that count as this provider's own key.
///
/// Most catalog rows have one `env_key`. Meta Model API documents both
/// `META_API_KEY` (Muse Code) and `MODEL_API_KEY` (Model API dashboard).
/// Credentials nur reads for model access only. They are kept out of tool
/// subprocesses (bash, background jobs, the REPL's shell): `printenv`, a
/// stray `env` dump or a prompt-injected `curl` would otherwise put every key
/// in the transcript or on the wire. General developer tokens that the user's
/// own tools read (`GITHUB_TOKEN` for gh and git, `HF_TOKEN`, Cloudflare's
/// token for wrangler, AWS's for the AWS CLI) stay.
pub fn is_model_provider_key(name: &str) -> bool {
    const KEEP: &[&str] = &[
        "GITHUB_TOKEN",
        "HF_TOKEN",
        "CLOUDFLARE_API_TOKEN",
        "AWS_BEARER_TOKEN_BEDROCK",
    ];
    let name = name.to_ascii_uppercase();
    if KEEP.contains(&name.as_str()) {
        return false;
    }
    if name == "NUR_API_KEY" {
        return true;
    }
    let known = |key: &str| name == key || name == format!("{key}S");
    PROVIDERS
        .iter()
        .chain(SIDECAR_PROVIDERS.iter())
        .flat_map(|p| provider_env_keys(p.id))
        .any(known)
}

pub fn provider_env_keys(provider_id: &str) -> Vec<&'static str> {
    match provider_id {
        "meta" => vec!["META_API_KEY", "MODEL_API_KEY"],
        // Command Code's own CLI exports `COMMAND_CODE_API_KEY`; third-party
        // tooling standardized on `CMD_API_KEY`. Accept both.
        "commandcode" => vec!["COMMAND_CODE_API_KEY", "CMD_API_KEY"],
        other => by_id(other).map(|p| vec![p.env_key]).unwrap_or_default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The TypeSafe sidecar is pinned in the picker and reachable as a
    /// credential, but it must never join the chat catalog or behave like a
    /// delegation target.
    #[test]
    fn typesafe_is_a_pinned_sidecar_not_a_catalog_provider() {
        let ids: Vec<&str> = sidecar_providers().iter().map(|p| p.id).collect();
        assert_eq!(ids, ["typesafe", "enclave"]);
        assert!(is_sidecar_provider("typesafe"));
        assert!(is_sidecar_provider("enclave"));
        assert!(!is_sidecar_provider("meta"));
        assert!(
            !PROVIDERS
                .iter()
                .any(|p| p.id == "typesafe" || p.id == "enclave"),
            "the chat catalog count and every doc that mirrors it stay valid"
        );
        // Resolvable as a credential-bearing id ...
        assert_eq!(by_id("typesafe").map(|p| p.id), Some("typesafe"));
        assert_eq!(
            by_id("typesafe").map(|p| p.default_model),
            Some("jev-latest")
        );
        // ... but never nudged as somewhere to delegate work.
        let nudge = delegated_providers_in_text("spawn a typesafe subagent for this");
        assert!(nudge.is_empty(), "{nudge:?}");
        // A real provider in the same sentence still resolves.
        let nudge = delegated_providers_in_text("spawn a grok subagent for this");
        assert!(
            !nudge.is_empty(),
            "the sidecar must not break real delegation"
        );
    }

    /// Ways the name tables can rot: an alias pointing at an id that left the
    /// catalog, an alias that shadows a real id, an import source that names
    /// nothing, or the route names from the OMP bridge and vendor CLIs
    /// (`chatgpt`, `codex`, `opencode-go`) failing to reach the shared login.
    #[test]
    fn every_alias_and_import_source_resolves_to_one_catalog_id() {
        for (alias, id) in PROVIDER_ALIASES {
            assert!(
                by_id(id).is_some(),
                "alias {alias} points at unknown id {id}"
            );
            assert!(
                PROVIDERS.iter().all(|p| p.id != *alias),
                "alias {alias} shadows a catalog id"
            );
            assert_eq!(
                resolve_provider_alias(alias).map(|p| p.id),
                Some(*id),
                "alias {alias}"
            );
        }
        for (source, id) in IMPORT_SOURCES {
            assert_eq!(
                import_source_provider(source).map(|p| p.id),
                Some(*id),
                "import source {source}"
            );
        }
        for p in PROVIDERS {
            assert_eq!(resolve_provider_alias(p.id).map(|x| x.id), Some(p.id));
            assert_eq!(import_source_provider(p.id).map(|x| x.id), Some(p.id));
        }
        // The spellings the first-run report tried, all one account each.
        for raw in ["chatgpt", "codex", "openai-codex", "openai-codex-device"] {
            assert_eq!(resolve_provider_alias(raw).map(|p| p.id), Some("openai"));
        }
        for raw in ["opencode-go", "opencode-zen", "zen"] {
            assert_eq!(resolve_provider_alias(raw).map(|p| p.id), Some("opencode"));
        }
    }

    #[test]
    fn unknown_provider_names_the_closest_spelling_and_lists_ids() {
        let msg = unknown_provider_message("opencod-go");
        assert!(msg.contains("Did you mean 'opencode'"), "{msg}");
        assert!(msg.contains("Valid ids: "), "{msg}");
        assert!(msg.contains("openai"), "{msg}");
        let msg = unknown_provider_message("antropic");
        assert!(msg.contains("'anthropic'"), "{msg}");
        // Far from everything: no guess, still the list.
        let msg = unknown_provider_message("zzqqxx");
        assert!(!msg.contains("Did you mean"), "{msg}");
        assert!(msg.contains("Valid ids"), "{msg}");
        let help = login_help_text();
        for p in PROVIDERS {
            assert!(help.contains(p.id), "help lacks {}", p.id);
        }
        assert!(help.contains("import --from codex"), "{help}");
    }

    #[test]
    fn billing_note_separates_subscription_from_per_token_routes() {
        assert!(
            billing_note("opencode", false, OPENCODE_ZEN_BASE_URL, "claude-sonnet-5")
                .contains("per token")
        );
        assert!(
            billing_note("opencode", false, OPENCODE_GO_BASE_URL, "kimi-k3")
                .contains("subscription")
        );
        assert!(billing_note(
            "opencode",
            false,
            OPENCODE_ZEN_BASE_URL,
            "opencode-go/kimi-k3"
        )
        .contains("subscription"));
        assert!(
            billing_note("openai", true, OPENAI_OAUTH_BASE_URL, "gpt-5.5").contains("subscription")
        );
        assert!(
            billing_note("openai", false, "https://api.openai.com/v1", "gpt-5.5")
                .contains("per token")
        );
        assert!(
            billing_note("ollama", false, "http://localhost:11434/v1", "llama3")
                .contains("no per-token")
        );
    }

    #[test]
    fn named_providers_in_text_finds_aliases_without_false_positives() {
        let hits = named_providers_in_text(
            "Deploy a claude review and a grok audit; also try antigravity for the implement step.",
        );
        assert!(hits.iter().any(|h| h.contains("claude")), "{hits:?}");
        assert!(hits.iter().any(|h| h.contains("grok")), "{hits:?}");
        assert!(hits.iter().any(|h| h.contains("antigravity")), "{hits:?}");
        // Dedup by catalog id: "claude" + "anthropic" should not double-count.
        let hits2 = named_providers_in_text("use claude and anthropic together");
        assert_eq!(hits2.len(), 1, "same provider once: {hits2:?}");
        // Ordinary prose without a real provider name.
        assert!(named_providers_in_text("fix the auth module carefully").is_empty());
        // Whole-word: "pro" alone is not scanned; "gemini pro" is.
        assert!(named_providers_in_text("write a pro implementation").is_empty());
        assert!(named_providers_in_text("run on gemini pro").contains(&"gemini pro".into()));
    }

    #[test]
    fn delegated_providers_requires_intent_not_bare_mention() {
        // Bare mentions — must NOT trigger cross-provider fan-out.
        assert!(
            delegated_providers_in_text("I'm getting an error while using claude").is_empty(),
            "mere mention must not delegate"
        );
        assert!(
            delegated_providers_in_text("the grok output looked wrong").is_empty(),
            "passing reference must not delegate"
        );
        assert!(
            delegated_providers_in_text("5.6 sol is slow, and gemini too").is_empty(),
            "comparisons must not delegate"
        );
        assert!(
            delegated_providers_in_text(
                "fix the stream must be true issue for openai subagent spawning natively"
            )
            .is_empty(),
            "a bug request ABOUT OpenAI subagent spawning is not a delegation ask"
        );
        assert!(
            delegated_providers_in_text(
                "I love gpt 5.6 sol. Regardless, spawn me a subagent and do xyz"
            )
            .is_empty(),
            "provider mention in another clause must not route the later generic spawn"
        );

        // Explicit delegation — must trigger.
        assert!(
            delegated_providers_in_text("spawn a claude subagent to review auth")
                .iter()
                .any(|h| h.contains("claude")),
            "explicit spawn should delegate"
        );
        assert!(
            delegated_providers_in_text("have grok audit the failover paths")
                .iter()
                .any(|h| h.contains("grok")),
            "have <provider> <verb> should delegate"
        );
        assert!(
            delegated_providers_in_text("run this on gemini and fan out to claude").len() >= 2,
            "multi-target delegation"
        );

        // Clause scoping: cue in one clause must not leak to a mention in another.
        assert!(
            delegated_providers_in_text("spawn a subagent to fix auth. by the way grok was down")
                .iter()
                .all(|h| !h.contains("grok")),
            "delegation cue must not leak across clauses to a bare mention"
        );
    }

    /// A credential's *kind* decides the endpoint, not just the provider id.
    /// Every cross-provider client (subagent routing, failover) builds through
    /// this, so an OAuth token must never be aimed at the key-only host.
    #[test]
    fn endpoint_follows_the_credential_kind() {
        let openai = by_id("openai").expect("openai in catalog");
        let (base, style, model) = endpoint_for_credential(openai, false);
        assert_eq!(base, openai.base_url, "API key keeps the catalog host");
        assert_eq!(style, openai.style);
        assert_eq!(model, openai.default_model);

        let (base, _, _) = endpoint_for_credential(openai, true);
        assert_eq!(
            base, OPENAI_OAUTH_BASE_URL,
            "ChatGPT session → Codex backend"
        );

        // Grok Build sessions change host, wire format AND model line.
        let xai = by_id("xai").expect("xai in catalog");
        let (base, style, model) = endpoint_for_credential(xai, true);
        assert_eq!(base, XAI_OAUTH_BASE_URL);
        assert_eq!(style, ApiStyle::Responses, "proxy is Responses-shaped");
        assert_eq!(model, XAI_DEFAULT_MODEL);
        assert_eq!(endpoint_for_credential(xai, false).1, xai.style);

        let zhipu = by_id("zhipu").expect("zhipu in catalog");
        let (base, style, model) = endpoint_for_credential(zhipu, true);
        assert_eq!(base, ZHIPU_CODING_BASE_URL);
        assert_eq!(style, zhipu.style);
        assert_eq!(model, ZHIPU_CODING_DEFAULT_MODEL);
        assert_eq!(endpoint_for_credential(zhipu, false).0, ZHIPU_BASE_URL);
        assert_eq!(endpoint_for_credential(zhipu, false).2, ZHIPU_DEFAULT_MODEL);

        // A Google sign-in is never routed to Cloud Code's internal API: the
        // catalog host stays, and the client moves it to Vertex AI.
        let google = by_id("google").expect("google in catalog");
        let (base, style, _) = endpoint_for_credential(google, true);
        assert_eq!(base, google.base_url);
        assert_eq!(style, google.style);
        assert_eq!(
            endpoint_for_credential(google, false).0,
            google.base_url,
            "a bare Gemini API key stays on the OpenAI-compat host"
        );

        // Kimi Code sessions have their own inference host.
        let kimi = by_id("kimi").expect("kimi in catalog");
        assert_eq!(endpoint_for_credential(kimi, true).0, KIMI_CODE_BASE_URL);

        // Providers with no OAuth backend are unchanged either way.
        let anthropic = by_id("anthropic").expect("anthropic in catalog");
        assert_eq!(
            endpoint_for_credential(anthropic, true),
            endpoint_for_credential(anthropic, false)
        );
    }

    /// Effort rungs are per-provider and open-ended. A level the provider does
    /// not have must be clamped, a provider with no knob must yield nothing,
    /// and a name nur has never heard of must pass straight through — vendors
    /// add rungs faster than nur ships releases.
    #[test]
    fn effort_is_derived_per_provider_and_stays_open_ended() {
        let openai = ["minimal", "low", "medium", "high", "xhigh"];
        // OpenAI-shaped: its own rungs, passed through untouched.
        assert_eq!(effort_levels("openai", "gpt-5.5"), openai);
        assert_eq!(
            nearest_effort("openai", "gpt-5.5", "xhigh").as_deref(),
            Some("xhigh")
        );

        // Current Grok routes preserve medium and xhigh; older mini has two ends.
        assert_eq!(
            effort_levels("xai", "grok-4.7"),
            ["low", "medium", "high", "xhigh"]
        );
        assert_eq!(
            nearest_effort("xai", "grok-4.7", "xhigh").as_deref(),
            Some("xhigh")
        );
        // Equidistant: round up rather than silently downgrade the default.
        assert_eq!(
            nearest_effort("xai", "grok-4.7", "medium").as_deref(),
            Some("medium")
        );
        assert_eq!(
            nearest_effort("xai", "grok-4.7", "minimal").as_deref(),
            Some("low")
        );
        assert_eq!(
            nearest_effort("xai", "grok-4.7", "low").as_deref(),
            Some("low")
        );

        // No effort control at all: omit the field rather than send one the
        // endpoint will reject.
        for (id, model) in [("minimax", "MiniMax-M2.7"), ("meta", "muse-spark-1.3")] {
            assert!(
                effort_levels(id, model).is_empty(),
                "{id} should have no rungs"
            );
            assert!(!supports_effort(id, model), "{id}");
            assert_eq!(nearest_effort(id, model, "high"), None, "{id}");
        }

        // A rung a vendor shipped after this build must still reach them.
        assert_eq!(
            nearest_effort("openai", "gpt-5.5", "ludicrous").as_deref(),
            Some("ludicrous"),
            "unknown rungs are forwarded, not rejected"
        );
        assert_eq!(
            nearest_effort("xai", "grok-4.7", "ludicrous").as_deref(),
            Some("ludicrous")
        );

        // Case and padding are normalised; empty falls back to a sane default.
        assert_eq!(
            nearest_effort("openai", "gpt-5.5", "  HIGH ").as_deref(),
            Some("high")
        );
        assert_eq!(
            nearest_effort("openai", "gpt-5.5", "").as_deref(),
            Some("medium")
        );

        // Unknown provider ids get the OpenAI rungs rather than nothing, so a
        // custom/self-hosted endpoint is not silently stripped of the knob.
        assert_eq!(effort_levels("some-new-vendor", "any-model"), openai);
    }

    /// `max` and `ultracode` sit above every wire rung, so each provider gets its
    /// strongest one. `ultracode` is a nur mode and must never reach the wire.
    #[test]
    fn top_rungs_absorb_max_and_ultracode() {
        for (provider, model, top) in [
            ("openai", "gpt-5.5", "xhigh"),
            ("xai", "grok-4.7", "xhigh"),
            ("openai", "gpt-5.6", "max"),
            ("openai", "gpt-5.6-sol", "max"),
            ("xai", "grok-3-mini", "high"),
            ("nous", "ox-alpha", "max"),
            ("anthropic", "claude-opus-5", "max"),
            ("anthropic", "claude-opus-4-5", "high"),
            // New Chat Completions tables (PR19): strongest rung per route.
            ("groq", "openai/gpt-oss-120b", "high"),
            ("mistral", "mistral-large-latest", "high"),
            ("together", "openai/gpt-oss-120b", "high"),
            (
                "fireworks",
                "accounts/fireworks/models/llama-v3p3-70b-instruct",
                "max",
            ),
            ("cohere", "command-a-03-2025", "high"),
            ("kimi", "kimi-k3", "max"),
            ("deepseek", "deepseek-chat", "max"),
            ("openrouter", "openai/gpt-5.5", "high"),
            ("zhipu", "glm-5.3", "max"),
        ] {
            for want in ["max", "ultracode"] {
                assert_eq!(
                    nearest_effort(provider, model, want).as_deref(),
                    Some(top),
                    "{provider} {model} {want}"
                );
            }
        }
        for provider in PROVIDERS {
            assert_ne!(
                nearest_effort(provider.id, provider.default_model, "ultracode").as_deref(),
                Some("ultracode"),
                "{} would receive the literal ultracode",
                provider.id
            );
        }
    }

    /// New Chat Completions tables (PR19): each route exposes its native
    /// ladder, binary toggles keep `none` + their on-rung, and never-reason
    /// / unverified routes stay empty so the field is omitted.
    #[test]
    fn chat_completion_routes_carry_their_native_ladder() {
        // GPT-OSS routes (Groq, Together): three-rung scale.
        for (provider, model) in [
            ("groq", "openai/gpt-oss-120b"),
            ("together", "openai/gpt-oss-120b"),
        ] {
            assert_eq!(
                effort_levels(provider, model),
                ["low", "medium", "high"],
                "{provider} {model}"
            );
        }
        // Groq Qwen binary toggle: off, or on.
        assert_eq!(effort_levels("groq", "qwen/qwen3-32b"), ["none", "high"]);
        assert_eq!(
            nearest_effort("groq", "qwen/qwen3-32b", "medium").as_deref(),
            Some("high")
        );
        assert_eq!(
            nearest_effort("groq", "qwen/qwen3-32b", "none").as_deref(),
            Some("none")
        );
        // Mistral: reasoning models toggle, others omit the field.
        assert_eq!(
            effort_levels("mistral", "mistral-large-latest"),
            ["none", "high"]
        );
        assert_eq!(
            nearest_effort("mistral", "mistral-large-latest", "medium").as_deref(),
            Some("high")
        );
        assert!(effort_levels("mistral", "codestral-latest").is_empty());
        assert_eq!(nearest_effort("mistral", "codestral-latest", "high"), None);
        // Together DeepSeek V4 Pro: only high/max.
        assert_eq!(
            effort_levels("together", "deepseek-ai/DeepSeek-V4-Pro"),
            ["low", "high", "max"]
        );
        assert_eq!(
            nearest_effort("together", "deepseek-ai/DeepSeek-V4-Pro", "medium").as_deref(),
            Some("high")
        );
        // Fireworks / Cohere / DeepSeek / Kimi / Zhipu / Qwen / OpenRouter.
        assert_eq!(
            effort_levels(
                "fireworks",
                "accounts/fireworks/models/llama-v3p3-70b-instruct"
            ),
            ["none", "low", "medium", "high", "max"]
        );
        assert_eq!(
            effort_levels("cohere", "command-a-03-2025"),
            ["none", "high"]
        );
        assert_eq!(
            nearest_effort("cohere", "command-a-03-2025", "medium").as_deref(),
            Some("high")
        );
        assert_eq!(
            effort_levels("deepseek", "deepseek-chat"),
            ["low", "high", "max"]
        );
        assert_eq!(
            nearest_effort("deepseek", "deepseek-chat", "medium").as_deref(),
            Some("high")
        );
        assert_eq!(effort_levels("kimi", "kimi-k3"), ["low", "high", "max"]);
        assert_eq!(effort_levels("kimi", "kimi-k2"), ["low", "high"]);
        assert_eq!(effort_levels("zhipu", "glm-5.3"), ["low", "high", "max"]);
        assert_eq!(effort_levels("qwen", "qwen-max"), ["none", "high"]);
        assert_eq!(
            effort_levels("openrouter", "openai/gpt-5.5"),
            ["low", "medium", "high"]
        );
        // Gemini native path takes low/medium/high (MINIMAL folds up to low).
        assert_eq!(
            effort_levels("antigravity", "gemini-3.1-pro"),
            ["low", "medium", "high"]
        );
        assert_eq!(
            nearest_effort("antigravity", "gemini-3.1-pro", "minimal").as_deref(),
            Some("low")
        );
        // A gateway forwarding OpenAI-shaped effort narrows to the family:
        // Claude and Gemini never take `minimal`, GPT-6 rejects it too, and
        // Haiku has no effort control at all.
        assert_eq!(
            effort_levels("opencode", "claude-sonnet-5-5"),
            ["low", "medium", "high", "xhigh"]
        );
        assert!(effort_levels("vercel", "anthropic/claude-haiku-4-5").is_empty());
        assert_eq!(
            effort_levels("requesty", "google/gemini-4-carbon"),
            ["low", "medium", "high"]
        );
        assert_eq!(
            effort_levels("cline", "gpt-6.1-sol"),
            ["low", "medium", "high", "xhigh"]
        );
        // Display follows the wire: a clamped level shows the rung sent, a
        // route with no field shows `default`, the menu is the route's own.
        let carbon = effort_levels("google", "gemini-4-carbon");
        assert_eq!(effort_display(carbon, "max"), "high");
        assert_eq!(effort_display(&[], "high"), "default");
        assert_eq!(effort_display(carbon, "ultracode"), "ultracode");
        assert_eq!(effort_menu(carbon), ["low", "medium", "high", "ultracode"]);
        assert_eq!(effort_menu(&[]), ["ultracode"]);
        // Rungs a provider publishes win over the table: ordered on the
        // ladder, unknown names and `ultracode` dropped, an empty list meaning
        // no effort control. Model ids here are unique to this test because
        // the registry is process-wide.
        record_efforts_from_listing(
            "openrouter",
            r#"{"data":[
                {"id":"zz-test/listed","reasoning":{"supported_efforts":["max","low","turbo","xhigh","high","medium","ultracode"]}},
                {"id":"zz-test/plain","reasoning":{"supported_efforts":[]}},
                {"id":"zz-test/silent"}
            ]}"#,
        );
        assert_eq!(
            effort_levels("openrouter", "zz-test/listed"),
            ["low", "medium", "high", "xhigh", "max"]
        );
        assert!(effort_levels("openrouter", "zz-test/plain").is_empty());
        assert_eq!(
            effort_levels("openrouter", "zz-test/silent"),
            static_effort_levels("openrouter", "zz-test/silent")
        );
        // A gateway keeps only discovered rungs its forwarded field accepts.
        record_live_efforts(
            "opencode",
            "zz-gateway-model",
            &["max".into(), "xhigh".into(), "high".into(), "low".into()],
        );
        assert_eq!(
            effort_levels("opencode", "zz-gateway-model"),
            ["low", "high", "xhigh"]
        );
        // A route whose adapter rewrites effort ignores discovery.
        record_live_efforts("groq", "zz-groq-model", &["low".into(), "max".into()]);
        assert_eq!(
            effort_levels("groq", "zz-groq-model"),
            static_effort_levels("groq", "zz-groq-model")
        );
        // The Gemini API adds `xhigh` for Neon and Hydrogen only.
        assert_eq!(
            effort_levels("google", "gemini-4-hydrogen"),
            ["low", "medium", "high", "xhigh"]
        );
        assert_eq!(
            nearest_effort("google", "gemini-4-carbon", "xhigh").as_deref(),
            Some("high")
        );
        // Local engines without support stay empty (except vLLM = OpenAI-shaped).
        for id in ["ollama", "llamacpp", "lmstudio", "minimax", "meta"] {
            assert!(
                effort_levels(id, "any-model").is_empty(),
                "{id} should have no rungs"
            );
        }
        assert_eq!(
            effort_levels("vllm", "local-model"),
            ["minimal", "low", "medium", "high", "xhigh"]
        );
    }

    /// The names people actually type map onto ladder rungs everywhere effort
    /// is read: `/effort`, `--effort`, and `config.toml`.
    #[test]
    fn effort_aliases_name_ladder_rungs() {
        for (typed, rung) in [
            ("med", "medium"),
            ("Extra", "xhigh"),
            ("x-high", "xhigh"),
            ("extra-high", "xhigh"),
            ("MAXIMUM", "max"),
            ("ultra", "ultracode"),
            (" high ", "high"),
            ("ludicrous", "ludicrous"),
        ] {
            assert_eq!(canonical_effort(typed), rung, "{typed}");
        }
        assert_eq!(
            nearest_effort("openai", "gpt-5.5", "extra").as_deref(),
            Some("xhigh")
        );
        assert_eq!(
            nearest_effort("xai", "grok-4.7", "med").as_deref(),
            Some("medium")
        );
    }

    /// Claude's `output_config.effort` rungs depend on the model, and sending one
    /// a model lacks is a 400. Aliases resolve the way the Messages adapter does.
    #[test]
    fn claude_effort_follows_the_model() {
        let all = ["low", "medium", "high", "xhigh", "max"];
        let no_xhigh = ["low", "medium", "high", "max"];
        let basic = ["low", "medium", "high"];
        for model in [
            "claude-fable-5-1",
            "claude-fable-5",
            "claude-mythos-5-1",
            "claude-opus-5-5",
            "claude-opus-5",
            "claude-sonnet-5",
            "claude-opus-4-8",
            "claude-opus-4-7",
            "sonnet",
            "opus",
        ] {
            assert_eq!(effort_levels("anthropic", model), all, "{model}");
        }
        for model in [
            "claude-opus-4-6",
            "claude-sonnet-4-6",
            "claude-mythos-preview",
        ] {
            assert_eq!(effort_levels("anthropic", model), no_xhigh, "{model}");
        }
        for model in ["claude-opus-4-5", "claude-opus-4-5-20251101"] {
            assert_eq!(effort_levels("anthropic", model), basic, "{model}");
        }
        for model in [
            "claude-haiku-4-5",
            "haiku",
            "claude-sonnet-4-5",
            "claude-opus-4-1",
            "claude-3-7-sonnet-latest",
        ] {
            assert!(effort_levels("anthropic", model).is_empty(), "{model}");
            assert_eq!(nearest_effort("anthropic", model, "high"), None, "{model}");
        }
        // Missing rungs clamp by ladder position, ties rounding up.
        assert_eq!(
            nearest_effort("anthropic", "claude-opus-4-6", "xhigh").as_deref(),
            Some("max")
        );
        assert_eq!(
            nearest_effort("anthropic", "claude-opus-4-5", "minimal").as_deref(),
            Some("low")
        );
    }

    #[test]
    fn ids_are_unique_and_default_is_meta() {
        let mut ids: Vec<&str> = PROVIDERS.iter().map(|p| p.id).collect();
        let n = ids.len();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), n, "duplicate provider id");
        assert_eq!(default_provider().id, "meta");
        // This IS a tripwire, and breaking on every addition/removal is the
        // entire point: six user-facing docs quote the provider count, and when
        // this was relaxed to `>= 50` the `yi` removal took the catalog to 60
        // while README/docs kept advertising 61. A test that cannot fail cannot
        // remind you to update them. If you change the catalog, update
        // `PROVIDER_COUNT_DOC_SITES` below too.
        assert_eq!(
            PROVIDERS.len(),
            90,
            "provider count changed — update the docs that quote it: {}",
            PROVIDER_COUNT_DOC_SITES.join(", ")
        );
    }

    /// Command Code: OpenAI Chat Completions gateway with an Anthropic-shaped
    /// side door for Claude. The catalog row pins the CC base; per-model
    /// routing to `/messages` lives in `api::client::routed_for_model`.
    #[test]
    fn commandcode_speaks_chat_completions_with_a_studio_key() {
        let p = by_id("commandcode").expect("commandcode is in the catalog");
        assert_eq!(p.name, "Command Code");
        assert_eq!(p.base_url, COMMANDCODE_BASE_URL);
        assert_eq!(p.base_url, "https://api.commandcode.ai/provider/v1");
        assert_eq!(p.env_key, "COMMAND_CODE_API_KEY");
        assert_eq!(p.default_model, "deepseek/deepseek-v4-flash");
        assert_eq!(p.style, ApiStyle::ChatCompletions);
        assert!(!p.key_optional);
        // First-party studio browser sign-in (same flow the `cmd` CLI drives).
        assert!(p.browser_auth);
        assert!(
            oauth_browser_provider_ids().contains(&"commandcode"),
            "commandcode must advertise its browser sign-in flow"
        );
        // Both documented env spellings are scanned at startup.
        assert_eq!(
            provider_env_keys("commandcode"),
            vec!["COMMAND_CODE_API_KEY", "CMD_API_KEY"]
        );
    }

    #[test]
    fn commandcode_is_resolvable_by_alias_and_display_name() {
        assert_eq!(
            resolve_provider_alias("commandcode").map(|p| p.id),
            Some("commandcode")
        );
        assert_eq!(
            resolve_provider_alias("command-code").map(|p| p.id),
            Some("commandcode")
        );
        assert_eq!(
            resolve_provider_alias("Command Code").map(|p| p.id),
            Some("commandcode")
        );
        // The free-text scanner must find it so cross-provider steers work.
        assert!(
            named_providers_in_text("spawn a commandcode subagent to audit the router")
                .iter()
                .any(|h| h.contains("commandcode")),
        );
    }

    /// Ultramarine's effort field takes only low/high/max, so the ladder must
    /// clamp onto those three and every alias must land on the one id.
    #[test]
    fn paperinstruments_speaks_chat_completions_with_a_three_rung_effort_ladder() {
        let p = by_id("paperinstruments").expect("paperinstruments is in the catalog");
        assert_eq!(p.base_url, "https://api.paperinstruments.com/v1");
        assert_eq!(p.default_model, "ultramarine-1-flash");
        assert_eq!(p.env_key, "PAPERINSTRUMENTS_API_KEY");
        assert_eq!(p.style, ApiStyle::ChatCompletions);
        assert!(!p.browser_auth);
        for (want, got) in [
            ("minimal", "low"),
            ("medium", "high"),
            ("xhigh", "max"),
            ("ultracode", "max"),
        ] {
            assert_eq!(
                nearest_effort("paperinstruments", p.default_model, want).as_deref(),
                Some(got),
                "{want}"
            );
        }
        for alias in ["paper-instruments", "ultramarine", "Paper Instruments"] {
            assert_eq!(
                resolve_provider_alias(alias).map(|p| p.id),
                Some("paperinstruments"),
                "{alias}"
            );
        }
    }

    /// Morph speaks Chat Completions with an effort ladder per model family:
    /// the DeepSeek snapshots go up to `max`, the GLM and Kimi models stop at
    /// `high`, and every spelling of the vendor lands on the one id.
    #[test]
    fn morph_is_chat_completions_with_a_ladder_per_model_family() {
        let p = by_id("morph").expect("morph is in the catalog");
        assert_eq!(p.base_url, "https://api.morphllm.com/v1");
        assert_eq!(p.default_model, "morph-glm53-744b");
        assert_eq!(p.env_key, "MORPH_API_KEY");
        assert_eq!(p.style, ApiStyle::ChatCompletions);
        for (model, want, got) in [
            ("morph-dsv41flash-1017", "medium", "high"),
            ("morph-dsv41flash", "ultracode", "max"),
            ("morph-dsv41flash", "minimal", "low"),
            ("morph-glm53-744b", "max", "high"),
            ("morph-kimik3", "medium", "medium"),
        ] {
            assert_eq!(
                nearest_effort("morph", model, want).as_deref(),
                Some(got),
                "{model} {want}"
            );
        }
        for alias in ["morphllm", "Morph", "morph-llm"] {
            assert_eq!(
                resolve_provider_alias(alias).map(|p| p.id),
                Some("morph"),
                "{alias}"
            );
        }
    }

    /// Their data policy documents no-train / no-sell plus first-party ZDR
    /// routing, so the built-in tier is Zdr (user overrides still win).
    #[test]
    fn commandcode_defaults_to_the_zdr_privacy_tier() {
        assert_eq!(builtin_privacy("commandcode"), Privacy::Zdr);
    }

    #[test]
    fn privacy_tiers_rank_parse_and_override() {
        // Strongest → weakest: Local > Tee > Zdr > Standard.
        assert!(Privacy::Local.rank() > Privacy::Tee.rank());
        assert!(Privacy::Tee.rank() > Privacy::Zdr.rank());
        assert!(Privacy::Zdr.rank() > Privacy::Standard.rank());
        assert_eq!(Privacy::parse("TEE"), Some(Privacy::Tee));
        assert_eq!(Privacy::parse("zdr"), Some(Privacy::Zdr));
        assert_eq!(Privacy::parse("nonsense"), None);
        // Research-backed built-in tiers.
        assert_eq!(builtin_privacy("ollama"), Privacy::Local); // localhost
        assert_eq!(builtin_privacy("venice"), Privacy::Tee); // hardware enclave
        assert_eq!(builtin_privacy("openai"), Privacy::Zdr); // no-train + ZDR
        assert_eq!(builtin_privacy("anthropic"), Privacy::Zdr);
        assert_eq!(builtin_privacy("deepseek"), Privacy::Standard); // trains, China
        assert_eq!(builtin_privacy("meta"), Privacy::Standard);
        // A user override wins over the built-in default (here: a downgrade).
        let mut ov = std::collections::HashMap::new();
        ov.insert("openai".to_string(), "standard".to_string());
        assert_eq!(effective_privacy(&ov, "openai"), Privacy::Standard);
        // No override → built-in still applies.
        assert_eq!(effective_privacy(&ov, "ollama"), Privacy::Local);
    }

    /// Poolside Platform: OpenAI-compatible Chat Completions, Bearer key.
    #[test]
    fn poolside_speaks_chat_completions_with_a_platform_key() {
        let p = by_id("poolside").expect("poolside is in the catalog");
        assert_eq!(p.name, "Poolside");
        assert_eq!(p.base_url, POOLSIDE_BASE_URL);
        assert_eq!(p.base_url, "https://inference.poolside.ai/v1");
        assert_eq!(p.env_key, "POOLSIDE_API_KEY");
        assert_eq!(p.default_model, "poolside/laguna-s-2.1");
        assert_eq!(p.style, ApiStyle::ChatCompletions);
        // A key is required, and there is no OAuth flow to drive — the Platform
        // "browser sign-in" only issues a key for you to paste.
        assert!(!p.key_optional);
        assert!(!p.browser_auth);
        assert!(
            !oauth_browser_provider_ids().contains(&"poolside"),
            "poolside must not claim a browser sign-in flow"
        );
    }

    /// No public no-train / retention commitment is documented, so Poolside
    /// takes the conservative default rather than an unearned ZDR badge.
    #[test]
    fn poolside_defaults_to_the_conservative_privacy_tier() {
        assert_eq!(builtin_privacy("poolside"), Privacy::Standard);
        // …and a user who knows their deployment can still say otherwise.
        let mut ov = std::collections::HashMap::new();
        ov.insert("poolside".to_string(), "zdr".to_string());
        assert_eq!(effective_privacy(&ov, "poolside"), Privacy::Zdr);
    }

    /// Cline: one Bearer credential, Chat Completions for every model, and
    /// OpenRouter-style `vendor/model` ids that must survive verbatim.
    #[test]
    fn cline_speaks_chat_completions_with_one_gateway_key() {
        let p = by_id("cline").expect("cline is in the catalog");
        assert_eq!(p.name, "Cline");
        assert_eq!(p.base_url, CLINE_BASE_URL);
        assert_eq!(p.base_url, "https://api.cline.bot/api/v1");
        assert_eq!(p.env_key, "CLINE_API_KEY");
        assert_eq!(p.default_model, "anthropic/claude-sonnet-5");
        assert_eq!(p.style, ApiStyle::ChatCompletions);
        assert!(!p.key_optional);
        // Cline accounts sign in through `cline auth cline`; that account token
        // authenticates the same endpoint as a pasted API key.
        assert!(p.browser_auth);
        assert!(
            oauth_browser_provider_ids().contains(&"cline"),
            "cline must advertise its account sign-in flow"
        );
        assert_eq!(provider_env_keys("cline"), vec!["CLINE_API_KEY"]);
    }

    /// The `vendor/model` id is part of the wire format, not a nur
    /// `provider/model` pair: any normalization that stripped or rewrote the
    /// prefix would 404 every Cline turn with no hint why.
    #[test]
    fn cline_model_ids_pass_through_untouched() {
        assert_eq!(
            normalize_model_for("cline", "anthropic/claude-sonnet-5"),
            "anthropic/claude-sonnet-5"
        );
        assert_eq!(
            normalize_model_for("cline", "  openai/gpt-6-astra  "),
            "openai/gpt-6-astra"
        );
        // Failover seeds its plan from this field, so it must stay a real id.
        assert_eq!(
            by_id("cline").expect("cline").default_model,
            "anthropic/claude-sonnet-5"
        );
    }

    #[test]
    fn cline_is_resolvable_by_alias_display_name_and_free_text() {
        assert_eq!(resolve_provider_alias("cline").map(|p| p.id), Some("cline"));
        assert_eq!(
            resolve_provider_alias("cline-bot").map(|p| p.id),
            Some("cline")
        );
        assert_eq!(resolve_provider_alias("Cline").map(|p| p.id), Some("cline"));
        // "a cline subagent" — filler words must not defeat the lookup.
        assert_eq!(
            resolve_provider_alias("cline subagent").map(|p| p.id),
            Some("cline")
        );
        // The free-text scanner must find it so cross-provider steers work.
        assert!(
            named_providers_in_text("spawn a cline subagent to audit the router")
                .iter()
                .any(|h| h.contains("cline")),
        );
    }

    /// "cline" is a whole word inside a larger English one ("decline",
    /// "incline", "declined") — the scanner must stay silent there.
    #[test]
    fn cline_does_not_fire_inside_ordinary_english_words() {
        for prose in [
            "I decline to answer that.",
            "The decline was steep and the incline steeper.",
            "Please decline the request politely.",
            "Reclined seating does not matter here.",
        ] {
            assert!(
                named_providers_in_text(prose).is_empty(),
                "false positive on: {prose}"
            );
        }
        // Same guard applies to the routing scanner's own PHRASES list — see
        // `agent::loop::provider_routing_ignores_decline` for the paired case.
    }

    /// Cline publishes no no-train / ZDR commitment for the gateway, so it takes
    /// the conservative tier rather than an unearned badge.
    #[test]
    fn cline_defaults_to_the_conservative_privacy_tier() {
        assert_eq!(builtin_privacy("cline"), Privacy::Standard);
        let mut ov = std::collections::HashMap::new();
        ov.insert("cline".to_string(), "zdr".to_string());
        assert_eq!(effective_privacy(&ov, "cline"), Privacy::Zdr);
    }

    #[test]
    fn opencode_is_named_without_the_zen_suffix() {
        let p = by_id("opencode").expect("opencode");
        assert_eq!(p.name, "OpenCode");
        // Only the display name changed — routing must be untouched.
        assert_eq!(p.base_url, "https://opencode.ai/zen/v1");
        assert_eq!(p.env_key, "OPENCODE_API_KEY");
        assert_eq!(p.default_model, "claude-sonnet-5");
    }

    /// A default model that the gateway does not serve strands every new
    /// OpenCode session on a 404, and `plan_targets` seeds failover from the
    /// same field — so it must be an id the Zen catalog actually lists.
    #[test]
    fn opencode_default_model_is_a_current_zen_id() {
        let p = by_id("opencode").expect("opencode");
        // Ids observed in `GET https://opencode.ai/zen/v1/models`.
        const ZEN_CLAUDE: &[&str] = &[
            "claude-fable-5",
            "claude-opus-4-8",
            "claude-sonnet-5",
            "claude-sonnet-4-5",
            "claude-haiku-4-5",
        ];
        assert!(
            ZEN_CLAUDE.contains(&p.default_model),
            "{} is not a current Zen id",
            p.default_model
        );
    }

    #[test]
    fn opencode_go_routing_splits_zen_and_go() {
        // Bare Go-exclusive families go to Go
        for id in [
            "kimi-k3",
            "kimi-k2.7-code",
            "kimi-k2.6",
            "glm-5.2",
            "glm-5.1",
            "qwen3.7-max",
            "qwen3.7-plus",
            "qwen3.6-plus",
            "deepseek-v4-pro",
            "deepseek-v4-flash",
            "mimo-v2.5",
            "mimo-v2.5-pro",
            "minimax-m3",
            "minimax-m2.7",
        ] {
            assert!(
                is_opencode_go_model(id),
                "{id} should be detected as Go model"
            );
            let (bare, base) = normalize_opencode_selection(id);
            assert_eq!(bare, id);
            assert_eq!(base, OPENCODE_GO_BASE_URL, "{id} must route to Go");
        }
        // Zen-only stays on Zen
        for id in ["claude-sonnet-5", "claude-opus-4-8", "gpt-5.5"] {
            assert!(!is_opencode_go_model(id));
            let (_, base) = normalize_opencode_selection(id);
            assert_eq!(base, OPENCODE_ZEN_BASE_URL);
        }
        // Overlap grok-4.5 stays on Zen unless explicitly prefixed
        assert!(!is_opencode_go_model("grok-4.5"));
        assert_eq!(
            normalize_opencode_selection("grok-4.5").1,
            OPENCODE_ZEN_BASE_URL
        );
        assert!(is_opencode_go_model("opencode-go/grok-4.5"));
        let (bare, base) = normalize_opencode_selection("opencode-go/grok-4.5");
        assert_eq!(bare, "grok-4.5");
        assert_eq!(base, OPENCODE_GO_BASE_URL);
        // Prefix handling is case-insensitive and strips to bare
        let (bare, base) = normalize_opencode_selection("opencode-go/kimi-k3");
        assert_eq!(bare, "kimi-k3");
        assert_eq!(base, OPENCODE_GO_BASE_URL);
    }

    #[test]
    fn opencode_free_models_never_route_to_go() {
        for id in [
            "big-pickle",
            "ox-alpha-free",
            "opencode-go/ox-alpha-free",
            "opencode/big-pickle",
            "x-preview-f-free",
            "mimo-v2.5-free",
            "deepseek-v4-flash-free",
            "hy3-free",
            "nemotron-3-ultra-free",
            "laguna-s-2.1-free",
        ] {
            assert!(
                is_opencode_free_model(id),
                "{id} should be detected as a free model"
            );
            assert!(
                !is_opencode_go_model(id),
                "{id} must not be treated as a metered Go model"
            );
            let (_, base) = normalize_opencode_selection(id);
            assert_eq!(base, OPENCODE_ZEN_BASE_URL, "{id} must route to Zen");
        }
        let (bare, base) = normalize_opencode_selection("ox-alpha-free");
        assert_eq!(bare, "x-preview-f-free");
        assert_eq!(base, OPENCODE_ZEN_BASE_URL);
        let (bare, base) = normalize_opencode_selection("opencode-go/ox-alpha-free");
        assert_eq!(bare, "x-preview-f-free");
        assert_eq!(base, OPENCODE_ZEN_BASE_URL);
        // Paid cousins still go to Go.
        assert!(is_opencode_go_model("mimo-v2.5"));
        assert!(is_opencode_go_model("deepseek-v4-flash"));
        assert_eq!(
            opencode_request_route("ox-alpha-free", OPENCODE_GO_BASE_URL).1,
            OPENCODE_ZEN_BASE_URL
        );
        assert_eq!(
            opencode_request_route("kimi-k3", OPENCODE_ZEN_BASE_URL).1,
            OPENCODE_GO_BASE_URL
        );
        // Overlapping grok stays on an already-selected Go base.
        assert_eq!(
            opencode_request_route("grok-4.5", OPENCODE_GO_BASE_URL).1,
            OPENCODE_GO_BASE_URL
        );
    }

    /// A proxy/mirror base replaces the Zen/Go host split entirely - the
    /// forced vendor hosts would route the key past the configured endpoint.
    #[test]
    fn opencode_request_route_keeps_a_custom_base() {
        for model in ["kimi-k3", "claude-sonnet-5", "ox-alpha-free", "gpt-5.6"] {
            assert_eq!(
                opencode_request_route(model, "http://127.0.0.1:8787/v1/").1,
                "http://127.0.0.1:8787/v1",
                "{model} must not escape a custom base"
            );
        }
    }

    #[test]
    fn opencode_alias_labels_the_zen_wire_id_with_its_go_name() {
        // The picker lists the free model under its Zen wire id only; both
        // that id and the retired Go alias must surface the friendly name.
        assert_eq!(
            opencode_model_alias("x-preview-f-free"),
            Some("Ox Alpha Free")
        );
        assert_eq!(opencode_model_alias("ox-alpha-free"), Some("Ox Alpha Free"));
        assert_eq!(
            opencode_model_alias("opencode-go/ox-alpha-free"),
            Some("Ox Alpha Free")
        );
        assert_eq!(opencode_model_alias("kimi-k3"), None);
        assert_eq!(opencode_model_alias(""), None);
    }

    /// Every id nur can put on the wire for xAI must be one `api.x.ai` still
    /// serves — the Grok 4 line is gone, and both the key path (`default_model`)
    /// and the OAuth path pinned it independently, so they must agree.
    #[test]
    fn xai_default_model_is_current_and_shared_by_both_auth_paths() {
        let p = by_id("xai").expect("xai");
        assert_eq!(p.default_model, XAI_DEFAULT_MODEL);
        assert_eq!(XAI_DEFAULT_MODEL, "grok-4.7");
        assert_eq!(
            normalize_xai_model_id(p.default_model),
            p.default_model,
            "the default must survive its own normaliser"
        );
    }

    #[test]
    fn retired_grok_ids_are_rewritten_to_the_current_flagship() {
        for id in [
            "grok-4",
            "grok-4-latest",
            "grok-4-0709",
            "grok-4-fast",
            "grok-4-fast-reasoning",
            "grok-3",
            "grok-3-mini",
            "grok-2",
            "grok-beta",
            "grok-code-fast-1",
            "grok",
            "",
            "  grok-4  ",
        ] {
            assert_eq!(
                normalize_xai_model_id(id),
                XAI_DEFAULT_MODEL,
                "{id:?} should have been rewritten"
            );
        }
    }

    /// The normaliser must not touch ids the API still serves — a prefix match
    /// on `grok-4` would eat `grok-4.5` and `grok-4.20-*` and break every one.
    #[test]
    fn current_grok_ids_pass_through_untouched() {
        for id in [
            "grok-4.5",
            "grok-4.3",
            "grok-4.20-0309-reasoning",
            "grok-4.20-0309-non-reasoning",
            "grok-4.20-multi-agent-0309",
            "grok-build-0.1",
            "grok-imagine-image",
            "grok-imagine-video-1.5",
        ] {
            assert_eq!(normalize_xai_model_id(id), id, "{id} must pass through");
        }
    }

    /// A default that its own normaliser would rewrite means the two disagree
    /// about what is current — one of them is wrong, and users get whichever
    /// path they happen to hit.
    #[test]
    fn no_default_model_is_itself_a_retired_id() {
        for p in PROVIDERS {
            assert_eq!(
                normalize_model_for(p.id, p.default_model),
                p.default_model,
                "{}'s default is on its own retired list",
                p.id
            );
        }
    }

    #[test]
    fn retired_gemini_ids_are_rewritten_but_current_ones_survive() {
        for id in [
            "gemini-3-pro",
            "gemini-3-pro-preview",
            "gemini-2.5-pro",
            "gemini-1.5-pro",
            "gemini-pro",
        ] {
            assert_eq!(normalize_google_model_id(id), GOOGLE_DEFAULT_MODEL, "{id}");
        }
        // A prefix match on `gemini-3-pro` would eat the image model; a prefix
        // match on `gemini-3` would eat the entire current flash line.
        for id in [
            "gemini-3-pro-image",
            "gemini-3.6-flash",
            "gemini-3.5-flash",
            "gemini-3.5-flash-lite",
            "gemini-3.1-pro-preview",
            "gemini-3-flash-preview",
        ] {
            assert_eq!(normalize_google_model_id(id), id, "{id} must pass through");
        }
    }

    #[test]
    fn antigravity_model_ids_strip_models_prefix_and_rewrite_preview() {
        // agy acp names the model bare; the tier the old Cloud Code ids
        // carried is the effort setting now.
        assert_eq!(
            normalize_antigravity_model_id("models/gemini-4-hydrogen-low"),
            "gemini-4-hydrogen"
        );
        assert_eq!(
            normalize_antigravity_model_id("gemini-3.8-flash-medium"),
            ANTIGRAVITY_DEFAULT_MODEL
        );
        // A Gemini 4 id agy may add later passes through untouched.
        assert_eq!(
            normalize_antigravity_model_id("gemini-4-neon"),
            "gemini-4-neon"
        );
        assert_eq!(
            normalize_antigravity_model_id("claude-sonnet-4-6"),
            "claude-sonnet-4-6"
        );
        // Withdrawn from Cloud Code, and the bare generativelanguage id it
        // never served: both 404 there, so both land on the default.
        assert_eq!(
            normalize_antigravity_model_id("gemini-2.5-flash"),
            ANTIGRAVITY_DEFAULT_MODEL
        );
        assert_eq!(
            normalize_antigravity_model_id("gemini-3.8-flash"),
            ANTIGRAVITY_DEFAULT_MODEL
        );
        assert_eq!(
            normalize_antigravity_model_id("models/gemini-3.1-pro-preview"),
            ANTIGRAVITY_DEFAULT_MODEL
        );
        assert_eq!(
            normalize_antigravity_model_id("gemini-3.1-pro-preview"),
            ANTIGRAVITY_DEFAULT_MODEL
        );
        assert_eq!(
            normalize_antigravity_model_id(""),
            ANTIGRAVITY_DEFAULT_MODEL
        );
        assert_eq!(
            normalize_antigravity_model_id("models/"),
            ANTIGRAVITY_DEFAULT_MODEL
        );
    }

    #[test]
    fn retired_deepseek_aliases_are_rewritten() {
        for id in ["deepseek-chat", "deepseek-reasoner", "deepseek-coder"] {
            assert_eq!(normalize_deepseek_model_id(id), DEEPSEEK_DEFAULT_MODEL);
        }
        for id in ["deepseek-v4-flash", "deepseek-v4-pro"] {
            assert_eq!(normalize_deepseek_model_id(id), id);
        }
    }

    #[test]
    fn retired_meta_llama_stock_ids_are_rewritten() {
        assert_eq!(
            normalize_meta_model_id("Llama-4-Maverick-17B-128E-Instruct-FP8"),
            META_DEFAULT_MODEL
        );
        assert_eq!(normalize_meta_model_id("muse-spark-1.1"), "muse-spark-1.1");
        assert_eq!(normalize_meta_model_id("muse-spark-1.2"), "muse-spark-1.2");
        assert_eq!(
            normalize_meta_model_id(META_DEFAULT_MODEL),
            META_DEFAULT_MODEL
        );
        assert_eq!(resolve_provider_alias("muse").map(|p| p.id), Some("meta"));
        assert_eq!(resolve_provider_alias("zcode").map(|p| p.id), Some("zhipu"));
    }

    #[test]
    fn retired_inception_ids_are_rewritten() {
        assert_eq!(
            normalize_inception_model_id("mercury-coder"),
            INCEPTION_DEFAULT_MODEL
        );
        assert_eq!(normalize_inception_model_id("mercury-2"), "mercury-2");
    }

    /// The dispatch must be inert for providers with no confirmed retirement —
    /// rewriting a working id is strictly worse than leaving a stale one.
    #[test]
    fn normalize_model_for_is_a_passthrough_for_unlisted_providers() {
        for (provider, model) in [
            ("openai", "gpt-5.5"),
            ("anthropic", "claude-sonnet-4"),
            ("opencode", "grok-4"),
            ("ollama", "local-model"),
            ("", "anything"),
        ] {
            assert_eq!(
                normalize_model_for(provider, model),
                model,
                "{provider} must not be rewritten"
            );
        }
    }

    #[test]
    fn browser_auth_providers_present() {
        for id in oauth_browser_provider_ids() {
            let p = by_id(id).unwrap_or_else(|| panic!("missing {id}"));
            assert!(p.browser_auth, "{id} should offer browser auth");
        }
    }

    #[test]
    fn xai_grok_cli_version_meets_proxy_floor() {
        // Floor is 0.1.202; default / installed version must not be empty.
        let v = xai_grok_cli_version();
        assert!(!v.is_empty(), "empty version would become '(none)' → 426");
        assert!(
            v.chars().any(|c| c.is_ascii_digit()),
            "version should look like a CLI release: {v}"
        );
        // The xAI proxy rejects CLI versions below the floor.
        assert!(!version_at_least("0.1.99", XAI_GROK_CLI_MIN_VERSION));
        assert!(version_at_least("0.2.0", XAI_GROK_CLI_MIN_VERSION));
        assert!(
            version_at_least(XAI_GROK_CLI_DEFAULT_VERSION, XAI_GROK_CLI_MIN_VERSION),
            "default {XAI_GROK_CLI_DEFAULT_VERSION} is below the proxy floor {XAI_GROK_CLI_MIN_VERSION}"
        );
    }

    #[test]
    fn openai_supports_chatgpt_oauth_on_responses_api() {
        let p = by_id("openai").expect("openai");
        assert!(p.browser_auth);
        assert_eq!(p.style, ApiStyle::Responses);
        assert!(OPENAI_OAUTH_BASE_URL.ends_with("/backend-api/codex"));
    }

    #[test]
    fn kimi_code_supports_key_and_oauth_on_managed_chat_api() {
        let p = by_id("kimi").expect("kimi");
        assert!(p.browser_auth);
        assert_eq!(p.env_key, "KIMI_API_KEY");
        assert_eq!(p.base_url, KIMI_CODE_BASE_URL);
        assert_eq!(p.default_model, "kimi-for-coding");
        assert_eq!(p.style, ApiStyle::ChatCompletions);

        let moonshot = by_id("moonshot").expect("moonshot");
        assert_eq!(moonshot.base_url, "https://api.moonshot.ai/v1");
        assert!(!moonshot.browser_auth);
    }

    #[test]
    fn oauth_tokens_route_only_to_their_fixed_first_party_backends() {
        assert_eq!(oauth_base_url("openai"), Some(OPENAI_OAUTH_BASE_URL));
        assert_eq!(oauth_base_url("xai"), Some(XAI_OAUTH_BASE_URL));
        assert_eq!(oauth_base_url("kimi"), Some(KIMI_CODE_BASE_URL));
        assert_eq!(oauth_base_url("zhipu"), Some(ZHIPU_CODING_BASE_URL));
        assert_eq!(oauth_base_url("meta"), None);
        assert_eq!(oauth_base_url("deepseek"), None);
        assert_eq!(oauth_base_url("anthropic"), None);
    }

    #[test]
    fn every_browser_auth_flag_is_in_oauth_id_list() {
        let listed: std::collections::HashSet<&str> =
            oauth_browser_provider_ids().iter().copied().collect();
        for p in PROVIDERS {
            if p.browser_auth {
                assert!(
                    listed.contains(p.id),
                    "provider '{}' has browser_auth but is missing from oauth_browser_provider_ids()",
                    p.id
                );
            } else {
                assert!(
                    !listed.contains(p.id),
                    "provider '{}' is in oauth_browser_provider_ids() but browser_auth=false",
                    p.id
                );
            }
        }
    }

    #[test]
    fn cursor_default_endpoint_is_agent_rpc_not_openai_compat() {
        let p = by_id("cursor").expect("cursor");
        assert!(cursor_endpoint_is_agent_rpc(p.base_url));
        assert!(cursor_endpoint_is_agent_rpc("https://api2.cursor.sh/"));
        assert!(!cursor_endpoint_is_agent_rpc("http://127.0.0.1:32124/v1"));
        assert!(
            p.note.contains("CLI") || p.note.contains("cursor-agent"),
            "catalog note should advertise CLI chat via cursor-agent"
        );
        assert!(!p.key_optional);
        assert!(p.browser_auth);
    }

    #[test]
    fn advertised_browser_auth_is_the_exact_supported_set() {
        assert_eq!(
            oauth_browser_provider_ids(),
            &[
                "openai",
                "xai",
                "kimi",
                "anthropic",
                "google",
                "antigravity",
                "azure",
                "github-models",
                "github-copilot",
                "cursor",
                "factory",
                "opencode",
                "meta",
                "deepseek",
                "zhipu",
                "nous",
                "commandcode",
                "cline",
            ]
        );
        assert!(!by_id("huggingface").unwrap().browser_auth);
        assert!(!by_id("bedrock").unwrap().browser_auth);
    }

    #[test]
    fn audited_provider_nomenclature_and_routes_stay_canonical() {
        let expected = [
            ("bedrock", "Amazon Bedrock"),
            ("fireworks", "Fireworks AI"),
            ("nebius", "Nebius Token Factory"),
            ("novita", "NovitaAI"),
            ("moonshot", "Moonshot AI"),
            ("zhipu", "Z.AI"),
            ("chutes", "Chutes"),
            ("opencode", "OpenCode"),
        ];
        for (id, name) in expected {
            assert_eq!(by_id(id).map(|p| p.name), Some(name), "provider {id}");
        }

        for retired in [
            "anyscale",
            "kluster",
            "lepton",
            "octoai",
            "omniroute",
            "targon",
            "unify",
        ] {
            assert!(by_id(retired).is_none(), "retired provider {retired}");
        }
    }

    #[test]
    fn anthropic_uses_messages_api_not_chat_completions() {
        let p = by_id("anthropic").expect("anthropic");
        assert_eq!(
            p.style,
            ApiStyle::AnthropicMessages,
            "Anthropic must use Messages API — Chat Completions on api.anthropic.com is invalid"
        );
        assert!(p.base_url.contains("api.anthropic.com"));
        assert!(!p.default_model.is_empty());
    }

    #[test]
    fn oauth_browser_providers_have_nonempty_defaults() {
        for id in oauth_browser_provider_ids() {
            let p = by_id(id).unwrap();
            assert!(!p.base_url.is_empty(), "{id} base_url empty");
            assert!(!p.default_model.is_empty(), "{id} default_model empty");
            assert!(!p.env_key.is_empty(), "{id} env_key empty");
        }
    }
}
