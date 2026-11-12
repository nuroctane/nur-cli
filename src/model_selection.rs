use crate::config::Config;

pub fn opencode_model_selection(id: &str) -> (String, &'static str) {
    crate::providers::normalize_opencode_selection(id)
}

pub fn apply(cfg: &mut Config, requested: &str) -> Result<String, String> {
    let requested = requested.trim();
    if requested.is_empty() || requested.len() > 4096 || requested.chars().any(char::is_control) {
        return Err("model id is empty or invalid".into());
    }
    cfg.scoped = None;
    cfg.route_pinned = true;
    let id = if cfg.provider == "opencode" {
        let (model, base_url) = opencode_model_selection(requested);
        cfg.base_url = base_url.to_string();
        model
    } else {
        requested.to_string()
    };
    let id = if cfg.provider == "anthropic" || cfg.base_url.contains("api.anthropic.com") {
        crate::api::anthropic::normalize_model_id(&id)
    } else if !cfg.provider.is_empty()
        && crate::providers::uses_catalog_host(&cfg.provider, &cfg.base_url)
    {
        crate::providers::normalize_model_for(&cfg.provider, &id)
    } else {
        id
    };
    cfg.model = id.clone();
    crate::pricing::maybe_apply_context_window(cfg);
    Ok(id)
}

pub fn save(before: &Config, after: &Config) -> Result<(), String> {
    crate::config_document::update(|document| {
        let table = document.as_table_mut();
        crate::config_document::set_value(table, "model", after.model.as_str().into())?;
        if before.base_url != after.base_url {
            crate::config_document::set_value(table, "base_url", after.base_url.as_str().into())?;
        }
        if before.context_window != after.context_window {
            let size = i64::try_from(after.context_window).map_err(|error| error.to_string())?;
            crate::config_document::set_value(table, "context_window", size.into())?;
        }
        Ok(())
    })
}
