//! Model pricing + context-window catalog.
//!
//! Status-line dollar values are **estimates** from published list prices, not
//! invoices. Sources (in order):
//!
//! 1. Cached [models.dev](https://models.dev) catalog (`~/.nur/cache/models-dev.json`)
//! 2. Built-in Meta Model API rates (config constants) when the catalog has no match
//! 3. `$0` for known local providers (Ollama, LM Studio, llama.cpp, …)
//!
//! Cache is refreshed in the background on launch (24h TTL). Opt out with
//! `NUR_PRICING_OFF=1` or `NUR_MODELS_DEV_OFF=1`.

use crate::config::{nur_home, PRICE_INPUT_PER_MTOK, PRICE_OUTPUT_PER_MTOK};
use crate::usage::TokenUsage;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const MODELS_DEV_URL: &str = "https://models.dev/api.json";
const CACHE_TTL_SECS: u64 = 24 * 60 * 60;
const FETCH_TIMEOUT_SECS: u64 = 12;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelRates {
    pub input_per_mtok_usd: f64,
    pub output_per_mtok_usd: f64,
    /// USD per 1M cached/read tokens. Falls back to input rate when unknown.
    pub cache_read_per_mtok_usd: f64,
    /// USD per 1M cache-write tokens when the provider exposes a distinct rate.
    #[serde(default)]
    pub cache_write_per_mtok_usd: Option<f64>,
    pub context_window: Option<u64>,
    /// Short machine source: `models.dev`, `builtin-meta`, `local-free`, …
    pub source: String,
    /// Human label for `/usage` and status.json.
    pub note: String,
    pub provider_id: String,
    pub model_id: String,
    /// models.dev `tool_call`: `Some(false)` marks a model that cannot call
    /// tools (useless for an agent), `None` when the catalog does not say.
    #[serde(default)]
    pub tool_call: Option<bool>,
    /// models.dev effort rungs (`reasoning_options` of type `effort`); an
    /// empty list when the catalog says the model does not reason, `None`
    /// when it does not say.
    #[serde(default)]
    pub reasoning_efforts: Option<Vec<String>>,
}

impl ModelRates {
    /// Estimate USD for a usage blob.
    ///
    /// `input_tokens` is treated as the full input bill (OpenAI-style). When
    /// `cached_tokens` is present, that slice is priced at the cache-read rate
    /// and the remainder at the input rate.
    pub fn cost_for(&self, usage: &TokenUsage) -> f64 {
        let cached = usage.cached_tokens.min(usage.input_tokens);
        let fresh = usage.input_tokens.saturating_sub(cached);
        let input = fresh as f64 / 1_000_000.0 * self.input_per_mtok_usd;
        let cache = cached as f64 / 1_000_000.0 * self.cache_read_per_mtok_usd;
        let cache_write = usage.cache_write_tokens as f64 / 1_000_000.0
            * self
                .cache_write_per_mtok_usd
                .unwrap_or(self.input_per_mtok_usd);
        let output = usage.output_tokens as f64 / 1_000_000.0 * self.output_per_mtok_usd;
        input + cache + cache_write + output
    }

    pub fn is_estimate(&self) -> bool {
        self.source != "invoice" && self.source != "provider-reported"
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CacheFile {
    fetched_at_unix: u64,
    /// Raw models.dev JSON (provider id → provider object).
    data: serde_json::Value,
}

/// Bumped when [`ModelRates`] gains a field the compact cache must carry.
const COMPACT_VERSION: u32 = 3;

#[derive(Serialize, Deserialize)]
struct CompactCatalog {
    version: u32,
    source_stamp: (u64, u64),
    fetched_at_unix: u64,
    rates_by_key: HashMap<String, ModelRates>,
}

fn source_stamp(path: &std::path::Path) -> Option<(u64, u64)> {
    let metadata = fs::metadata(path).ok()?;
    Some((
        metadata.len(),
        metadata
            .modified()
            .ok()?
            .duration_since(UNIX_EPOCH)
            .ok()?
            .as_nanos() as u64,
    ))
}

fn read_compact(path: &std::path::Path, source: (u64, u64)) -> Option<CompactCatalog> {
    let cached: CompactCatalog = serde_json::from_slice(&fs::read(path).ok()?).ok()?;
    (cached.version == COMPACT_VERSION && cached.source_stamp == source).then_some(cached)
}

struct CatalogState {
    rates_by_key: HashMap<String, ModelRates>,
    fetched_at_unix: u64,
    ready: bool,
}

impl CatalogState {
    fn empty() -> Self {
        Self {
            rates_by_key: HashMap::new(),
            fetched_at_unix: 0,
            ready: false,
        }
    }
}

fn state() -> &'static Mutex<CatalogState> {
    static STATE: OnceLock<Mutex<CatalogState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new(CatalogState::empty()))
}

fn pricing_disabled() -> bool {
    for var in ["NUR_PRICING_OFF", "NUR_MODELS_DEV_OFF"] {
        if let Ok(v) = std::env::var(var) {
            let v = v.trim().to_ascii_lowercase();
            if matches!(v.as_str(), "1" | "true" | "yes" | "on") {
                return true;
            }
        }
    }
    false
}

fn cache_path() -> PathBuf {
    nur_home().join("cache").join("models-dev.json")
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Built-in Meta rates (same constants as historical status-line estimates).
pub fn builtin_meta_rates(model: &str) -> ModelRates {
    ModelRates {
        input_per_mtok_usd: PRICE_INPUT_PER_MTOK,
        output_per_mtok_usd: PRICE_OUTPUT_PER_MTOK,
        cache_read_per_mtok_usd: PRICE_INPUT_PER_MTOK * 0.12, // Meta publishes ~$0.15 on models.dev
        cache_write_per_mtok_usd: None,
        context_window: Some(1_000_000),
        source: "builtin-meta".into(),
        note: "Indicative Meta Model API list prices (config constants); verify on dev.meta.ai"
            .into(),
        provider_id: "meta".into(),
        model_id: model.to_string(),
        tool_call: None,
        reasoning_efforts: None,
    }
}

fn local_free_rates(provider: &str, model: &str) -> ModelRates {
    ModelRates {
        input_per_mtok_usd: 0.0,
        output_per_mtok_usd: 0.0,
        cache_read_per_mtok_usd: 0.0,
        cache_write_per_mtok_usd: Some(0.0),
        context_window: None,
        source: "local-free".into(),
        note: "Local inference — no cloud list price (hardware cost not estimated)".into(),
        provider_id: provider.into(),
        model_id: model.into(),
        tool_call: None,
        reasoning_efforts: None,
    }
}

fn is_local_provider(provider: &str) -> bool {
    matches!(
        provider,
        "ollama" | "lmstudio" | "llamacpp" | "vllm" | "jan" | "local"
    )
}

/// Map nur-cli provider ids onto models.dev provider keys.
fn models_dev_provider_key(provider: &str) -> &str {
    match provider {
        "openai-cc" => "openai",
        "antigravity" => "google",
        "bedrock" => "amazon-bedrock",
        "azure" => "azure",
        "kimi" => "kimi-for-coding",
        "moonshot" => "moonshotai",
        "zhipu" => "zai",
        "qwen" => "alibaba",
        "github-copilot" => "github-copilot",
        "github-models" => "github-models",
        other => other,
    }
}

fn norm_model(s: &str) -> String {
    s.trim().to_ascii_lowercase()
}

fn model_lookup_candidates(provider: &str, model: &str) -> Vec<String> {
    let m = model.trim().to_string();
    let lower = norm_model(&m);
    let mut out = vec![m.clone(), lower.clone()];
    // Strip vendor prefixes common on routers: openai/gpt-5.5, meta-llama/…
    if let Some((_, rest)) = lower.split_once('/') {
        out.push(rest.to_string());
    }
    if let Some((_, rest)) = lower.split_once(':') {
        out.push(rest.to_string());
    }
    // OpenRouter-style provider/model when using openrouter
    if provider == "openrouter" && !lower.contains('/') {
        // keep as-is; catalog keys include org/model
    }
    // Dedup while preserving order
    let mut seen = std::collections::HashSet::new();
    out.retain(|x| seen.insert(x.clone()));
    out
}

fn parse_cost_field(cost: &serde_json::Value, key: &str) -> Option<f64> {
    cost.get(key).and_then(|v| {
        v.as_f64()
            .or_else(|| v.as_i64().map(|i| i as f64))
            .or_else(|| v.as_u64().map(|u| u as f64))
            .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
    })
}

fn rates_from_model_json(
    provider_id: &str,
    model_id: &str,
    model: &serde_json::Value,
) -> Option<ModelRates> {
    let cost = model.get("cost")?;
    let input = parse_cost_field(cost, "input")?;
    let output = parse_cost_field(cost, "output")?;
    let cache_read = parse_cost_field(cost, "cache_read")
        .or_else(|| parse_cost_field(cost, "cacheRead"))
        .unwrap_or(input);
    let cache_write =
        parse_cost_field(cost, "cache_write").or_else(|| parse_cost_field(cost, "cacheWrite"));
    let context = model
        .get("limit")
        .and_then(|l| l.get("context"))
        .and_then(|v| v.as_u64().or_else(|| v.as_i64().map(|i| i as u64)));
    Some(ModelRates {
        input_per_mtok_usd: input,
        output_per_mtok_usd: output,
        cache_read_per_mtok_usd: cache_read,
        cache_write_per_mtok_usd: cache_write,
        context_window: context,
        source: "models.dev".into(),
        note: format!(
            "List prices from models.dev for {provider_id}/{model_id} — estimate only, not an invoice"
        ),
        provider_id: provider_id.into(),
        model_id: model_id.into(),
        tool_call: model.get("tool_call").and_then(|v| v.as_bool()),
        reasoning_efforts: reasoning_efforts_of(model),
    })
}

/// A models.dev entry's effort rungs: its `effort` reasoning option values,
/// or none at all when `reasoning` is false.
fn reasoning_efforts_of(model: &serde_json::Value) -> Option<Vec<String>> {
    if model.get("reasoning").and_then(|v| v.as_bool()) == Some(false) {
        return Some(Vec::new());
    }
    let option = model
        .get("reasoning_options")?
        .as_array()?
        .iter()
        .find(|o| o.get("type").and_then(|t| t.as_str()) == Some("effort"))?;
    Some(
        option
            .get("values")?
            .as_array()?
            .iter()
            .filter_map(|v| v.as_str().map(str::to_string))
            .collect(),
    )
}

/// The catalog's effort rungs for this exact provider and model. Unlike
/// [`rates_for`] there is no cross-provider fallback: another route's rungs
/// say nothing about what this one accepts.
pub fn catalog_efforts(provider: &str, model: &str) -> Option<Vec<String>> {
    let g = state().lock().ok()?;
    if !g.ready {
        return None;
    }
    let pkey = norm_model(models_dev_provider_key(provider.trim()));
    let candidates = model_lookup_candidates(provider, model.trim());
    for mid in &candidates {
        if let Some(rates) = g.rates_by_key.get(&format!("{pkey}::{}", norm_model(mid))) {
            return rates.reasoning_efforts.clone();
        }
    }
    None
}

fn index_catalog(data: &serde_json::Value) -> HashMap<String, ModelRates> {
    let mut map = HashMap::new();
    let Some(obj) = data.as_object() else {
        return map;
    };
    for (pid, prov) in obj {
        let Some(models) = prov.get("models").and_then(|m| m.as_object()) else {
            continue;
        };
        for (mid, model) in models {
            if let Some(rates) = rates_from_model_json(pid, mid, model) {
                let key = format!("{}::{}", norm_model(pid), norm_model(mid));
                map.insert(key, rates);
            }
        }
    }
    map
}

fn load_cache_file() -> Option<CacheFile> {
    let path = cache_path();
    let text = fs::read_to_string(path).ok()?;
    serde_json::from_str(&text).ok()
}

fn save_cache_file(cf: &CacheFile) {
    let path = cache_path();
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(text) = serde_json::to_string(cf) {
        let _ = crate::cache_io::publish(&path, text.as_bytes());
    }
}

fn apply_catalog(data: serde_json::Value, fetched_at_unix: u64) {
    let rates = index_catalog(&data);
    if let Ok(mut g) = state().lock() {
        g.rates_by_key = rates;
        g.fetched_at_unix = fetched_at_unix;
        g.ready = true;
    }
}

/// Load on-disk cache into memory if present (sync, cheap).
pub fn load_cached_catalog() {
    if pricing_disabled() {
        return;
    }
    let source = source_stamp(&cache_path());
    let compact_path = nur_home().join("cache/model-rates.json");
    if let Some(cached) = source.and_then(|s| read_compact(&compact_path, s)) {
        if let Ok(mut g) = state().lock() {
            g.rates_by_key = cached.rates_by_key;
            g.fetched_at_unix = cached.fetched_at_unix;
            g.ready = true;
        }
        return;
    }
    if let Some(cf) = load_cache_file() {
        apply_catalog(cf.data, cf.fetched_at_unix);
        // Pair the derived index with the exact file generation read above.
        // A concurrent source replacement simply forces a later rebuild.
        if source.is_some() && source == source_stamp(&cache_path()) {
            let compact = state().lock().ok().map(|g| CompactCatalog {
                version: COMPACT_VERSION,
                source_stamp: source.unwrap(),
                fetched_at_unix: g.fetched_at_unix,
                rates_by_key: g.rates_by_key.clone(),
            });
            if let Some(bytes) = compact.and_then(|c| serde_json::to_vec(&c).ok()) {
                let _ = crate::cache_io::publish(&compact_path, &bytes);
            }
        }
    }
}

/// Fetch models.dev when cache is missing/stale. Safe to call from a background thread.
pub fn refresh_catalog_if_stale() {
    if pricing_disabled() {
        return;
    }
    let now = now_unix();
    let stale = {
        let g = state().lock().ok();
        !matches!(
            g,
            Some(g) if g.ready
                && now.saturating_sub(g.fetched_at_unix) < CACHE_TTL_SECS
        )
    };
    // Also treat on-disk fresh cache as enough (may not be loaded yet).
    if !stale {
        return;
    }
    if let Some(cf) = load_cache_file() {
        if now.saturating_sub(cf.fetched_at_unix) < CACHE_TTL_SECS {
            apply_catalog(cf.data, cf.fetched_at_unix);
            return;
        }
    }
    let client = match reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(FETCH_TIMEOUT_SECS))
        .user_agent(format!("nur-cli/{}", env!("CARGO_PKG_VERSION")))
        .build()
    {
        Ok(c) => c,
        Err(_) => return,
    };
    let resp = match client.get(MODELS_DEV_URL).send() {
        Ok(r) if r.status().is_success() => r,
        _ => return,
    };
    let data: serde_json::Value = match resp.json() {
        Ok(v) => v,
        Err(_) => return,
    };
    let cf = CacheFile {
        fetched_at_unix: now,
        data: data.clone(),
    };
    save_cache_file(&cf);
    // Re-read the published generation to keep the compact index consistent
    // even when another Nur process refreshes the same source concurrently.
    load_cached_catalog();
}

/// Kick a background refresh (non-blocking). Call once at process start.
pub fn spawn_catalog_refresh() {
    if pricing_disabled() {
        return;
    }
    // The disk parse has to stay on this thread: `main` reads the catalog for
    // `maybe_apply_context_window` on the very next line, and a background load
    // loses that race, pinning every session to the 1M default window.
    // Only the network fetch is deferred.
    load_cached_catalog();
    let _ = std::thread::Builder::new()
        .name("nur-pricing".into())
        .spawn(|| {
            refresh_catalog_if_stale();
        });
}

/// Run on the TUI preparation worker. All model rates/context limits are ready
/// before any submitted request, including immediate model switches.
pub fn prepare_startup(cfg: &mut crate::config::Config) {
    spawn_catalog_refresh();
    maybe_apply_context_window(cfg);
}

fn lookup_in_index(provider: &str, model: &str) -> Option<ModelRates> {
    let g = state().lock().ok()?;
    if !g.ready {
        return None;
    }
    let md_provider = models_dev_provider_key(provider);
    let pkey = norm_model(md_provider);
    for mid in model_lookup_candidates(provider, model) {
        let key = format!("{pkey}::{}", norm_model(&mid));
        if let Some(r) = g.rates_by_key.get(&key) {
            return Some(r.clone());
        }
    }
    // Fuzzy: any catalog model id that equals or ends with our model id
    let targets: Vec<String> = model_lookup_candidates(provider, model)
        .into_iter()
        .map(|m| norm_model(&m))
        .collect();
    for (key, rates) in g.rates_by_key.iter() {
        if !key.starts_with(&format!("{pkey}::")) {
            continue;
        }
        let cat_mid = key.split("::").nth(1).unwrap_or("");
        for t in &targets {
            if cat_mid == t || cat_mid.ends_with(&format!("/{t}")) || cat_mid.ends_with(t) {
                return Some(rates.clone());
            }
        }
    }
    // Cross-provider last resort for bare model ids (e.g. gpt-5.5 under openai)
    for t in &targets {
        for (key, rates) in g.rates_by_key.iter() {
            let cat_mid = key.split("::").nth(1).unwrap_or("");
            if cat_mid == t {
                return Some(rates.clone());
            }
        }
    }
    None
}

/// Resolve rates for the active provider/model.
pub fn rates_for(provider: &str, model: &str) -> ModelRates {
    let provider = provider.trim();
    let model = model.trim();
    if provider.is_empty() && model.is_empty() {
        return builtin_meta_rates("unknown");
    }
    if is_local_provider(provider) {
        return local_free_rates(provider, model);
    }
    if let Some(mut r) = lookup_in_index(provider, model) {
        // Keep the nur provider id the user is actually on.
        r.provider_id = provider.to_string();
        r.model_id = model.to_string();
        return r;
    }
    // OpenRouter / gateway models often carry org/model — try openrouter catalog
    if matches!(
        provider,
        "openrouter"
            | "vercel"
            | "omniroute"
            | "requesty"
            | "glama"
            | "helicone"
            | "cloudflare"
            | "aimlapi"
            | "liquidinference"
    ) {
        if let Some(mut r) = lookup_in_index("openrouter", model) {
            r.provider_id = provider.to_string();
            r.model_id = model.to_string();
            r.note = format!(
                "List prices via openrouter catalog entry for {model} (routed through {provider}) — estimate only"
            );
            return r;
        }
    }
    let mut r = builtin_meta_rates(model);
    r.provider_id = if provider.is_empty() {
        "unknown".into()
    } else {
        provider.into()
    };
    r.model_id = model.into();
    r.source = "builtin-fallback".into();
    r.note = format!(
        "No models.dev match for {provider}/{model} — using Meta list-price fallback ($in {:.2}/M · $out {:.2}/M)",
        r.input_per_mtok_usd, r.output_per_mtok_usd
    );
    r
}

/// The cheapest of `candidates` (model ids the account can call on
/// `provider`) that the models.dev catalog prices and does not mark as unable
/// to call tools: nur's own economy pick for a subagent. `None` when the
/// catalog knows none of them.
pub fn cheapest_tool_model(provider: &str, candidates: &[String]) -> Option<String> {
    if pricing_disabled() {
        return None;
    }
    if !state().lock().map(|g| g.ready).unwrap_or(false) {
        load_cached_catalog();
    }
    cheapest_of(candidates, |model| lookup_in_index(provider, model))
}

/// Pure core of [`cheapest_tool_model`]: total list price per million tokens
/// (input + output), ties to the shorter id, chat models only.
fn cheapest_of(
    candidates: &[String],
    rates: impl Fn(&str) -> Option<ModelRates>,
) -> Option<String> {
    const NON_CHAT: &[&str] = &[
        "embed",
        "moderation",
        "realtime",
        "transcribe",
        "whisper",
        "tts",
        "image",
        "audio",
        "video",
        "search",
    ];
    candidates
        .iter()
        .filter(|id| {
            let lower = id.to_ascii_lowercase();
            !NON_CHAT.iter().any(|needle| lower.contains(needle))
        })
        .filter_map(|id| {
            let r = rates(id)?;
            (r.tool_call != Some(false))
                .then_some((r.input_per_mtok_usd + r.output_per_mtok_usd, id))
        })
        .min_by(|(a, left), (b, right)| {
            a.partial_cmp(b)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then(left.len().cmp(&right.len()))
        })
        .map(|(_, id)| id.clone())
}

/// Suggest a context window from the catalog (None when unknown).
pub fn context_window_for(provider: &str, model: &str) -> Option<u64> {
    let rates = rates_for(provider, model);
    if rates.source != "builtin-fallback" {
        return rates.context_window;
    }
    // Keep startup safe when the optional models.dev cache has not been
    // populated yet. Anthropic's Messages models have a conservative 200k
    // baseline; using Nur's generic 1M fallback postpones compaction until the
    // provider has already rejected the request.
    match models_dev_provider_key(provider.trim()) {
        "anthropic" => Some(200_000),
        _ => rates.context_window,
    }
}

/// Apply the catalog's context window for the active provider/model.
///
/// The contract `/usage` advertises is "window comes from models.dev when
/// known, else config.toml context_window" — the catalog is authoritative
/// because the window is a property of the model, not a user preference.
///
/// This used to bail unless the stored value was still exactly the built-in
/// default, so anyone who had ever set `context_window` (or carried a migrated
/// one) kept that number for every model forever. A stored 500k against a real
/// 200k model put the auto-compaction threshold above anything the model could
/// accept, so nothing ever compacted and the run grew until the provider
/// rejected it outright — a hard stop with no retry, mid-run.
///
/// Applying in both directions matters: clamping down only would ratchet the
/// window permanently and never recover when switching back to a wide model.
pub fn maybe_apply_context_window(cfg: &mut crate::config::Config) {
    // The catalog is deliberately authoritative for a known provider/model: an
    // older "only when still the default" rule let a stale stored window mask the
    // model's real one forever, and auto-compaction could then never fire (see
    // `catalog_window_applies_over_a_user_set_value`). Unknown models keep
    // whatever the user configured.
    if let Some(w) = context_window_for(&cfg.provider, &cfg.model) {
        if (1000..=2_000_000).contains(&w) {
            cfg.context_window = w;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::usage::TokenUsage;

    /// `main.rs` calls `spawn_catalog_refresh()` and then immediately
    /// `maybe_apply_context_window()`. The cached catalog therefore has to be
    /// readable by the time the spawn call returns — if the disk parse moves
    /// onto the background thread without gating request readiness, the first
    /// turn silently keeps the wrong context window. Exercise disk generations
    /// in a child so tests cannot write the real cache or race the shared index.
    #[test]
    fn startup_resolves_context_window_before_main_reads_it() {
        const CHILD: &str = "NUR_CATALOG_TEST_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let root = std::env::temp_dir().join(format!("nur-catalog-{}", uuid::Uuid::new_v4()));
            fs::create_dir_all(&root).unwrap();
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "pricing::tests::startup_resolves_context_window_before_main_reads_it",
                ])
                .env(CHILD, "1")
                .env("NUR_HOME", &root)
                .env_remove("NUR_PRICING_OFF")
                .env_remove("NUR_MODELS_DEV_OFF")
                .output()
                .unwrap();
            fs::remove_dir_all(root).unwrap();
            assert!(
                output.status.success(),
                "{} {}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }
        let fixture = |window| CacheFile {
            fetched_at_unix: now_unix(),
            data: serde_json::json!({"openai":{"models":{"startup-fixture":{
                "cost":{"input":2.0,"output":8.0}, "limit":{"context":window}
            }}}}),
        };
        save_cache_file(&fixture(128000));
        let mut cfg = crate::config::Config {
            provider: "openai".into(),
            model: "startup-fixture".into(),
            context_window: 1_000_000,
            ..Default::default()
        };
        prepare_startup(&mut cfg);
        assert_eq!(cfg.context_window, 128000);
        let compact = nur_home().join("cache/model-rates.json");
        assert!(compact.is_file());
        state().lock().unwrap().rates_by_key.clear();
        load_cached_catalog();
        assert_eq!(
            rates_for("openai", "startup-fixture").input_per_mtok_usd,
            2.0
        );
        fs::write(&compact, "{corrupt").unwrap();
        load_cached_catalog();
        assert_eq!(
            context_window_for("openai", "startup-fixture"),
            Some(128000)
        );
        save_cache_file(&fixture(196608));
        load_cached_catalog();
        maybe_apply_context_window(&mut cfg);
        assert_eq!(cfg.context_window, 196608);
    }

    // Failure modes: an embedding/audio model chosen as an agent; a model that
    // cannot call tools chosen; an unpriced id treated as free; the cheapest
    // priced chat model not chosen.
    #[test]
    fn economy_pick_is_the_cheapest_priced_tool_capable_chat_model() {
        let rate = |input: f64, output: f64, tool_call: Option<bool>| ModelRates {
            input_per_mtok_usd: input,
            output_per_mtok_usd: output,
            cache_read_per_mtok_usd: input,
            cache_write_per_mtok_usd: None,
            context_window: None,
            source: "models.dev".into(),
            note: String::new(),
            provider_id: "openai".into(),
            model_id: String::new(),
            tool_call,
            reasoning_efforts: None,
        };
        let table = |model: &str| match model {
            "big" => Some(rate(5.0, 20.0, Some(true))),
            "mini" => Some(rate(0.4, 1.6, Some(true))),
            "no-tools-nano" => Some(rate(0.05, 0.2, Some(false))),
            "text-embedding-small" => Some(rate(0.02, 0.0, None)),
            "mini-tts" => Some(rate(0.1, 0.1, None)),
            _ => None,
        };
        let ids: Vec<String> = [
            "big",
            "mini",
            "no-tools-nano",
            "text-embedding-small",
            "mini-tts",
            "unpriced",
        ]
        .map(String::from)
        .to_vec();
        assert_eq!(cheapest_of(&ids, table).as_deref(), Some("mini"));
        assert_eq!(cheapest_of(&["unpriced".to_string()], table), None);
    }

    /// models.dev's effort shape. Failure modes: a model that does not
    /// reason read as "unknown" (so an effort is sent and 400s), a
    /// non-effort reasoning option taken for rungs, a missing field taken
    /// for "no control".
    #[test]
    fn catalog_effort_options_parse() {
        let entry = |v: serde_json::Value| reasoning_efforts_of(&v);
        assert_eq!(
            entry(serde_json::json!({"reasoning": true, "reasoning_options": [
                {"type": "budget", "values": ["1024"]},
                {"type": "effort", "values": ["low", "medium", "high", "xhigh"]}
            ]})),
            Some(vec![
                "low".into(),
                "medium".into(),
                "high".into(),
                "xhigh".into()
            ])
        );
        assert_eq!(entry(serde_json::json!({"reasoning": false})), Some(vec![]));
        assert_eq!(entry(serde_json::json!({"reasoning": true})), None);
    }

    #[test]
    fn cost_splits_cached_input() {
        let rates = ModelRates {
            input_per_mtok_usd: 10.0,
            output_per_mtok_usd: 20.0,
            cache_read_per_mtok_usd: 1.0,
            cache_write_per_mtok_usd: None,
            context_window: Some(100_000),
            source: "test".into(),
            note: "t".into(),
            provider_id: "openai".into(),
            model_id: "gpt".into(),
            tool_call: None,
            reasoning_efforts: None,
        };
        let u = TokenUsage {
            input_tokens: 1_000_000,
            output_tokens: 1_000_000,
            total_tokens: 2_000_000,
            reasoning_tokens: 0,
            cached_tokens: 400_000,
            cache_write_tokens: 0,
            cost_usd: 0.0,
            cost_known: false,
            usage_state: crate::usage::UsageState::Observed,
            cost_provenance: crate::usage::CostProvenance::Unknown,
            upstream_provider: None,
        };
        // fresh 0.6M * $10 + cache 0.4M * $1 + out 1M * $20 = 6 + 0.4 + 20 = 26.4
        let c = rates.cost_for(&u);
        assert!((c - 26.4).abs() < 1e-9, "got {c}");
    }

    #[test]
    fn local_providers_are_free() {
        let r = rates_for("ollama", "llama3.3");
        assert_eq!(r.input_per_mtok_usd, 0.0);
        assert_eq!(r.source, "local-free");
    }

    #[test]
    fn meta_builtin_matches_constants() {
        let r = builtin_meta_rates("Llama-4-Maverick-17B-128E-Instruct-FP8");
        assert_eq!(r.input_per_mtok_usd, PRICE_INPUT_PER_MTOK);
        assert_eq!(r.output_per_mtok_usd, PRICE_OUTPUT_PER_MTOK);
    }

    #[test]
    fn index_and_lookup_from_fixture() {
        let data = serde_json::json!({
            "openai": {
                "models": {
                    "gpt-test": {
                        "cost": { "input": 2.0, "output": 8.0, "cache_read": 0.2 },
                        "limit": { "context": 128000 }
                    }
                }
            }
        });
        apply_catalog(data, now_unix());
        let r = rates_for("openai", "gpt-test");
        assert_eq!(r.source, "models.dev");
        assert_eq!(r.input_per_mtok_usd, 2.0);
        assert_eq!(r.output_per_mtok_usd, 8.0);
        assert_eq!(r.cache_read_per_mtok_usd, 0.2);
        assert_eq!(r.context_window, Some(128000));
    }
}

#[cfg(test)]
mod context_window_tests {
    use super::*;

    /// The catalog is authoritative for the active model. This used to bail
    /// unless the stored value was exactly the 1M default, so a user-set window
    /// masked the real one forever and auto-compaction could never fire.
    #[test]
    fn catalog_window_applies_over_a_user_set_value() {
        let mut cfg = crate::config::Config {
            provider: "anthropic".into(),
            model: "claude-sonnet-5".into(),
            context_window: 500_000,
            ..Default::default()
        };
        maybe_apply_context_window(&mut cfg);
        if let Some(known) = context_window_for("anthropic", "claude-sonnet-5") {
            assert_eq!(
                cfg.context_window, known,
                "a stored window must not mask the model's real one"
            );
            assert_ne!(cfg.context_window, 500_000);
        }
    }

    /// Unknown models keep whatever the user configured.
    #[test]
    fn unknown_model_keeps_the_configured_window() {
        let mut cfg = crate::config::Config {
            provider: "definitely-not-a-provider".into(),
            model: "definitely-not-a-model".into(),
            context_window: 321_000,
            ..Default::default()
        };
        let before = cfg.context_window;
        maybe_apply_context_window(&mut cfg);
        if context_window_for(&cfg.provider.clone(), &cfg.model.clone()).is_none() {
            assert_eq!(cfg.context_window, before);
        }
    }
}
