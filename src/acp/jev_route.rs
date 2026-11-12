use clap::Parser;

pub async fn choose(
    connection: &agent_client_protocol::v1::ConnectionTo<agent_client_protocol::Client>,
    session_id: &agent_client_protocol::v1::schema::SessionId,
    cancel: &tokio_util::sync::CancellationToken,
) -> agent_client_protocol::Result<Option<String>> {
    use agent_client_protocol::v1::schema::EnumOption;
    let mut choices = vec![
        EnumOption::new("hosted", "TypeSafe hosted").description("Use the default hosted endpoint"),
        EnumOption::new("local", "Local bridge").description("Use the local bridge on port 8788"),
    ];
    choices.extend(
        crate::jev_catalog::engines()
            .iter()
            .filter(|engine| engine.is_hosted_systemone())
            .map(|engine| {
                EnumOption::new(format!("engine:{}", engine.id), &engine.name)
                    .description(engine.source.clone())
            }),
    );
    super::choice_picker::choose(
        connection,
        session_id,
        cancel,
        "jev",
        "a Jev engine",
        choices,
    )
    .await
    .map(|choice| {
        choice.map(|value| match value.as_str() {
            "hosted" => "use --hosted".to_string(),
            "local" => "use --port 8788".to_string(),
            _ => format!(
                "use --engine {}",
                value.strip_prefix("engine:").unwrap_or("")
            ),
        })
    })
}

pub fn select(
    argument: &str,
    current: &mut crate::config::TypesafeConfig,
) -> Result<String, String> {
    if argument.contains(['\'', '"']) {
        return Err(
            "Quoted arguments are not supported here; use `nur jev use` in the terminal for them."
                .into(),
        );
    }
    let args = ["nur", "jev"]
        .into_iter()
        .chain(argument.split_whitespace());
    let parsed = crate::cli::Cli::try_parse_from(args).map_err(|error| error.to_string())?;
    let Some(crate::cli::Commands::Jev {
        action:
            crate::cli::JevCmd::Use {
                port,
                hosted,
                engine,
                url,
                model,
                key_env,
            },
    }) = parsed.command
    else {
        return Err("Expected `jev use` options.".into());
    };
    let selected = engine
        .as_deref()
        .map(crate::jev_catalog::find)
        .transpose()
        .map_err(|error| error.to_string())?;
    if selected.is_some_and(|engine| engine.protocol != "systemone") {
        return Err("This engine needs a local translation bridge; start it with `nur jev start` in the terminal.".into());
    }
    let endpoint = if hosted {
        String::new()
    } else if url.is_some() || selected.is_some() {
        let raw = url
            .or_else(|| selected.and_then(|engine| engine.endpoint.clone()))
            .ok_or(
                "Supply the engine's native --url; private benchmark endpoints are never reused.",
            )?;
        let normalized = crate::typesafe::client::normalize_local_bridge_url(&raw)
            .ok_or("Empty Jev endpoint.")?;
        crate::typesafe::client::validate_endpoint(&normalized)?;
        normalized
    } else {
        format!("http://127.0.0.1:{port}/v1/systemone")
    };
    if let Some(slot) = &key_env {
        crate::typesafe::client::validate_key_env(slot)?;
    }
    let key_env = key_env
        .or_else(|| {
            selected
                .and_then(|engine| engine.key_env.clone())
                .filter(|env| std::env::var(env).is_ok_and(|value| !value.trim().is_empty()))
        })
        .unwrap_or_default();
    let credential_provider = selected
        .map(|engine| {
            engine
                .credential_provider
                .clone()
                .unwrap_or_else(|| format!("jev:{}", engine.id))
        })
        .unwrap_or_default();
    let model = model
        .or_else(|| selected.and_then(|engine| engine.model.clone()))
        .unwrap_or_default();
    crate::config_document::update(|document| {
        let section = document
            .as_table_mut()
            .entry("typesafe")
            .or_insert(toml_edit::table())
            .as_table_like_mut()
            .ok_or("typesafe configuration is not a table")?;
        if section
            .get("api_key")
            .and_then(|item| item.as_str())
            .is_some_and(|key| !key.trim().is_empty())
            || !current.api_key.trim().is_empty()
        {
            return Err("This configuration has a legacy inline Jev key. Run `nur jev use` in the terminal to move it securely before changing endpoints.".into());
        }
        crate::config_document::set_value(section, "enabled", true.into())?;
        crate::config_document::set_value(section, "base_url", endpoint.clone().into())?;
        crate::config_document::set_value(section, "model", model.clone().into())?;
        crate::config_document::set_value(section, "key_env", key_env.clone().into())?;
        crate::config_document::set_value(
            section,
            "credential_provider",
            credential_provider.clone().into(),
        )
    })?;
    current.enabled = true;
    current.base_url = endpoint.clone();
    current.model = model;
    current.key_env = key_env;
    current.credential_provider = credential_provider;
    crate::typesafe::client::invalidate_fallback_probe();
    Ok(if hosted {
        "Jev now uses the hosted endpoint.".into()
    } else {
        format!("Jev endpoint set to {endpoint}.")
    })
}
