//! OpenAI **Chat Completions** adapter.
//!
//! nur-cli's agent loop is written against the Responses API. To reach the
//! wider world (OpenRouter, Groq, Together, local servers, …) we translate a
//! [`ResponseRequest`] into a `/chat/completions` body, and translate the
//! response — content + tool calls + usage — back into an [`ApiResponse`] by
//! reconstructing the Responses `output` shape and reusing its deserializer.

use super::types::{ApiResponse, ResponseRequest};
use serde_json::{json, Value};

/// Build a `/chat/completions` request body from a Responses request.
#[cfg(test)]
pub fn build_body(req: &ResponseRequest, stream: bool) -> Value {
    build_body_for_provider(req, stream, "")
}

/// Provider-aware Chat Completions body. Kimi's compatible API has two small
/// extensions: an explicit thinking toggle and strict JSON-schema property
/// types for tools.
#[cfg(test)]
pub fn build_body_for_provider(req: &ResponseRequest, stream: bool, provider_id: &str) -> Value {
    build_body_opts(req, stream, provider_id, "", false)
}

/// Placeholder swapped in for an image/video part when the endpoint has no
/// vision support. Keeps the turn's shape (and the model's awareness that
/// something was attached) without tripping a text-only server.
const MEDIA_DROPPED: &str = "[attachment omitted - this model/endpoint has no vision support]";

/// Same as `build_body_for_provider`, but `drop_media` replaces every image /
/// video content part with a short text marker.
///
/// Text-only endpoints (a `llama-server` without an `mmproj`, most local
/// runtimes) reject a request that carries `image_url` parts with a hard 500.
/// A session that once attached a screenshot replays that image on *every*
/// later turn, so switching to a local model would fail forever. The client
/// retries such a request with `drop_media` set and remembers the endpoint.
pub fn build_body_opts(
    req: &ResponseRequest,
    stream: bool,
    provider_id: &str,
    base_url: &str,
    drop_media: bool,
) -> Value {
    let mut messages: Vec<Value> = Vec::new();
    if let Some(instr) = &req.instructions {
        if !instr.is_empty() {
            messages.push(json!({ "role": "system", "content": instr }));
        }
    }
    let deepseek_rules = deepseek_thinking_rules(provider_id, &req.model);
    if let Value::Array(items) = &req.input {
        // A run of tool calls must reach the server as ONE assistant turn whose
        // `tool_calls` list every following `tool` message can point back at.
        // Reasoning items have no chat-completions equivalent and are dropped
        // below — so they must not *split* such a run either, or the tool
        // results that follow reference call ids the last assistant message
        // never declared and strict servers reject the turn. Histories
        // interleaved that way come from a Responses session replayed after a
        // provider switch.
        let id_rule = super::wire_ids::IdRule::for_chat(provider_id, base_url);
        let mut index = 0;
        while index < items.len() {
            if item_type(&items[index]) == Some("function_call") {
                // A response can contain multiple tool calls. OpenAI-compatible
                // providers expect them in one assistant turn, followed by the
                // corresponding tool results. Zen tolerated split turns, but
                // OpenCode Go forwards the stricter upstream protocol.
                // Additionally, a single assistant turn can contain both text
                // and tool_calls — emitting them as two back-to-back assistant
                // messages trips the same strict check. Merge into the preceding
                // assistant text message when it is the immediate predecessor.
                let mut tool_calls = Vec::new();
                while index < items.len() {
                    match item_type(&items[index]) {
                        Some("function_call") => {
                            tool_calls.push(chat_tool_call(&items[index], id_rule));
                            index += 1;
                        }
                        Some("reasoning") => index += 1,
                        _ => break,
                    }
                }
                // If the last emitted message is an assistant turn that currently
                // has no tool_calls (i.e., a text-only assistant message from the
                // same response), fold the tool_calls into it instead of emitting
                // two consecutive assistant messages — the strict upstream that Go
                // proxies rejects the split form.
                // DeepSeek/Command Code: histories stored as a reasoning-only
                // assistant message immediately followed by the text assistant
                // message (older parse behavior split them) must be merged
                // BEFORE folding, or the tool_calls land on the text message
                // while the reasoning stays stranded on the empty carrier —
                // and two consecutive assistant messages trip strict upstreams
                // anyway.
                if matches!(provider_id, "deepseek" | "commandcode") && messages.len() >= 2 {
                    let prev = messages[messages.len() - 2].clone();
                    let prev_is_reasoning_carrier = prev.get("role").and_then(|r| r.as_str())
                        == Some("assistant")
                        && prev.get("tool_calls").is_none()
                        && prev
                            .get("reasoning_content")
                            .and_then(|v| v.as_str())
                            .is_some_and(|r| !r.is_empty())
                        && match prev.get("content") {
                            Some(Value::String(s)) => s.is_empty(),
                            Some(Value::Array(a)) => a.is_empty(),
                            Some(Value::Null) | None => true,
                            _ => false,
                        };
                    if prev_is_reasoning_carrier {
                        let reasoning = prev["reasoning_content"].clone();
                        let at = messages.len() - 2;
                        messages.remove(at);
                        if let Some(last) = messages.last_mut() {
                            if last.get("reasoning_content").is_none() {
                                last["reasoning_content"] = reasoning;
                            }
                        }
                    }
                }
                if let Some(last) = messages.last_mut() {
                    let is_assistant =
                        last.get("role").and_then(|r| r.as_str()) == Some("assistant");
                    let has_no_calls = last.get("tool_calls").is_none();
                    if is_assistant && has_no_calls {
                        last["tool_calls"] = json!(tool_calls);
                        if last.get("content").is_none() {
                            last["content"] = Value::Null;
                        }
                        continue;
                    }
                }
                messages.push(json!({
                    "role": "assistant",
                    "content": Value::Null,
                    "tool_calls": tool_calls,
                }));
                continue;
            }
            push_item_messages_opts(
                &items[index],
                &mut messages,
                drop_media,
                provider_id,
                deepseek_rules,
                id_rule,
            );
            index += 1;
        }
    }

    // DeepSeek thinking mode accepts `reasoning_content` in exactly one place:
    // on the assistant message that carries `tool_calls` (where it is REQUIRED
    // for the next request). On text-only assistant turns it must not appear,
    // so strip it there after mapping. Kimi/moonshot keep it on every
    // replayed assistant message - both are documented to tolerate that.
    if deepseek_rules {
        for message in &mut messages {
            let is_assistant = message.get("role").and_then(|r| r.as_str()) == Some("assistant");
            let has_tool_calls = message.get("tool_calls").is_some();
            if is_assistant && !has_tool_calls {
                if let Some(obj) = message.as_object_mut() {
                    obj.remove("reasoning_content");
                }
            }
        }
        // Sessions whose tool-call turns predate reasoning capture store no
        // reasoning_content at all — and DeepSeek thinking mode then 400s on
        // the first replayed tool-call turn forever. When THIS conversation
        // is demonstrably a thinking one (reasoning present somewhere),
        // synthesize the field on tool-call turns that lack it so the
        // validator passes. Non-thinking requests (no reasoning anywhere)
        // keep the field absent.
        let thinking_conversation = messages.iter().any(|m| {
            m.get("reasoning_content")
                .and_then(|v| v.as_str())
                .is_some_and(|s| !s.is_empty())
        });
        if thinking_conversation {
            for message in &mut messages {
                let is_assistant =
                    message.get("role").and_then(|r| r.as_str()) == Some("assistant");
                let has_tool_calls = message.get("tool_calls").is_some();
                if is_assistant && has_tool_calls {
                    if let Some(obj) = message.as_object_mut() {
                        obj.entry("reasoning_content").or_insert_with(|| json!(""));
                    }
                }
            }
        }
    }

    let mut body = json!({
        "model": req.model,
        "messages": messages,
    });

    if let Some(tools) = &req.tools {
        let mapped: Vec<Value> = tools
            .iter()
            .map(|t| {
                let mut parameters = t
                    .parameters
                    .clone()
                    .unwrap_or_else(|| json!({"type":"object","properties":{}}));
                if provider_id == "kimi" {
                    ensure_kimi_schema_types(&mut parameters);
                }
                json!({
                    "type": "function",
                    "function": {
                        "name": t.name,
                        "description": t.description,
                        "parameters": parameters,
                    }
                })
            })
            .collect();
        if !mapped.is_empty() {
            body["tools"] = json!(mapped);
            // Honour an explicit choice instead of always sending "auto".
            // The turn loop's only recovery from an empty, tool-less reply is
            // to retry with `tool_choice: "required"` — hardcoding "auto" made
            // that retry a byte-identical request, so the model returned the
            // same nothing and the run ended reporting success. Defaults to
            // "auto" when the caller expressed no preference, so every provider
            // that never sets it behaves exactly as before.
            // DeepSeek thinking mode accepts only "auto" — anything forced
            // ("required") is rejected 400 "Thinking mode does not support
            // this tool_choice" (observed live via the Command Code gateway,
            // which routes to deepseek). Clamp to "auto"; the loop's nudge
            // text still does the recovery work. Command Code routes to
            // deepseek and needs the same clamp.
            body["tool_choice"] = match req.tool_choice.as_deref() {
                Some("required") if deepseek_rules => json!("auto"),
                Some(choice) if !choice.is_empty() => json!(choice),
                _ => json!("auto"),
            };
            if req.parallel_tool_calls == Some(false) {
                body["parallel_tool_calls"] = json!(false);
            }
        }
    }

    if stream {
        body["stream"] = json!(true);
        // Ask providers that support it to include a final usage frame.
        body["stream_options"] = json!({ "include_usage": true });
    }
    if let Some(limit) = req.max_output_tokens.filter(|limit| *limit > 0) {
        // Newer OpenAI/Codex-compatible deployments require the replacement
        // field; OpenRouter and the broader compatibility ecosystem still use
        // `max_tokens`. Keep this capability decision localized and opt-in.
        let field = if matches!(provider_id, "openai" | "openai-cc" | "xai") {
            "max_completion_tokens"
        } else {
            "max_tokens"
        };
        body[field] = json!(limit);
    }
    if let Some(key) = req
        .prompt_cache_key
        .as_deref()
        .filter(|key| !key.is_empty())
    {
        // These providers explicitly document the cache-affinity field on
        // their Chat Completions surface. Do not spray it at generic servers
        // that may reject unknown parameters.
        if matches!(provider_id, "openai-cc" | "deepinfra" | "venice") {
            body["prompt_cache_key"] = json!(key);
        }
    }
    if provider_id == "openrouter" {
        apply_openrouter_options(&mut body);
    }
    apply_chat_effort(
        &mut body,
        provider_id,
        &req.model,
        req.reasoning.as_ref().and_then(|r| r.effort.as_deref()),
    );
    if crate::providers::is_vertex_openai(base_url) {
        shape_for_vertex(&mut body);
    }
    body
}

/// Vertex's OpenAI-compatible endpoint names Google's models `google/<id>`
/// and documents `reasoning_effort` only up to `high`.
fn shape_for_vertex(body: &mut Value) {
    if let Some(model) = body.get("model").and_then(Value::as_str) {
        if !model.contains('/') {
            body["model"] = json!(format!("google/{model}"));
        }
    }
    if body.get("reasoning_effort").and_then(Value::as_str) == Some("xhigh") {
        body["reasoning_effort"] = json!("high");
    }
}

/// Route the unified effort rung to this Chat Completions route's native field.
///
/// The loop already clamped `effort` onto the route's ladder via
/// `nearest_effort`; this only picks the field name/shape (or omits it where
/// the route has no control). `ultracode` never reaches the wire — the loop
/// clamps it to the route's strongest rung first.
fn apply_chat_effort(body: &mut Value, provider_id: &str, model: &str, effort: Option<&str>) {
    let Some(effort) = effort.filter(|e| !e.is_empty()) else {
        return;
    };
    if effort == "ultracode" {
        return;
    }
    // Gemini's OpenAI-compat host maps `reasoning_effort` onto `thinking_level`
    // (low/medium/high, plus xhigh on Neon and Hydrogen). Thinking cannot be
    // turned off on Gemini 3 or 4, so `none` is left to the model default.
    // The native Cloud Code path sends `thinkingLevel` instead.
    if matches!(provider_id, "google" | "google-oauth") {
        if effort != "none" && crate::providers::supports_effort(provider_id, model) {
            body["reasoning_effort"] = json!(effort);
        }
        return;
    }
    if provider_id == "antigravity" {
        return;
    }
    match provider_id {
        "refuseless" if model.starts_with("deepseek-v4.1-flash-") && effort == "none" => {
            body["reasoning_effort"] = json!("off");
        }
        "openrouter" => {
            // Unified `reasoning.effort`; `none` semantics vary by underlying
            // model, so omit (OpenRouter default) instead of sending it.
            if effort != "none" {
                body["reasoning"] = json!({ "effort": effort });
            }
        }
        "groq" if !crate::providers::model_supports_groq_gpt_oss(model) => {
            // Groq Qwen binary toggle: `none` → `none`, anything else → `default`.
            body["reasoning_effort"] = json!(if effort == "none" { "none" } else { "default" });
        }
        "kimi" | "moonshot" if !crate::providers::is_kimi_k3(model) => {
            // K2-era ids only: legacy `thinking` toggle.
            body["thinking"] = json!({ "type": "enabled" });
        }
        "morph" if !crate::providers::is_morph_deepseek(model) => {
            // Morph's other fast models read `reasoning.effort`.
            body["reasoning"] = json!({ "effort": effort });
        }
        _ => {
            // Default Chat Completions shape: top-level `reasoning_effort`.
            // Covers openai, xai-key, groq GPT-OSS, mistral, together,
            // fireworks, cohere, kimi K3, zhipu, deepseek, qwen, morph
            // DeepSeek snapshots, paperinstruments, vllm, and unknown routes
            // (whose rung table already defaults to OpenAI-shaped).
            if crate::providers::supports_effort(provider_id, model) {
                body["reasoning_effort"] = json!(effort);
            }
        }
    }
}

/// Explicit OpenRouter controls. Dashboard defaults remain unchanged unless a
/// user opts in through one of these environment variables:
/// `NUR_OPENROUTER_PROVIDER_ORDER` (comma-separated),
/// `NUR_OPENROUTER_ALLOW_FALLBACK` (bool),
/// `NUR_OPENROUTER_DATA_COLLECTION` (`allow`/`deny`), and
/// `NUR_OPENROUTER_REQUIRE_PARAMETERS` (bool).
fn apply_openrouter_options(body: &mut Value) {
    let mut provider = serde_json::Map::new();
    if let Ok(order) = std::env::var("NUR_OPENROUTER_PROVIDER_ORDER") {
        let order: Vec<Value> = order
            .split(',')
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(|value| Value::String(value.to_string()))
            .collect();
        if !order.is_empty() {
            provider.insert("order".into(), Value::Array(order));
        }
    }
    for (env, key) in [
        ("NUR_OPENROUTER_ALLOW_FALLBACK", "allow_fallback"),
        ("NUR_OPENROUTER_REQUIRE_PARAMETERS", "require_parameters"),
    ] {
        if let Some(value) = env_bool(env) {
            provider.insert(key.into(), Value::Bool(value));
        }
    }
    if let Ok(policy) = std::env::var("NUR_OPENROUTER_DATA_COLLECTION") {
        let policy = policy.trim().to_ascii_lowercase();
        if matches!(policy.as_str(), "allow" | "deny") {
            provider.insert("data_collection".into(), Value::String(policy));
        }
    }
    if !provider.is_empty() {
        body["provider"] = Value::Object(provider);
    }
}

fn env_bool(name: &str) -> Option<bool> {
    let value = std::env::var(name).ok()?;
    match value.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    }
}

/// Kimi rejects nested tool properties that omit JSON Schema `type`. Infer a
/// conservative type from structure or the first enum value, matching the
/// first-party Kimi provider's normalization behavior.
fn ensure_kimi_schema_types(schema: &mut Value) {
    let Value::Object(object) = schema else {
        return;
    };
    if !object.contains_key("type") {
        let inferred = if object.contains_key("properties") {
            Some("object")
        } else if object.contains_key("items") {
            Some("array")
        } else {
            object
                .get("enum")
                .and_then(Value::as_array)
                .and_then(|values| values.first())
                .and_then(|value| match value {
                    Value::String(_) => Some("string"),
                    Value::Bool(_) => Some("boolean"),
                    Value::Number(number) if number.is_i64() || number.is_u64() => Some("integer"),
                    Value::Number(_) => Some("number"),
                    Value::Array(_) => Some("array"),
                    Value::Object(_) => Some("object"),
                    Value::Null => None,
                })
        };
        if let Some(inferred) = inferred {
            object.insert("type".into(), Value::String(inferred.into()));
        }
    }
    if let Some(Value::Object(properties)) = object.get_mut("properties") {
        for property in properties.values_mut() {
            ensure_kimi_schema_types(property);
        }
    }
    if let Some(items) = object.get_mut("items") {
        ensure_kimi_schema_types(items);
    }
    for keyword in ["anyOf", "oneOf", "allOf"] {
        if let Some(Value::Array(branches)) = object.get_mut(keyword) {
            for branch in branches {
                ensure_kimi_schema_types(branch);
            }
        }
    }
}

/// Translate one Responses `input` item into zero or more chat messages.
fn push_item_messages_opts(
    item: &Value,
    out: &mut Vec<Value>,
    drop_media: bool,
    provider_id: &str,
    deepseek_rules: bool,
    id_rule: super::wire_ids::IdRule,
) {
    // function_call_output → a `tool` role message.
    if item.get("type").and_then(|t| t.as_str()) == Some("function_call_output") {
        let call_id = item.get("call_id").and_then(|v| v.as_str()).unwrap_or("");
        out.push(json!({
            "role": "tool",
            "tool_call_id": super::wire_ids::fit(call_id, id_rule),
            "content": item.get("output").and_then(|v| v.as_str()).unwrap_or(""),
        }));
        return;
    }
    // function_call → an assistant message carrying a tool_call.
    if item.get("type").and_then(|t| t.as_str()) == Some("function_call") {
        out.push(json!({
            "role": "assistant",
            "content": Value::Null,
            "tool_calls": [chat_tool_call(item, id_rule)]
        }));
        return;
    }
    // reasoning items have no chat-completions equivalent — drop them.
    if item.get("type").and_then(|t| t.as_str()) == Some("reasoning") {
        return;
    }

    // Otherwise it's a role message ({role, content:[parts]}).
    let role = item.get("role").and_then(|v| v.as_str()).unwrap_or("user");
    let text = collect_text(item.get("content"));
    let images = collect_images(item.get("content"));
    if drop_media && !images.is_empty() {
        let mut text = text;
        for _ in 0..images.len() {
            text.push('\n');
            text.push_str(MEDIA_DROPPED);
        }
        out.push(json!({ "role": role, "content": text }));
    } else if images.is_empty() {
        let mut message = json!({ "role": role, "content": text });
        if role == "assistant"
            && (deepseek_rules
                || matches!(
                    provider_id,
                    "kimi" | "moonshot" | "paperinstruments" | "morph"
                ))
        {
            // DeepSeek thinking mode REQUIRES the assistant tool-call turn's
            // reasoning_content to be passed back on the next request (400
            // "The `reasoning_content` in the thinking mode must be passed
            // back to the API."); Command Code routes deepseek models and
            // needs the same shape. to_chat_body strips it again from
            // assistant messages that do not carry tool_calls, where
            // reasoning_content is not legal. Ultramarine's tool-call recipe
            // replays it the Kimi way: on every assistant message that had it.
            if let Some(reasoning) = item.get("reasoning_content").and_then(Value::as_str) {
                message["reasoning_content"] = Value::String(reasoning.to_string());
            }
        }
        out.push(message);
    } else {
        // Multimodal user message: OpenAI content-parts form.
        let mut parts = vec![json!({"type":"text","text": text})];
        for url in images {
            parts.push(json!({"type":"image_url","image_url":{"url": url}}));
        }
        out.push(json!({ "role": role, "content": parts }));
    }
}

/// DeepSeek thinking-mode wire rules (reasoning_content replay, tool_choice
/// auto-only) attach to the MODEL, not the gateway: direct deepseek, Command
/// Code, OpenCode Go, OpenRouter ... all route deepseek thinking models and
/// need the same request shape. Keyed on the model id so a gateway adding a
/// new deepseek route needs no new allowlist entry.
fn deepseek_thinking_rules(provider_id: &str, model: &str) -> bool {
    if provider_id == "deepseek" {
        return true;
    }
    // Morph serves DeepSeek under its own ids (`morph-dsv41flash`).
    if provider_id == "morph" && crate::providers::is_morph_deepseek(model) {
        return true;
    }
    let m = model.trim().to_ascii_lowercase();
    let bare = m.rsplit('/').next().unwrap_or(&m);
    bare.contains("deepseek")
}

/// The Responses `type` discriminator of one input item, if it has one.
fn item_type(item: &Value) -> Option<&str> {
    item.get("type").and_then(|t| t.as_str())
}

fn chat_tool_call(item: &Value, id_rule: super::wire_ids::IdRule) -> Value {
    let call_id = item.get("call_id").and_then(|v| v.as_str()).unwrap_or("");
    json!({
        "id": super::wire_ids::fit(call_id, id_rule),
        "type": "function",
        "function": {
            "name": item.get("name").and_then(|v| v.as_str()).unwrap_or(""),
            "arguments": super::types::call_arguments(item),
        }
    })
}

/// Concatenate the text of a Responses content array (input_text / output_text).
fn collect_text(content: Option<&Value>) -> String {
    let Some(Value::Array(parts)) = content else {
        // Some producers use a bare string content.
        return content.and_then(|v| v.as_str()).unwrap_or("").to_string();
    };
    let mut s = String::new();
    for p in parts {
        let ty = p.get("type").and_then(|v| v.as_str()).unwrap_or("");
        if ty == "input_text" || ty == "output_text" || ty == "text" {
            if let Some(t) = p.get("text").and_then(|v| v.as_str()) {
                if !s.is_empty() {
                    s.push('\n');
                }
                s.push_str(t);
            }
        }
    }
    s
}

/// Does this Responses request carry any image/video part at all?
///
/// Cheap pre-check so the "endpoint has no vision" retry only fires when
/// dropping media would actually change the body.
pub fn request_has_media(req: &ResponseRequest) -> bool {
    let Value::Array(items) = &req.input else {
        return false;
    };
    items
        .iter()
        .any(|item| !collect_images(item.get("content")).is_empty())
}

/// Does this provider error mean "I can't accept images"?
///
/// llama.cpp/`llama-server` answers a request with an `image_url` part and no
/// multimodal projector with a 500 whose message is
/// `image input is not supported - hint: … provide the mmproj`; other runtimes
/// word it differently, so match on the shape rather than one string.
pub fn is_media_unsupported_error(message: &str) -> bool {
    let m = message.to_ascii_lowercase();
    if m.contains("mmproj") {
        return true;
    }
    let mentions_media = m.contains("image") || m.contains("vision") || m.contains("multimodal");
    let mentions_refusal = m.contains("not supported")
        || m.contains("unsupported")
        || m.contains("does not support")
        || m.contains("doesn't support")
        || m.contains("no support");
    mentions_media && mentions_refusal
}

/// Pull image URLs (Meta `input_image` → OpenAI `image_url`).
fn collect_images(content: Option<&Value>) -> Vec<String> {
    let mut urls = Vec::new();
    if let Some(Value::Array(parts)) = content {
        for p in parts {
            if p.get("type").and_then(|v| v.as_str()) == Some("input_image") {
                if let Some(u) = p.get("image_url").and_then(|v| v.as_str()) {
                    urls.push(u.to_string());
                }
            }
        }
    }
    urls
}

/// Reconstruct a Responses `ApiResponse` from a non-streamed chat completion.
pub fn parse_completion(v: &Value) -> Value {
    let msg = v
        .pointer("/choices/0/message")
        .cloned()
        .unwrap_or(json!({}));
    let raw = msg.get("content").and_then(|c| c.as_str()).unwrap_or("");
    // Local reasoning models fold their scratchpad into `content`; keep it out
    // of the answer. (The dedicated field, when present, is already separate.)
    let (_reasoning, content) = split_think(raw);
    let tool_calls = msg
        .get("tool_calls")
        .and_then(|t| t.as_array())
        .cloned()
        .unwrap_or_default();
    let finish_reason = v
        .pointer("/choices/0/finish_reason")
        .and_then(|x| x.as_str());
    let mut usage = v.get("usage").cloned();
    if let Some(usage) = usage.as_mut() {
        // DeepSeek exposes cache hit/miss counts directly, while llama.cpp
        // commonly reports its prompt-cache count under `timings.cache_n`.
        let cached = usage
            .get("prompt_cache_hit_tokens")
            .or_else(|| usage.get("cache_read_tokens"))
            .or_else(|| v.pointer("/timings/cache_n"))
            .and_then(Value::as_u64);
        if let Some(cached) = cached {
            usage["prompt_tokens_details"] = json!({ "cached_tokens": cached });
        }
        if usage.get("prompt_tokens").is_none() {
            let miss = usage
                .get("prompt_cache_miss_tokens")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            if miss > 0 || cached.unwrap_or(0) > 0 {
                usage["prompt_tokens"] = json!(miss.saturating_add(cached.unwrap_or(0)));
            }
        }
    }
    let mut shaped = build_response_value_with_status(
        v.get("id").and_then(|x| x.as_str()),
        v.get("model").and_then(|x| x.as_str()),
        &content,
        &tool_calls,
        usage.as_ref(),
        finish_reason,
    );
    attach_reasoning_content(
        &mut shaped,
        msg.get("reasoning_content").and_then(Value::as_str),
    );
    shaped
}

fn attach_reasoning_content(shaped: &mut Value, reasoning: Option<&str>) {
    let Some(reasoning) = reasoning.filter(|text| !text.is_empty()) else {
        return;
    };
    if let Some(output) = shaped.get_mut("output").and_then(Value::as_array_mut) {
        // A turn can carry reasoning AND text AND tool calls. Merge into the
        // existing leading assistant message rather than inserting a second
        // empty one: as two items, the replay maps them to two consecutive
        // assistant messages and the tool_calls fold onto the TEXT message
        // while the reasoning is stranded on the empty one — DeepSeek
        // thinking mode then 400s ("reasoning_content must be passed back").
        if let Some(first) = output.first_mut() {
            let is_assistant_message = first.get("type").and_then(|t| t.as_str())
                == Some("message")
                && first.get("role").and_then(|r| r.as_str()) == Some("assistant");
            if is_assistant_message {
                let empty_or_absent = first
                    .get("reasoning_content")
                    .and_then(|v| v.as_str())
                    .map(str::is_empty)
                    .unwrap_or(true);
                if empty_or_absent {
                    first["reasoning_content"] = Value::String(reasoning.to_string());
                }
                return;
            }
        }
        let message = json!({
            "type": "message",
            "role": "assistant",
            "content": [],
            "reasoning_content": reasoning,
        });
        output.insert(0, message);
    }
}

pub fn build_response_value_with_status(
    id: Option<&str>,
    model: Option<&str>,
    content: &str,
    tool_calls: &[Value],
    usage: Option<&Value>,
    finish_reason: Option<&str>,
) -> Value {
    let mut output: Vec<Value> = Vec::new();
    if !content.is_empty() {
        output.push(json!({
            "type": "message",
            "role": "assistant",
            "content": [{ "type": "output_text", "text": content }],
        }));
    }
    for tc in tool_calls {
        let func = tc.get("function").cloned().unwrap_or(json!({}));
        output.push(json!({
            "type": "function_call",
            "call_id": tc.get("id").and_then(|v| v.as_str()).unwrap_or(""),
            "name": func.get("name").and_then(|v| v.as_str()).unwrap_or(""),
            "arguments": func.get("arguments").and_then(|v| v.as_str()).unwrap_or("{}"),
        }));
    }
    let usage_obj = usage
        .map(|u| {
            // `prompt_tokens_details.cached_tokens` was dropped here, so every
            // provider that reports a cache hit — OpenAI-compatible and
            // Anthropic alike — surfaced `cached_tokens: 0` and was priced at
            // the full input rate.
            let cached = u
                .get("prompt_tokens_details")
                .and_then(|d| d.get("cached_tokens"))
                .and_then(|v| v.as_u64())
                .unwrap_or(0);
            let cache_write = u
                .pointer("/prompt_tokens_details/cache_write_tokens")
                .or_else(|| u.pointer("/input_tokens_details/cache_write_tokens"))
                .or_else(|| u.get("cache_write_tokens"))
                .and_then(|v| v.as_u64())
                .unwrap_or(0);
            json!({
                "input_tokens": u.get("prompt_tokens").and_then(|v| v.as_u64()).unwrap_or(0),
                "output_tokens": u.get("completion_tokens").and_then(|v| v.as_u64()).unwrap_or(0),
                "total_tokens": u.get("total_tokens").and_then(|v| v.as_u64()).unwrap_or(0),
                "input_tokens_details": { "cached_tokens": cached },
                "cache_write_tokens": cache_write,
            })
        })
        .unwrap_or(Value::Null);
    let status = match finish_reason {
        Some("length") => "length",
        Some("content_filter") => "content_filter",
        // Upstream OpenCode #43813/#43892 parity: a gateway that loses its
        // upstream mid-turn can emit `network_error` (or an unrecognized
        // reason) as the finish_reason on a 200 stream. Mapping those to
        // "completed" ended the run silently with a partial answer — the
        // "ox-alpha stops mid-run" symptom. Surface them as distinct statuses
        // so the agent loop continues instead of stopping.
        Some("network_error") => "network_error",
        Some(other)
            if !matches!(
                other,
                "stop" | "end_turn" | "tool_calls" | "tool_use" | "function_call"
            ) =>
        {
            "unknown"
        }
        _ => "completed",
    };
    json!({
        "id": id,
        "status": status,
        "model": model,
        "output": output,
        "usage": usage_obj,
    })
}

/// One piece of a streamed reply, routed by kind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChatDelta {
    Text(String),
    Reasoning(String),
}

/// Opening / closing markers for inline reasoning.
const THINK_OPEN: &str = "<think>";
const THINK_CLOSE: &str = "</think>";

/// Splits a streamed content field into answer text and inline reasoning.
///
/// Reasoning models served locally (Qwen3, DeepSeek-R1 and friends behind
/// llama.cpp / LM Studio / Ollama) do not use a separate reasoning field — they
/// emit `<think>…</think>` in the middle of `content`. Without this the chain of
/// thought lands in the assistant's answer and the TUI reports "thought 0ms".
///
/// The markers can straddle chunk boundaries, so a short tail is held back
/// whenever the buffer ends with something that could still become a marker.
#[derive(Default)]
pub struct ThinkSplitter {
    in_think: bool,
    pending: String,
}

impl ThinkSplitter {
    pub fn push(&mut self, chunk: &str) -> Vec<ChatDelta> {
        self.pending.push_str(chunk);
        let mut out = Vec::new();
        loop {
            let marker = if self.in_think {
                THINK_CLOSE
            } else {
                THINK_OPEN
            };
            match self.pending.find(marker) {
                Some(at) => {
                    let head: String = self.pending[..at].to_string();
                    if !head.is_empty() {
                        out.push(self.wrap(head));
                    }
                    self.pending = self.pending[at + marker.len()..].to_string();
                    self.in_think = !self.in_think;
                }
                None => {
                    // Hold back anything that could be the start of a marker.
                    let keep = partial_marker_len(&self.pending, marker);
                    let split = self.pending.len() - keep;
                    if split > 0 {
                        let head: String = self.pending[..split].to_string();
                        self.pending = self.pending[split..].to_string();
                        out.push(self.wrap(head));
                    }
                    return out;
                }
            }
        }
    }

    /// Emit whatever is still buffered when the stream ends.
    pub fn flush(&mut self) -> Option<ChatDelta> {
        if self.pending.is_empty() {
            return None;
        }
        let rest = std::mem::take(&mut self.pending);
        Some(self.wrap(rest))
    }

    fn wrap(&self, text: String) -> ChatDelta {
        if self.in_think {
            ChatDelta::Reasoning(text)
        } else {
            ChatDelta::Text(text)
        }
    }
}

/// Length of the longest suffix of `buf` that is a proper prefix of `marker`.
fn partial_marker_len(buf: &str, marker: &str) -> usize {
    // A held-back suffix can be as long as the buffer, but never a whole
    // marker — that case was already matched and consumed by the caller.
    let max = (marker.len() - 1).min(buf.len());
    (1..=max)
        .rev()
        .find(|&n| buf.is_char_boundary(buf.len() - n) && marker.starts_with(&buf[buf.len() - n..]))
        .unwrap_or(0)
}

/// Strip `<think>` blocks out of a non-streamed completion.
///
/// Returns `(reasoning, answer)`. An unterminated block is treated as reasoning
/// to the end — a truncated reply should not spill its scratchpad into the
/// answer.
pub fn split_think(content: &str) -> (String, String) {
    let mut splitter = ThinkSplitter::default();
    let mut reasoning = String::new();
    let mut answer = String::new();
    let mut take = |d: ChatDelta| match d {
        ChatDelta::Text(t) => answer.push_str(&t),
        ChatDelta::Reasoning(t) => reasoning.push_str(&t),
    };
    for d in splitter.push(content) {
        take(d);
    }
    if let Some(d) = splitter.flush() {
        take(d);
    }
    (reasoning.trim().to_string(), answer.trim().to_string())
}

/// Accumulates streamed chat-completions deltas into a final response.
#[derive(Default)]
pub struct StreamAccumulator {
    pub id: Option<String>,
    pub model: Option<String>,
    pub content: String,
    /// Reasoning seen this stream, from either transport.
    pub reasoning: String,
    /// tool_calls by index: (id, name, arguments-fragments).
    calls: Vec<(String, String, String)>,
    /// Provider `index` -> slot, where a reused index opened a new slot for a
    /// new call id; the id-less fragments that follow belong to that call.
    index_slot: std::collections::HashMap<usize, usize>,
    usage: Option<Value>,
    think: ThinkSplitter,
    /// finish_reason from the provider, e.g. "length" for truncation.
    pub finish_reason: Option<String>,
    /// OpenRouter may place these on a terminal stream frame rather than in
    /// `usage`; retain them so the client can preserve native billing facts.
    pub native_cost_usd: Option<f64>,
    pub upstream_provider: Option<String>,
}

impl StreamAccumulator {
    /// Feed one SSE `data:` JSON object. Returns the deltas to surface, split
    /// into answer text and reasoning.
    ///
    /// Reasoning arrives two different ways depending on the runtime: a
    /// dedicated `reasoning_content` / `reasoning` delta field (DeepSeek, vLLM,
    /// LM Studio, OpenRouter), or inline `<think>` markers inside `content`
    /// (llama.cpp serving Qwen3/R1-style models). Both are handled here so the
    /// TUI's thinking cell works against a local server, not just a cloud API.
    pub fn push(&mut self, v: &Value) -> Vec<ChatDelta> {
        if self.id.is_none() {
            self.id = v.get("id").and_then(|x| x.as_str()).map(String::from);
        }
        if self.model.is_none() {
            self.model = v.get("model").and_then(|x| x.as_str()).map(String::from);
        }
        if let Some(u) = v.get("usage") {
            // An empty `{}` frame (some proxies emit one after the real usage)
            // must not overwrite a usage object we already have.
            if u.as_object().is_some_and(|m| !m.is_empty()) {
                self.usage = Some(u.clone());
            }
        }
        if self.native_cost_usd.is_none() {
            self.native_cost_usd = native_cost(v);
        }
        if self.upstream_provider.is_none() {
            self.upstream_provider = upstream_provider(v);
        }
        // Capture finish_reason for truncation detection (length).
        if self.finish_reason.is_none() {
            if let Some(fr) = v
                .pointer("/choices/0/finish_reason")
                .and_then(|x| x.as_str())
                .map(|s| s.to_string())
            {
                if !fr.is_empty() && fr != "null" {
                    self.finish_reason = Some(fr);
                }
            } else if let Some(fr) = v
                .pointer("/choices/0/delta/finish_reason")
                .and_then(|x| x.as_str())
                .map(|s| s.to_string())
            {
                if !fr.is_empty() && fr != "null" {
                    self.finish_reason = Some(fr);
                }
            }
        }
        let delta = v.pointer("/choices/0/delta");
        let mut out: Vec<ChatDelta> = Vec::new();
        if let Some(delta) = delta {
            // Dedicated reasoning field, under either of its two spellings.
            // Prefer the first present key: a proxy emitting both would otherwise
            // append the same text twice.
            let reasoning = ["reasoning_content", "reasoning"]
                .iter()
                .find_map(|key| delta.get(*key).and_then(|c| c.as_str()))
                .filter(|r| !r.is_empty());
            if let Some(r) = reasoning {
                self.reasoning.push_str(r);
                out.push(ChatDelta::Reasoning(r.to_string()));
            }
            if let Some(c) = delta.get("content").and_then(|c| c.as_str()) {
                if !c.is_empty() {
                    for d in self.think.push(c) {
                        match &d {
                            ChatDelta::Text(t) => self.content.push_str(t),
                            ChatDelta::Reasoning(t) => self.reasoning.push_str(t),
                        }
                        out.push(d);
                    }
                }
            }
            if let Some(tcs) = delta.get("tool_calls").and_then(|t| t.as_array()) {
                for tc in tcs {
                    let id = tc.get("id").and_then(|v| v.as_str()).unwrap_or("");
                    let idx = match tc.get("index").and_then(|v| v.as_u64()) {
                        // A provider-sent index is a slot number, not a size:
                        // `index: 4294967295` must not allocate that many
                        // slots. And a gateway that numbers every call 0
                        // must not merge two ids into one call.
                        Some(i) => {
                            let i = usize::try_from(i)
                                .ok()
                                .filter(|i| *i <= self.calls.len() + 64)
                                .unwrap_or(self.calls.len());
                            let current = self.index_slot.get(&i).copied().unwrap_or(i);
                            match self.calls.get(current) {
                                Some(slot)
                                    if !id.is_empty() && !slot.0.is_empty() && slot.0 != id =>
                                {
                                    let fresh = self
                                        .calls
                                        .iter()
                                        .position(|c| c.0 == id)
                                        .unwrap_or(self.calls.len());
                                    self.index_slot.insert(i, fresh);
                                    fresh
                                }
                                _ => current,
                            }
                        }
                        // No `index` field: every parallel call used to collapse
                        // into slot 0, concatenating their argument fragments
                        // into one unparseable blob and losing all but one call
                        // id. Open a new slot when a fragment introduces a
                        // different id; id-less fragments continue the current
                        // call. Streams that do send `index` are unaffected.
                        None if !id.is_empty()
                            && self.calls.last().map(|c| c.0.as_str()) != Some(id) =>
                        {
                            self.calls.len()
                        }
                        None => self.calls.len().saturating_sub(1),
                    };
                    while self.calls.len() <= idx {
                        self.calls
                            .push((String::new(), String::new(), String::new()));
                    }
                    let slot = &mut self.calls[idx];
                    if let Some(id) = tc.get("id").and_then(|v| v.as_str()) {
                        if !id.is_empty() {
                            slot.0 = id.to_string();
                        }
                    }
                    if let Some(f) = tc.get("function") {
                        if let Some(n) = f.get("name").and_then(|v| v.as_str()) {
                            if !n.is_empty() {
                                slot.1 = n.to_string();
                            }
                        }
                        if let Some(a) = f.get("arguments").and_then(|v| v.as_str()) {
                            slot.2.push_str(a);
                        }
                    }
                }
            }
        }
        out
    }

    /// Assemble the final Responses-shaped value once the stream ends.
    pub fn finish(&mut self) -> Value {
        // A stream can end mid-marker (or mid-think on a truncated reply);
        // whatever is still buffered belongs to the side we were on.
        if let Some(d) = self.think.flush() {
            match d {
                ChatDelta::Text(t) => self.content.push_str(&t),
                ChatDelta::Reasoning(t) => self.reasoning.push_str(&t),
            }
        }
        self.finish_ref()
    }

    fn finish_ref(&self) -> Value {
        let tool_calls: Vec<Value> = self
            .calls
            .iter()
            .filter(|(_, name, _)| !name.is_empty())
            .map(|(id, name, args)| {
                json!({
                    "id": if id.is_empty() { json!(format!("call_{name}")) } else { json!(id) },
                    "type": "function",
                    "function": { "name": name, "arguments": if args.is_empty() { "{}" } else { args.as_str() } }
                })
            })
            .collect();
        let mut shaped = build_response_value_with_status(
            self.id.as_deref(),
            self.model.as_deref(),
            &self.content,
            &tool_calls,
            self.usage.as_ref(),
            self.finish_reason.as_deref(),
        );
        attach_reasoning_content(
            &mut shaped,
            (!self.reasoning.is_empty()).then_some(self.reasoning.as_str()),
        );
        shaped
    }
}

/// Native OpenRouter-like cost, accepting either JSON number or string.
pub fn native_cost(v: &Value) -> Option<f64> {
    v.pointer("/usage/cost")
        .or_else(|| v.get("cost"))
        .or_else(|| v.pointer("/metadata/cost"))
        .and_then(|value| {
            value
                .as_f64()
                .or_else(|| value.as_str().and_then(|text| text.parse().ok()))
        })
}

/// Serving upstream, if a gateway elects to disclose it.
pub fn upstream_provider(v: &Value) -> Option<String> {
    v.get("provider")
        .or_else(|| v.get("provider_name"))
        .or_else(|| v.pointer("/metadata/provider"))
        .or_else(|| v.pointer("/metadata/provider_name"))
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .map(ToString::to_string)
}

/// Deserialize a Responses-shaped value into `ApiResponse`.
pub fn to_api_response(v: Value) -> Result<ApiResponse, serde_json::Error> {
    serde_json::from_value(v)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::types::ToolDef;

    fn req() -> ResponseRequest {
        ResponseRequest {
            model: "gpt-x".into(),
            input: json!([
                {"role":"user","content":[{"type":"input_text","text":"hi"}]},
                {"type":"function_call","call_id":"c1","name":"grep","arguments":"{\"pattern\":\"x\"}"},
                {"type":"function_call_output","call_id":"c1","output":"match"},
                {"role":"assistant","content":[{"type":"output_text","text":"done"}]}
            ]),
            instructions: Some("be terse".into()),
            tools: Some(vec![ToolDef {
                type_: "function".into(),
                name: "grep".into(),
                description: Some("search".into()),
                parameters: Some(json!({"type":"object"})),
            }]),
            tool_choice: Some("auto".into()),
            store: None,
            include: None,
            reasoning: None,
            stream: None,
            parallel_tool_calls: None,
            prompt_cache_key: None,
            max_output_tokens: None,
        }
    }

    #[test]
    fn body_maps_messages_tools_and_roles() {
        let b = build_body(&req(), false);
        let msgs = b["messages"].as_array().unwrap();
        assert_eq!(msgs[0]["role"], "system");
        assert_eq!(msgs[1]["role"], "user");
        assert_eq!(msgs[1]["content"], "hi");
        assert_eq!(msgs[2]["role"], "assistant");
        assert_eq!(msgs[2]["tool_calls"][0]["function"]["name"], "grep");
        assert_eq!(msgs[3]["role"], "tool");
        assert_eq!(msgs[3]["tool_call_id"], "c1");
        assert_eq!(msgs[4]["role"], "assistant");
        assert_eq!(msgs[4]["content"], "done");
        assert_eq!(b["tools"][0]["function"]["name"], "grep");
        assert_eq!(b["tool_choice"], "auto");
    }

    #[test]
    fn cache_affinity_is_sent_only_to_documented_chat_routes() {
        let mut request = req();
        request.prompt_cache_key = Some("session-42".into());
        assert_eq!(
            build_body_for_provider(&request, false, "deepinfra")["prompt_cache_key"],
            "session-42"
        );
        assert_eq!(
            build_body_for_provider(&request, false, "venice")["prompt_cache_key"],
            "session-42"
        );
        assert!(build_body_for_provider(&request, false, "groq")
            .get("prompt_cache_key")
            .is_none());
    }

    #[test]
    fn consecutive_tool_calls_share_one_assistant_message() {
        let mut request = req();
        request.input = json!([
            {"role":"user","content":[{"type":"input_text","text":"inspect"}]},
            {"type":"function_call","call_id":"a","name":"git_status","arguments":"{}"},
            {"type":"function_call","call_id":"b","name":"list_dir","arguments":"{}"},
            {"type":"function_call_output","call_id":"a","output":"clean"},
            {"type":"function_call_output","call_id":"b","output":"src"}
        ]);
        let body = build_body(&request, false);
        let messages = body["messages"].as_array().unwrap();
        assert_eq!(messages[2]["tool_calls"].as_array().unwrap().len(), 2);
        assert!(messages[2]["content"].is_null());
        assert_eq!(messages[3]["tool_call_id"], "a");
        assert_eq!(messages[4]["tool_call_id"], "b");
    }

    /// Every `tool` message must be reachable from the assistant turn right
    /// before the run of results — otherwise OpenCode Go rejects the request.
    fn tool_call_ids_are_declared_before_use(body: &Value) {
        let messages = body["messages"].as_array().unwrap();
        let mut declared: std::collections::HashSet<String> = Default::default();
        for message in messages {
            match message["role"].as_str() {
                Some("assistant") => {
                    if let Some(calls) = message["tool_calls"].as_array() {
                        // A new assistant turn replaces what the model can
                        // answer for; results may only follow their own turn.
                        declared = calls
                            .iter()
                            .filter_map(|c| c["id"].as_str().map(String::from))
                            .collect();
                    }
                }
                Some("tool") => {
                    let id = message["tool_call_id"].as_str().unwrap_or("");
                    assert!(
                        declared.contains(id),
                        "tool result {id:?} has no matching tool_call in the preceding assistant turn: {body:#}"
                    );
                }
                _ => {}
            }
        }
    }

    /// Reasoning items are dropped for chat completions, so they must not split
    /// a run of tool calls into two assistant turns on any route — that is
    /// exactly what leaves a `tool` message orphaned (OpenAI, DeepSeek and
    /// OpenCode Go all reject it).
    #[test]
    fn reasoning_between_tool_calls_does_not_split_the_turn() {
        let mut request = req();
        request.input = json!([
            {"role":"user","content":[{"type":"input_text","text":"inspect"}]},
            {"type":"reasoning","summary":[],"encrypted_content":"x"},
            {"type":"function_call","call_id":"a","name":"git_status","arguments":"{}"},
            {"type":"reasoning","summary":[],"encrypted_content":"y"},
            {"type":"function_call","call_id":"b","name":"list_dir","arguments":"{}"},
            {"type":"function_call_output","call_id":"a","output":"clean"},
            {"type":"function_call_output","call_id":"b","output":"src"}
        ]);
        for provider in ["opencode", "openai", "deepseek", ""] {
            let body = build_body_for_provider(&request, false, provider);
            let messages = body["messages"].as_array().unwrap();
            assert_eq!(
                messages[2]["tool_calls"].as_array().unwrap().len(),
                2,
                "{provider}"
            );
            assert_eq!(messages[2]["tool_calls"][0]["id"], "a");
            assert_eq!(messages[2]["tool_calls"][1]["id"], "b");
            tool_call_ids_are_declared_before_use(&body);
        }
    }

    #[test]
    fn text_and_tool_calls_share_one_assistant_message_for_opencode_go() {
        // A single assistant turn that produced both text and tool_calls must not
        // become two consecutive assistant messages — Go's stricter upstream
        // rejects that. They should be folded into one message with both fields.
        let mut request = req();
        request.input = json!([
            {"role":"user","content":[{"type":"input_text","text":"go"}]},
            {"role":"assistant","content":[{"type":"output_text","text":"I'll check."}]},
            {"type":"function_call","call_id":"a","name":"list_dir","arguments":"{}"},
            {"type":"function_call_output","call_id":"a","output":"src"}
        ]);
        for pid in ["opencode", ""] {
            let body = build_body_for_provider(&request, false, pid);
            let messages = body["messages"].as_array().unwrap();
            // System is first if instructions present, so find assistant nodes.
            let assistants: Vec<_> = messages
                .iter()
                .filter(|m| m["role"] == "assistant")
                .collect();
            assert!(
                !assistants.is_empty(),
                "must have assistant message for {pid}"
            );
            // The first assistant after user should have both text and tool_calls merged.
            let merged = &assistants[0];
            assert_eq!(
                merged["content"], "I'll check.",
                "content must survive for {pid}"
            );
            assert_eq!(
                merged["tool_calls"].as_array().unwrap().len(),
                1,
                "text and tool_calls must be merged for {pid}"
            );
            tool_call_ids_are_declared_before_use(&body);
            // One model turn must stay one assistant message: text and its
            // tool_calls merged, never split into a back-to-back pair. A tool
            // result legitimately ends the run and starts a new turn.
            let mut last_was_assistant = false;
            for m in messages {
                let is_assistant = m["role"] == "assistant";
                let has_tools = !m["tool_calls"].is_null();
                assert!(
                    !(is_assistant && last_was_assistant && has_tools),
                    "back-to-back assistant messages with tool_calls for {pid}: {body:#}"
                );
                last_was_assistant = is_assistant;
            }
        }
    }

    #[test]
    fn tool_calls_and_results_stay_paired_for_zero_one_and_sequential_calls() {
        // Zero tool calls: nothing but the plain turns.
        let mut request = req();
        request.input = json!([
            {"role":"user","content":[{"type":"input_text","text":"hi"}]},
            {"role":"assistant","content":[{"type":"output_text","text":"hello"}]}
        ]);
        let body = build_body_for_provider(&request, false, "opencode");
        let messages = body["messages"].as_array().unwrap();
        assert!(messages.iter().all(|m| m["tool_calls"].is_null()));
        tool_call_ids_are_declared_before_use(&body);

        // One call, and separately a sequential call/result/call/result run —
        // each result must still follow the turn that declared its id.
        request.input = json!([
            {"role":"user","content":[{"type":"input_text","text":"go"}]},
            {"type":"function_call","call_id":"a","name":"read","arguments":"{}"},
            {"type":"function_call_output","call_id":"a","output":"1"},
            {"type":"function_call","call_id":"b","name":"read","arguments":"{}"},
            {"type":"function_call_output","call_id":"b","output":"2"}
        ]);
        let body = build_body_for_provider(&request, false, "opencode");
        tool_call_ids_are_declared_before_use(&body);
        // [0]=system, [1]=user, [2]=assistant(a), [3]=tool a, [4]=assistant(b), [5]=tool b
        assert_eq!(
            body["messages"][2]["tool_calls"].as_array().unwrap().len(),
            1
        );
        assert_eq!(
            body["messages"][4]["tool_calls"].as_array().unwrap().len(),
            1
        );
    }

    /// A request whose history carries a screenshot, as any session that once
    /// used `look`/auto-attach replays on every later turn.
    fn req_with_image() -> ResponseRequest {
        let mut r = req();
        r.input = json!([crate::api::types::user_multimodal_item(
            "what is this",
            &[("input_image", "image_url", "data:image/png;base64,AAAA")],
        )]);
        r
    }

    #[test]
    fn image_parts_are_detected_and_mapped_when_the_endpoint_supports_them() {
        let request = req_with_image();
        assert!(request_has_media(&request));
        assert!(!request_has_media(&req()));

        let body = build_body_opts(&request, false, "", "", false);
        let parts = body["messages"][1]["content"].as_array().unwrap();
        assert_eq!(parts[0]["type"], "text");
        assert_eq!(parts[1]["type"], "image_url");
    }

    #[test]
    fn drop_media_replaces_images_with_a_text_marker() {
        let body = build_body_opts(&req_with_image(), false, "", "", true);
        let content = body["messages"][1]["content"].as_str().unwrap();
        assert!(content.starts_with("what is this"));
        assert!(content.contains(MEDIA_DROPPED));
        // Crucially: no content-parts array survives for a text-only server.
        assert!(body["messages"][1]["content"].is_string());
        assert!(!body.to_string().contains("image_url"));
    }

    #[test]
    fn media_unsupported_errors_are_recognised_across_runtimes() {
        // llama.cpp / llama-server without an mmproj — the exact 500 body.
        assert!(is_media_unsupported_error(
            "image input is not supported - hint: if this is unexpected, you may need to provide the mmproj"
        ));
        assert!(is_media_unsupported_error(
            "This model does not support image input."
        ));
        assert!(is_media_unsupported_error("multimodal input unsupported"));
        // Unrelated failures must not trigger an attachment-stripping retry.
        assert!(!is_media_unsupported_error("context length exceeded"));
        assert!(!is_media_unsupported_error("rate limit reached"));
        assert!(!is_media_unsupported_error("failed to load image"));
    }

    #[test]
    fn kimi_body_enables_thinking_and_repairs_enum_only_tool_properties() {
        let mut request = req();
        request.tools.as_mut().unwrap()[0].parameters = Some(json!({
            "type": "object",
            "properties": {
                "mode": {"enum": ["fast", "safe"]},
                "options": {"properties": {"confirm": {"enum": [true, false]}}}
            }
        }));
        request.reasoning = Some(crate::api::types::ReasoningConfig {
            effort: Some("high".into()),
            summary: Some("auto".into()),
        });

        let body = build_body_for_provider(&request, true, "kimi");
        assert_eq!(body["thinking"]["type"], "enabled");
        assert_eq!(
            body["tools"][0]["function"]["parameters"]["properties"]["mode"]["type"],
            "string"
        );
        assert_eq!(
            body["tools"][0]["function"]["parameters"]["properties"]["options"]["type"],
            "object"
        );
        assert_eq!(
            body["tools"][0]["function"]["parameters"]["properties"]["options"]["properties"]
                ["confirm"]["type"],
            "boolean"
        );
    }

    #[test]
    fn parse_completion_yields_text_and_calls() {
        let v = json!({
            "id":"r1","model":"gpt-x",
            "choices":[{"message":{
                "content":"hello",
                "tool_calls":[{"id":"c9","type":"function","function":{"name":"read_file","arguments":"{\"path\":\"a\"}"}}]
            }}],
            "usage":{"prompt_tokens":10,"completion_tokens":5,"total_tokens":15}
        });
        let resp = to_api_response(parse_completion(&v)).unwrap();
        assert_eq!(resp.output_text(), "hello");
        let calls = resp.function_calls();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].name, "read_file");
        assert_eq!(calls[0].call_id, "c9");
        assert_eq!(resp.usage.as_ref().unwrap().input_tokens, 10);
    }

    /// finish_reason: "length" (max_tokens truncation) must map to status
    /// "length" so the agent loop's truncation guard can detect it — the whole
    /// v0.25.1 continuation harness hangs off this mapping.
    #[test]
    fn finish_reason_length_maps_to_status_length() {
        let v = json!({
            "id":"r1","model":"gpt-x",
            "choices":[{"finish_reason":"length","message":{"content":"partial answer that was cut"}}],
            "usage":{"prompt_tokens":10,"completion_tokens":5,"total_tokens":15}
        });
        let parsed = parse_completion(&v);
        assert_eq!(
            parsed.get("status").and_then(|s| s.as_str()),
            Some("length"),
            "truncated completion must carry status=length"
        );
        // A normal stop must NOT look truncated.
        let ok = json!({
            "id":"r2","model":"gpt-x",
            "choices":[{"finish_reason":"stop","message":{"content":"done"}}]
        });
        assert_eq!(
            parse_completion(&ok).get("status").and_then(|s| s.as_str()),
            Some("completed")
        );
    }

    /// Upstream OpenCode #43813/#43892 parity: `network_error` and
    /// unrecognized finish reasons must NOT map to "completed" — that ended
    /// runs mid-answer (the ox-alpha mid-run stop). They map to distinct
    /// statuses the agent loop continues on.
    #[test]
    fn unknown_and_network_error_finish_reasons_do_not_read_completed() {
        let mk = |fr: &str| {
            json!({
                "id":"r","model":"m",
                "choices":[{"finish_reason":fr,"message":{"content":"partial"}}]
            })
        };
        assert_eq!(
            parse_completion(&mk("network_error"))
                .get("status")
                .and_then(|s| s.as_str()),
            Some("network_error")
        );
        assert_eq!(
            parse_completion(&mk("weird_new_reason"))
                .get("status")
                .and_then(|s| s.as_str()),
            Some("unknown")
        );
        // Real stops still read as completed.
        for fr in [
            "stop",
            "end_turn",
            "tool_calls",
            "tool_use",
            "function_call",
        ] {
            assert_eq!(
                parse_completion(&mk(fr))
                    .get("status")
                    .and_then(|s| s.as_str()),
                Some("completed"),
                "{fr} is a legitimate stop"
            );
        }
    }

    #[test]
    fn streaming_accumulates_content_and_tool_args() {
        let mut acc = StreamAccumulator::default();
        acc.push(&json!({"id":"r","model":"m","choices":[{"delta":{"content":"He"}}]}));
        acc.push(&json!({"choices":[{"delta":{"content":"llo"}}]}));
        acc.push(&json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"c1","function":{"name":"grep","arguments":"{\"p\":"}}]}}]}));
        acc.push(&json!({"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"\"x\"}"}}]}}]}));
        acc.push(&json!({"usage":{"prompt_tokens":3,"completion_tokens":4,"total_tokens":7}}));
        let resp = to_api_response(acc.finish()).unwrap();
        assert_eq!(resp.output_text(), "Hello");
        let calls = resp.function_calls();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].name, "grep");
        assert_eq!(calls[0].arguments, "{\"p\":\"x\"}");
        assert_eq!(resp.usage.as_ref().unwrap().output_tokens, 4);
    }

    /// A gateway that numbers every parallel call 0 (and one sending an
    /// absurd index) must still yield one call per id, with each id-less
    /// fragment on the call its index last opened.
    #[test]
    fn a_reused_or_absurd_index_keeps_calls_apart() {
        let mut acc = StreamAccumulator::default();
        acc.push(&json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"c1","function":{"name":"grep","arguments":"{\"p\":"}}]}}]}));
        acc.push(&json!({"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"\"a\"}"}}]}}]}));
        acc.push(&json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"c2","function":{"name":"grep","arguments":"{\"p\":"}}]}}]}));
        acc.push(&json!({"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"\"b\"}"}}]}}]}));
        acc.push(&json!({"choices":[{"delta":{"tool_calls":[{"index":4294967295u64,"id":"c3","function":{"name":"ls","arguments":"{}"}}]}}]}));
        let resp = to_api_response(acc.finish()).unwrap();
        let calls = resp.function_calls();
        assert_eq!(calls.len(), 3);
        assert_eq!(calls[0].arguments, "{\"p\":\"a\"}");
        assert_eq!(calls[1].arguments, "{\"p\":\"b\"}");
        assert_eq!(calls[2].name, "ls");
    }

    /// Parallel tool calls streamed without an `index` field (some gateways,
    /// OpenCode among them, omit it): each new call id must open its own slot
    /// instead of concatenating every argument fragment into call #1.
    #[test]
    fn streaming_tool_calls_split_by_id_when_index_is_missing() {
        let mut acc = StreamAccumulator::default();
        acc.push(&json!({"choices":[{"delta":{"tool_calls":[
            {"id":"c1","function":{"name":"grep","arguments":"{\"p\":"}}]}}]}));
        acc.push(&json!({"choices":[{"delta":{"tool_calls":[
            {"function":{"arguments":"\"x\"}"}}]}}]}));
        acc.push(&json!({"choices":[{"delta":{"tool_calls":[
            {"id":"c2","function":{"name":"read","arguments":"{\"f\":"}}]}}]}));
        acc.push(&json!({"choices":[{"delta":{"tool_calls":[
            {"function":{"arguments":"\"a\"}"}}]}}]}));
        let resp = to_api_response(acc.finish()).unwrap();
        let calls = resp.function_calls();
        assert_eq!(calls.len(), 2, "each call id needs its own slot");
        assert_eq!(calls[0].call_id, "c1");
        assert_eq!(calls[0].arguments, "{\"p\":\"x\"}");
        assert_eq!(calls[1].call_id, "c2");
        assert_eq!(calls[1].arguments, "{\"f\":\"a\"}");
    }

    // ── local reasoning models ───────────────────────────────────────────

    fn drain(acc: &mut StreamAccumulator, chunks: &[&str]) -> (String, String) {
        let (mut text, mut reasoning) = (String::new(), String::new());
        for c in chunks {
            for d in acc.push(&json!({"choices":[{"delta":{"content": c}}]})) {
                match d {
                    ChatDelta::Text(t) => text.push_str(&t),
                    ChatDelta::Reasoning(t) => reasoning.push_str(&t),
                }
            }
        }
        (text, reasoning)
    }

    #[test]
    fn inline_think_blocks_are_routed_to_reasoning_not_the_answer() {
        let mut acc = StreamAccumulator::default();
        let (text, reasoning) = drain(
            &mut acc,
            &[
                "<think>let me check",
                " the tests</think>",
                "The answer is 42.",
            ],
        );
        assert_eq!(reasoning, "let me check the tests");
        assert_eq!(text, "The answer is 42.");
        let resp = to_api_response(acc.finish()).unwrap();
        assert_eq!(
            resp.output_text(),
            "The answer is 42.",
            "the scratchpad must never reach the transcript"
        );
    }

    /// The marker can be split across SSE frames — the classic way a naive
    /// implementation leaks `<thi` into the answer.
    #[test]
    fn think_markers_split_across_chunks_still_parse() {
        let mut acc = StreamAccumulator::default();
        let (text, reasoning) = drain(&mut acc, &["<th", "ink>hmm</thi", "nk>done"]);
        assert_eq!(reasoning, "hmm");
        assert_eq!(text, "done");
    }

    /// Text that merely *starts* like a marker must not be swallowed.
    #[test]
    fn a_lone_angle_bracket_is_not_held_hostage() {
        let mut acc = StreamAccumulator::default();
        let (text, _) = drain(&mut acc, &["a < b and c > d"]);
        assert_eq!(text, "a < b and c > d");
    }

    #[test]
    fn an_unterminated_think_block_does_not_leak_on_flush() {
        let mut acc = StreamAccumulator::default();
        let (text, reasoning) = drain(&mut acc, &["<think>cut off mid-thou"]);
        assert_eq!(text, "");
        assert_eq!(reasoning, "cut off mid-thou");
        let resp = to_api_response(acc.finish()).unwrap();
        assert_eq!(
            resp.output_text(),
            "",
            "truncated thinking is not an answer"
        );
        assert!(acc.reasoning.contains("cut off"));
    }

    /// DeepSeek/vLLM/LM Studio use a dedicated field; OpenRouter spells it
    /// `reasoning`. Both must reach the thinking cell.
    #[test]
    fn dedicated_reasoning_fields_are_recognised() {
        for key in ["reasoning_content", "reasoning"] {
            let mut acc = StreamAccumulator::default();
            let out = acc.push(&json!({"choices":[{"delta":{ key: "weighing options" }}]}));
            assert_eq!(
                out,
                vec![ChatDelta::Reasoning("weighing options".into())],
                "{key} must be surfaced as reasoning"
            );
            let out = acc.push(&json!({"choices":[{"delta":{"content":"ok"}}]}));
            assert_eq!(out, vec![ChatDelta::Text("ok".into())]);
            assert_eq!(acc.reasoning, "weighing options");
        }
    }

    #[test]
    fn non_streamed_completions_are_stripped_too() {
        let v = json!({
            "id": "r", "model": "m",
            "choices": [{"message": {"content": "<think>plan</think>Final answer."}}]
        });
        let resp = to_api_response(parse_completion(&v)).unwrap();
        assert_eq!(resp.output_text(), "Final answer.");

        let (reasoning, answer) = split_think("<think>a</think>b<think>c</think>d");
        assert_eq!(reasoning, "ac", "every block is collected");
        assert_eq!(answer, "bd");

        // Content with no markers is returned untouched.
        assert_eq!(
            split_think("just an answer"),
            (String::new(), "just an answer".into())
        );
    }
}

#[cfg(test)]
mod tool_choice_tests {
    use super::*;
    use crate::api::types::ToolDef;

    fn req_with_choice(choice: Option<&str>) -> ResponseRequest {
        ResponseRequest {
            model: "m".into(),
            input: json!([{"role":"user","content":[{"type":"input_text","text":"hi"}]}]),
            instructions: None,
            tools: Some(vec![ToolDef {
                type_: "function".into(),
                name: "grep".into(),
                description: Some("search".into()),
                parameters: None,
            }]),
            tool_choice: choice.map(|s| s.to_string()),
            store: None,
            include: None,
            reasoning: None,
            stream: None,
            parallel_tool_calls: None,
            prompt_cache_key: None,
            max_output_tokens: None,
        }
    }

    /// The turn loop's only recovery from an empty, tool-less reply is to retry
    /// with `tool_choice: "required"`. Hardcoding "auto" made that retry a
    /// byte-identical request, so the model returned the same nothing and the
    /// run ended reporting success.
    #[test]
    fn required_tool_choice_reaches_the_wire() {
        let body = build_body(&req_with_choice(Some("required")), false);
        assert_eq!(body["tool_choice"], "required");
    }

    /// Providers that never set it must be byte-identical to before.
    #[test]
    fn absent_tool_choice_still_defaults_to_auto() {
        assert_eq!(
            build_body(&req_with_choice(None), false)["tool_choice"],
            "auto"
        );
        assert_eq!(
            build_body(&req_with_choice(Some("")), false)["tool_choice"],
            "auto"
        );
    }

    /// Cached-token reporting was dropped in the shared usage remap, so every
    /// provider reporting a cache hit showed 0 and was priced at full rate.
    #[test]
    fn cached_tokens_survive_the_usage_remap() {
        let usage = json!({
            "prompt_tokens": 1000,
            "completion_tokens": 50,
            "total_tokens": 1050,
            "prompt_tokens_details": { "cached_tokens": 900 },
        });
        let v =
            build_response_value_with_status(Some("id"), Some("m"), "hi", &[], Some(&usage), None);
        assert_eq!(v["usage"]["input_tokens"], 1000);
        assert_eq!(v["usage"]["input_tokens_details"]["cached_tokens"], 900);
    }

    #[test]
    fn deepseek_cache_hits_and_misses_become_standard_usage() {
        let raw = json!({
            "id": "deepseek-1",
            "model": "deepseek-chat",
            "choices": [{"message": {"content": "ok"}, "finish_reason": "stop"}],
            "usage": {
                "prompt_cache_hit_tokens": 80,
                "prompt_cache_miss_tokens": 20,
                "completion_tokens": 5,
                "total_tokens": 105
            }
        });
        let shaped = parse_completion(&raw);
        assert_eq!(shaped["usage"]["input_tokens"], 100);
        assert_eq!(shaped["usage"]["input_tokens_details"]["cached_tokens"], 80);
    }

    #[test]
    fn kimi_reasoning_content_replays_with_its_tool_call() {
        let raw = json!({
            "choices": [{"message": {
                "content": null,
                "reasoning_content": "Need a search.",
                "tool_calls": [{"id": "call_1", "function": {"name": "search", "arguments": "{}"}}]
            }}]
        });
        let response = to_api_response(parse_completion(&raw)).expect("map response");
        let replay = crate::api::types::replay_output_items(&response.output);
        let mut request = req_with_choice(None);
        request.input = Value::Array(replay);
        let body = build_body_for_provider(&request, false, "kimi");
        let assistant = body["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|message| message["role"] == "assistant")
            .expect("assistant replay");
        assert_eq!(assistant["reasoning_content"], "Need a search.");
        assert_eq!(assistant["tool_calls"][0]["id"], "call_1");
    }

    /// Ultramarine rejects unknown fields and `developer` messages with 400
    /// and reads reasoning depth from the top-level Chat Completions field,
    /// so the body carries `reasoning_effort`, a `system` message, and the
    /// tool-call turn's `reasoning_content` as its docs' recipe asks.
    #[test]
    fn paperinstruments_sends_effort_on_the_top_level_field_and_replays_reasoning() {
        let raw = json!({
            "choices": [{"message": {
                "content": null,
                "reasoning_content": "Need the workbook.",
                "tool_calls": [{"id": "call_1", "function": {"name": "read_file", "arguments": "{}"}}]
            }}]
        });
        let response = to_api_response(parse_completion(&raw)).expect("map response");
        let replay = crate::api::types::replay_output_items(&response.output);
        let mut request = req_with_choice(None);
        request.instructions = Some("Be brief.".into());
        request.input = Value::Array(replay);
        request.reasoning = Some(crate::api::types::ReasoningConfig {
            effort: Some("high".into()),
            summary: None,
        });
        let body = build_body_for_provider(&request, false, "paperinstruments");
        assert_eq!(body["reasoning_effort"], "high");
        assert!(
            body.get("reasoning").is_none(),
            "no nested reasoning object"
        );
        let messages = body["messages"].as_array().unwrap();
        assert_eq!(messages[0]["role"], "system");
        let assistant = messages
            .iter()
            .find(|message| message["role"] == "assistant")
            .expect("assistant replay");
        assert_eq!(assistant["reasoning_content"], "Need the workbook.");

        // Without an effort the field stays off the wire and the API's own
        // default (`max`) applies, instead of an empty string it would 400 on.
        request.reasoning = None;
        let body = build_body_for_provider(&request, false, "paperinstruments");
        assert!(body.get("reasoning_effort").is_none());
    }

    /// The Gemini API's OpenAI-compatible host maps `reasoning_effort` onto
    /// Gemini's thinking level. Failure modes: effort silently dropped (the
    /// old behavior), `none` sent to a model that cannot turn thinking off.
    #[test]
    fn google_sends_reasoning_effort_but_never_none() {
        let mut request = req_with_choice(None);
        request.model = "gemini-4-hydrogen".into();
        request.reasoning = Some(crate::api::types::ReasoningConfig {
            effort: Some("xhigh".into()),
            summary: None,
        });
        let body = build_body_for_provider(&request, false, "google");
        assert_eq!(body["reasoning_effort"], "xhigh");

        request.reasoning = Some(crate::api::types::ReasoningConfig {
            effort: Some("none".into()),
            summary: None,
        });
        let body = build_body_for_provider(&request, false, "google");
        assert!(body.get("reasoning_effort").is_none());
    }

    /// Vertex (a gcloud sign-in on `google`) names models `google/<id>` and
    /// documents effort only to `high`. Failure modes: a bare id Vertex
    /// cannot resolve, a doubled prefix, an undocumented `xhigh`.
    #[test]
    fn vertex_route_prefixes_the_model_and_caps_effort() {
        let base =
            "https://aiplatform.googleapis.com/v1/projects/p/locations/global/endpoints/openapi";
        let mut request = req_with_choice(None);
        request.model = "gemini-4-hydrogen".into();
        request.reasoning = Some(crate::api::types::ReasoningConfig {
            effort: Some("xhigh".into()),
            summary: None,
        });
        let body = build_body_opts(&request, false, "google", base, false);
        assert_eq!(body["model"], "google/gemini-4-hydrogen");
        assert_eq!(body["reasoning_effort"], "high");
        request.model = "google/gemini-3.8-flash".into();
        let body = build_body_opts(&request, false, "google", base, false);
        assert_eq!(body["model"], "google/gemini-3.8-flash");
    }

    /// Morph's two effort fields: the DeepSeek snapshots read the top-level
    /// `reasoning_effort`, GLM and Kimi the nested `reasoning.effort`. The
    /// DeepSeek ids carry no "deepseek" in them, so the thinking-mode replay and
    /// the auto-only tool_choice have to key on the Morph id as well.
    #[test]
    fn morph_routes_effort_by_model_family_and_keeps_deepseek_rules() {
        let raw = json!({
            "choices": [{"message": {
                "content": null,
                "reasoning_content": "Need the file.",
                "tool_calls": [{"id": "call_1", "function": {"name": "read_file", "arguments": "{}"}}]
            }}]
        });
        let response = to_api_response(parse_completion(&raw)).expect("map response");
        let mut request = req_with_choice(Some("required"));
        request.input = Value::Array(crate::api::types::replay_output_items(&response.output));
        request.reasoning = Some(crate::api::types::ReasoningConfig {
            effort: Some("high".into()),
            summary: None,
        });

        request.model = "morph-dsv41flash-1017".into();
        let body = build_body_for_provider(&request, false, "morph");
        assert_eq!(body["reasoning_effort"], "high");
        assert!(body.get("reasoning").is_none());
        assert_eq!(
            body["tool_choice"], "auto",
            "DeepSeek thinking takes auto only"
        );
        let assistant = body["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|message| message["role"] == "assistant")
            .expect("assistant replay");
        assert_eq!(assistant["reasoning_content"], "Need the file.");

        request.model = "morph-glm53-744b".into();
        let body = build_body_for_provider(&request, false, "morph");
        assert_eq!(body["reasoning"]["effort"], "high");
        assert!(body.get("reasoning_effort").is_none());
        assert_eq!(body["tool_choice"], "required");
    }

    /// DeepSeek thinking mode 400s with "The `reasoning_content` in the
    /// thinking mode must be passed back to the API." unless the assistant
    /// tool-call turn replays WITH its reasoning_content (observed live on
    /// Command Code routing deepseek/deepseek-v4.1-flash). Command Code and
    /// direct deepseek both need the kimi-style replay.
    #[test]
    fn deepseek_thinking_reasoning_content_replays_with_its_tool_call() {
        let raw = json!({
            "choices": [{"message": {
                "content": null,
                "reasoning_content": "Need a search.",
                "tool_calls": [{"id": "call_1", "function": {"name": "search", "arguments": "{}"}}]
            }}]
        });
        for provider in ["deepseek", "commandcode"] {
            let response = to_api_response(parse_completion(&raw)).expect("map response");
            let replay = crate::api::types::replay_output_items(&response.output);
            let mut request = req_with_choice(None);
            request.model = "deepseek/deepseek-v4.1-flash".into();
            request.input = Value::Array(replay);
            let body = build_body_for_provider(&request, false, provider);
            let assistant = body["messages"]
                .as_array()
                .unwrap()
                .iter()
                .find(|message| message["role"] == "assistant")
                .unwrap_or_else(|| panic!("{provider}: assistant replay missing"));
            assert_eq!(
                assistant["reasoning_content"], "Need a search.",
                "{provider}: tool-call turn must carry reasoning_content"
            );
            assert_eq!(assistant["tool_calls"][0]["id"], "call_1");
        }
    }

    /// Streaming variant of the same repro: the TUI runs the stream
    /// accumulator, so the replay must carry reasoning_content there too -
    /// a gap here is invisible to the non-streaming tests above.
    #[test]
    fn deepseek_streaming_reasoning_content_replays_with_its_tool_call() {
        use crate::api::chat::StreamAccumulator;
        let mut acc = StreamAccumulator::default();
        for frame in [
            r#"{"choices":[{"delta":{"reasoning_content":"Need a search."}}]}"#,
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_1","function":{"name":"search","arguments":"{}"}}]}}]}"#,
            r#"{"choices":[{"delta":{},"finish_reason":"tool_calls"}]}"#,
        ] {
            let v: Value = serde_json::from_str(frame).unwrap();
            let _ = acc.push(&v);
        }
        let shaped = acc.finish();
        let response = to_api_response(shaped).expect("stream response maps");
        let replay = crate::api::types::replay_output_items(&response.output);
        let mut request = req_with_choice(None);
        request.model = "deepseek/deepseek-v4.1-flash".into();
        request.input = Value::Array(replay);
        for provider in ["commandcode", "deepseek"] {
            let body = build_body_for_provider(&request, false, provider);
            let assistant = body["messages"]
                .as_array()
                .unwrap()
                .iter()
                .find(|m| m["role"] == "assistant")
                .unwrap_or_else(|| panic!("{provider}: assistant replay missing"));
            assert_eq!(
                assistant["reasoning_content"], "Need a search.",
                "{provider}: streaming tool-call turn must carry reasoning_content"
            );
            assert_eq!(assistant["tool_calls"][0]["id"], "call_1");
        }
    }

    /// THE ACTUAL LIVE FAILURE (session 5b30168a, dsv4.1-flash via Command
    /// Code): a turn with reasoning AND text AND tool calls used to parse into
    /// TWO message items - reasoning on an empty one, text on the next - so
    /// the tool_calls folded onto the text message while the reasoning was
    /// stranded upstream of it. The parse must keep them on ONE message.
    /// A delta carrying both spellings appended the same text twice, and an
    /// empty `usage: {}` frame could overwrite real usage.
    #[test]
    fn both_reasoning_spellings_do_not_duplicate_and_empty_usage_is_ignored() {
        let mut acc = StreamAccumulator::default();
        acc.push(
            &json!({"usage": {"prompt_tokens": 11, "completion_tokens": 2, "total_tokens": 13}}),
        );
        acc.push(&json!({"usage": {}}));
        acc.push(&json!({"choices": [{"delta": {
            "reasoning_content": "first",
            "reasoning": "first"
        }}]}));
        acc.push(&json!({"choices": [{"delta": {"reasoning": "second"}}]}));
        assert_eq!(acc.reasoning, "firstsecond", "no duplicated reasoning text");
        let usage = acc.usage.clone().unwrap_or_default();
        assert_eq!(
            usage.get("prompt_tokens").and_then(|v| v.as_u64()),
            Some(11),
            "an empty usage frame must not wipe the real one: {usage}"
        );
    }

    #[test]
    fn parse_merges_reasoning_into_the_text_message_of_a_tool_call_turn() {
        let raw = json!({
            "choices": [{"message": {
                "content": "Let me check that.",
                "reasoning_content": "Need a search.",
                "tool_calls": [{"id": "call_1", "function": {"name": "search", "arguments": "{}"}}]
            }}]
        });
        let response = to_api_response(parse_completion(&raw)).expect("map response");
        let messages: Vec<Value> = response
            .output
            .iter()
            .filter_map(|i| serde_json::to_value(i).ok())
            .filter(|i| i.get("role").and_then(|r| r.as_str()) == Some("assistant"))
            .collect();
        assert_eq!(
            messages.len(),
            1,
            "one assistant message, not a reasoning-only carrier + text pair"
        );
        assert_eq!(messages[0]["reasoning_content"], "Need a search.");
        // Streaming must merge identically.
        use crate::api::chat::StreamAccumulator;
        let mut acc = StreamAccumulator::default();
        for frame in [
            r#"{"choices":[{"delta":{"reasoning_content":"Need a search."}}]}"#,
            r#"{"choices":[{"delta":{"content":"Let me check that."}}]}"#,
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_1","function":{"name":"search","arguments":"{}"}}]}}]}"#,
        ] {
            let v: Value = serde_json::from_str(frame).unwrap();
            let _ = acc.push(&v);
        }
        let response = to_api_response(acc.finish()).expect("stream maps");
        let messages: Vec<Value> = response
            .output
            .iter()
            .filter_map(|i| serde_json::to_value(i).ok())
            .filter(|i| i.get("role").and_then(|r| r.as_str()) == Some("assistant"))
            .collect();
        assert_eq!(messages.len(), 1, "streaming: single merged message");
        assert_eq!(messages[0]["reasoning_content"], "Need a search.");
        assert_eq!(messages[0]["content"][0]["text"], "Let me check that.");
    }

    /// Sessions stored BEFORE the parse fix carry the split shape (empty
    /// reasoning-message + text-message). The deepseek/commandcode mapping
    /// must splice them so the tool-call turn goes out as ONE assistant
    /// message carrying text + reasoning_content + tool_calls.
    #[test]
    fn deepseek_splices_stored_split_reasoning_history() {
        let mut request = req_with_choice(None);
        request.model = "deepseek/deepseek-v4.1-flash".into();
        request.input = json!([
            {"role": "user", "content": [{"type": "input_text", "text": "go"}]},
            {"role": "assistant", "content": [], "reasoning_content": "Need a search."},
            {"role": "assistant", "content": [
                {"type": "output_text", "text": "Let me check that."}],
             "reasoning_content": null},
            {"type": "function_call", "call_id": "call_1", "name": "search", "arguments": "{}"},
            {"type": "function_call_output", "call_id": "call_1", "output": "results"},
        ]);
        for provider in ["deepseek", "commandcode"] {
            let body = build_body_for_provider(&request, false, provider);
            let messages = body["messages"].as_array().unwrap();
            let assistants: Vec<&Value> = messages
                .iter()
                .filter(|m| m["role"] == "assistant")
                .collect();
            assert_eq!(assistants.len(), 1, "{provider}: split messages spliced");
            assert_eq!(assistants[0]["content"], "Let me check that.", "{provider}");
            assert_eq!(
                assistants[0]["reasoning_content"], "Need a search.",
                "{provider}: reasoning must ride the tool-call message"
            );
            assert_eq!(assistants[0]["tool_calls"][0]["id"], "call_1", "{provider}");
        }
    }

    /// Live subagent failure (session 5b30168a item 65): the empty-turn
    /// recovery retried with `tool_choice: "required"` and DeepSeek thinking
    /// mode rejected it - "Thinking mode does not support this tool_choice".
    /// deepseek/commandcode must clamp to "auto"; other providers keep the
    /// forced form (the recovery depends on it elsewhere).
    #[test]
    fn deepseek_thinking_clamps_required_tool_choice_to_auto() {
        let mut request = req_with_choice(Some("required"));
        request.model = "deepseek/deepseek-v4.1-flash".into();
        let body = build_body_for_provider(&request, false, "deepseek");
        assert_eq!(
            body["tool_choice"], "auto",
            "deepseek thinking rejects required"
        );
        let body = build_body_for_provider(&request, false, "commandcode");
        assert_eq!(
            body["tool_choice"], "auto",
            "commandcode routes to deepseek"
        );
        // Other providers with a NON-deepseek model keep the forced form
        // (the clamp is model-keyed, not provider-keyed).
        let plain = req_with_choice(Some("required"));
        let body = build_body_for_provider(&plain, false, "openai-cc");
        assert_eq!(body["tool_choice"], "required");
        let body = build_body_for_provider(&plain, false, "kimi");
        assert_eq!(body["tool_choice"], "required");
    }

    /// Session 5b30168a items 1-3: tool-call turns stored before reasoning
    /// capture have NO reasoning_content anywhere. In a conversation that is
    /// demonstrably thinking (reasoning present on a later turn), the field
    /// must be synthesized on tool-call turns or DeepSeek 400s forever on
    /// that session. Non-thinking conversations keep it absent.
    #[test]
    fn deepseek_synthesizes_reasoning_on_poisoned_tool_call_turns() {
        let mut request = req_with_choice(None);
        request.model = "deepseek/deepseek-v4.1-flash".into();
        // Thinking conversation: turn 1 poisoned (no reasoning stored),
        // turn 2 carries reasoning (proves thinking mode).
        request.input = json!([
            {"role": "user", "content": [{"type": "input_text", "text": "audit"}]},
            {"role": "assistant", "content": [
                {"type": "output_text", "text": "orienting"}],
             "reasoning_content": null},
            {"type": "function_call", "call_id": "c1", "name": "list_dir", "arguments": "{}"},
            {"type": "function_call_output", "call_id": "c1", "output": "files"},
            {"role": "assistant", "content": [], "reasoning_content": "Need a search."},
            {"role": "assistant", "content": [
                {"type": "output_text", "text": "reading files"}]},
            {"type": "function_call", "call_id": "c2", "name": "grep", "arguments": "{}"},
            {"type": "function_call_output", "call_id": "c2", "output": "hits"},
        ]);
        let body = build_body_for_provider(&request, false, "commandcode");
        let assistants: Vec<&Value> = body["messages"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|m| m["role"] == "assistant")
            .collect();
        // Turn 1 folds to one assistant (poisoned, synthesized);
        // turn 2's carrier+text pair splices into one assistant.
        assert_eq!(assistants.len(), 2, "commandcode");
        // Poisoned turn: synthesized (empty) so the validator passes.
        assert_eq!(assistants[0]["reasoning_content"], "");
        assert!(assistants[0]["tool_calls"].is_array());
        assert_eq!(assistants[0]["content"], "orienting");
        // Spliced healthy turn: real reasoning rides the tool-call message.
        assert_eq!(assistants[1]["reasoning_content"], "Need a search.");
        assert_eq!(assistants[1]["content"], "reading files");

        // A non-thinking conversation (no reasoning anywhere) must NOT grow
        // the field - thinking is off and the model may not accept it.
        let mut plain = req_with_choice(None);
        plain.input = json!([
            {"role": "user", "content": [{"type": "input_text", "text": "go"}]},
            {"role": "assistant", "content": [
                {"type": "output_text", "text": "doing"}]},
            {"type": "function_call", "call_id": "c1", "name": "ls", "arguments": "{}"},
            {"type": "function_call_output", "call_id": "c1", "output": "x"},
        ]);
        let body = build_body_for_provider(&plain, false, "commandcode");
        let assistant = body["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["role"] == "assistant")
            .unwrap();
        assert!(
            assistant.get("reasoning_content").is_none(),
            "non-thinking conversation must keep reasoning_content absent"
        );
    }

    /// `reasoning_content` is only legal on the assistant message that carries
    /// tool_calls - text-only assistant turns must have it stripped for
    /// deepseek/commandcode (kimi/moonshot keep it, they tolerate the field).
    #[test]
    fn deepseek_strips_reasoning_content_from_text_only_assistant_turns() {
        let mut request = req_with_choice(None);
        request.input = json!([
            {"role": "user", "content": [{"type": "input_text", "text": "hi"}]},
            {"role": "assistant", "content": [
                {"type": "output_text", "text": "the answer"}],
             "reasoning_content": "thought about it"},
            {"role": "user", "content": [{"type": "input_text", "text": "more"}]},
        ]);
        for provider in ["deepseek", "commandcode"] {
            let body = build_body_for_provider(&request, false, provider);
            let assistants: Vec<&Value> = body["messages"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|m| m["role"] == "assistant")
                .collect();
            assert_eq!(assistants.len(), 1, "{provider}");
            assert!(
                assistants[0].get("reasoning_content").is_none(),
                "{provider}: text-only assistant turn must not carry reasoning_content"
            );
            assert_eq!(assistants[0]["content"], "the answer");
        }
        // kimi keeps it (documented to tolerate the field everywhere).
        let body = build_body_for_provider(&request, false, "kimi");
        let assistant = body["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["role"] == "assistant")
            .unwrap();
        assert_eq!(assistant["reasoning_content"], "thought about it");
    }

    #[test]
    fn output_cap_uses_compatible_field() {
        let mut request = req_with_choice(None);
        request.max_output_tokens = Some(321);
        assert_eq!(
            build_body_for_provider(&request, false, "openai")["max_completion_tokens"],
            321
        );
        assert_eq!(
            build_body_for_provider(&request, false, "ollama")["max_tokens"],
            321
        );
    }
}
