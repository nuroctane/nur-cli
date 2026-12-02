mod ade;
mod agent;
mod api;
mod ast_grep;
mod auth;
mod bench;
mod bg_jobs;
mod bootstrap;
mod cache_io;
mod cli;
mod config;
mod config_document;
mod config_dump;
mod credential_seal;
mod dogwood;
mod ecosystem;
mod egaki;
mod enclave;
mod error;
mod fractal;
mod gateway;
mod gepa;
mod self_tune;
mod acp;
mod headless;
mod headroom;
mod jev_catalog;
mod jev_eval;
mod jev_local;
mod jev_resources;
mod layers;
mod ledger;
mod local;
mod lsp;
mod mcp_http;
mod mcp_oauth;
mod model_selection;
mod mcp_stdio;
mod monitors;
mod notifications;
mod oauth;
mod open_uri;
mod optmem;
mod penecho;
mod plugins;
mod pricing;
mod process_tree;
mod providers;
mod sandbox_os;
#[cfg(target_os = "linux")]
mod sandbox_linux;
mod sgrep;
mod secrets;
mod session_budget;
mod skills_market;
mod startup;
mod t3code;
mod terminal_browser;
mod terminal_image;
#[cfg(test)]
mod test_alloc;
mod theme;
mod tools;
mod tui;
mod typesafe;
mod usage;
mod worktree;

use agent::session::{print_sessions, Session};
use agent::{AgentEvent, AgentRunner, ApprovalDecision, PermissionMode, SharedMode};
use api::ApiClient;
use auth::{auth_status, login_interactive, logout, resolve_api_key, save_api_key};
use clap::Parser;
use cli::{AuthCmd, Cli, Commands};
use config::{load_config, Config};
use error::Result;
use std::collections::HashSet;
use std::io::Write as _;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use usage::{print_usage_summary, UsageTracker};

/// `nur auth pool add|list|clear`: extra keys a provider rotates through.
fn run_key_pool(action: &cli::PoolCmd) -> Result<()> {
    let provider_for = |given: &Option<String>| -> Result<String> {
        let raw = match given {
            Some(id) => id.clone(),
            None => config::load_config()?.provider,
        };
        providers::resolve_provider_alias(&raw)
            .map(|p| p.id.to_string())
            .ok_or_else(|| error::NurError::Config(format!("unknown provider `{raw}`")))
    };
    match action {
        cli::PoolCmd::Add { provider, key } => {
            let id = provider_for(provider)?;
            let total = auth::add_pool_key(&id, key)?;
            theme::print_ok(&format!(
                "{id}: {total} key(s) in rotation (fingerprint {})",
                auth::key_fingerprint(key)
            ));
            if auth::load_provider_key(&id).is_none() {
                theme::print_info(&format!(
                    "{id} has no main key saved; rotation starts once one is (`nur auth login --provider {id}`) or its env var is set"
                ));
            }
        }
        cli::PoolCmd::List => {
            let pools = auth::pool_summaries();
            if pools.is_empty() {
                theme::print_info(
                    "no rotation keys saved (`nur auth pool add --provider <id> --key <key>`)",
                );
            }
            for (id, extra) in pools {
                theme::print_info(&format!("{id}: main key + {extra} rotating"));
            }
        }
        cli::PoolCmd::Clear { provider } => {
            let id = provider_for(provider)?;
            if auth::clear_pool_keys(&id)? {
                theme::print_ok(&format!("{id}: rotation keys removed (main key kept)"));
            } else {
                theme::print_info(&format!("{id}: no rotation keys were saved"));
            }
        }
    }
    Ok(())
}

#[tokio::main]
async fn main() {
    #[cfg(target_os = "linux")]
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--nur-sandbox-internal")) {
        sandbox_linux::run_helper();
    }
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--nur-mcp-http-internal")) {
        mcp_stdio::run_http_helper();
        return;
    }
    startup::mark("main");
    init_tracing();

    let result = real_main().await;
    tools::debug_tool::shutdown_all();
    monitors::stop_all();
    if let Err(e) = result {
        theme::print_err(&e.to_string());
        std::process::exit(e.exit_code());
    }
}

/// Log to `~/.nur/nur.log` (never stderr) so ratatui's alternate screen is not
/// painted over by `syntect` / `tui-markdown` WARN noise — that was showing up
/// as garbled text in the input box on a fresh session.
fn init_tracing() {
    use std::fs::OpenOptions;
    use std::sync::Mutex;

    let filter = tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| {
        // Default: warn for us, hush syntax-highlighter misses (empty fences).
        tracing_subscriber::EnvFilter::new("warn,syntect=error,tui_markdown=error")
    });

    let log_path = config::nur_home().join("nur.log");
    let _ = std::fs::create_dir_all(config::nur_home());
    match OpenOptions::new().create(true).append(true).open(&log_path) {
        Ok(file) => {
            let _ = tracing_subscriber::fmt()
                .with_env_filter(filter)
                .with_writer(Mutex::new(file))
                .with_ansi(false)
                .with_target(false)
                .try_init();
        }
        Err(_) => {
            // Last resort: still suppress noisy crates if we must use stderr.
            let _ = tracing_subscriber::fmt()
                .with_env_filter(
                    tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| {
                        tracing_subscriber::EnvFilter::new("error,syntect=error,tui_markdown=error")
                    }),
                )
                .with_target(false)
                .try_init();
        }
    }
}

async fn real_main() -> Result<()> {
    let cli = Cli::parse();
    let deferred_tui = cli.command.is_none() && !cli.continuous;

    // "every time nur is ran in shell, it should update automatically" — so the
    // release check fires for *every* invocation shape (bare TUI, `nur "prompt"`,
    // `nur run …`, gateway, bench…), not just the interactive one. It spawns a
    // thread and returns immediately, so a headless run pays no latency and
    // cannot fail because GitHub is unreachable.
    if !deferred_tui && maybe_auto_update_on_launch(&cli.command) {
        // Reserved: a future re-exec handoff would return true here.
        return Ok(());
    }

    match &cli.command {
        Some(Commands::Auth { action }) => {
            match action {
                AuthCmd::Login {
                    key,
                    provider,
                    browser,
                    import,
                    model,
                    yes,
                } => login_interactive(
                    key.clone(),
                    provider.clone(),
                    auth::LoginOptions {
                        browser: *browser,
                        import: *import,
                        model: model.clone(),
                        yes: *yes,
                    },
                )?,
                AuthCmd::Import { from, model, yes } => {
                    auth::import_from_cli(from, model.clone(), *yes)?
                }
                AuthCmd::Status => auth_status()?,
                AuthCmd::Pool { action } => run_key_pool(action)?,
                AuthCmd::Logout { revoke } => {
                    logout(*revoke)?;
                    if *revoke {
                        theme::print_ok(
                            "logged out (active and per-provider copies removed; see revoke notes above)",
                        );
                    } else {
                        theme::print_ok("logged out (active and per-provider copies removed)");
                    }
                }
            }
            return Ok(());
        }
        Some(Commands::Usage) => {
            print_usage_summary()?;
            return Ok(());
        }
        Some(Commands::Permissions { action }) => {
            let requested = cli
                .cwd
                .as_ref()
                .map(PathBuf::from)
                .unwrap_or(std::env::current_dir()?);
            let (cwd, _) = tools::resolve_safe_workspace(&requested, cli.cwd.is_some())?;
            run_permissions_cli(action.as_ref(), &cwd)?;
            return Ok(());
        }
        Some(Commands::Secrets { action }) => {
            match action.as_ref().unwrap_or(&cli::SecretsCmd::List) {
                cli::SecretsCmd::List => {
                    let names = secrets::names();
                    if names.is_empty() {
                        theme::print_info("no secrets saved (nur secrets set NAME)");
                    }
                    for (name, added) in names {
                        println!("${name}  {}", added.get(..10).unwrap_or(&added));
                    }
                }
                cli::SecretsCmd::Set { name } => {
                    use std::io::IsTerminal;
                    let name = secrets::normalize_name(name);
                    let value = if std::io::stdin().is_terminal() {
                        rpassword::prompt_password(format!("value for ${name} (hidden): "))?
                    } else {
                        let mut line = String::new();
                        std::io::stdin().read_line(&mut line)?;
                        line
                    };
                    secrets::set(&name, &value).map_err(error::NurError::Config)?;
                    theme::print_ok(&format!("saved ${name} · set in every shell command"));
                }
                cli::SecretsCmd::Remove { name } => {
                    let name = secrets::normalize_name(name);
                    if !secrets::remove(&name).map_err(error::NurError::Config)? {
                        return Err(error::NurError::Config(format!("no secret named ${name}")));
                    }
                    theme::print_ok(&format!("removed ${name}"));
                }
            }
            return Ok(());
        }
        Some(Commands::Skills { action }) => {
            let requested = cli
                .cwd
                .as_ref()
                .map(PathBuf::from)
                .unwrap_or(std::env::current_dir()?);
            let (cwd, _) = tools::resolve_safe_workspace(&requested, cli.cwd.is_some())?;
            match action {
                cli::SkillsCmd::Trust => {
                    match agent::skill_trust::trust(&cwd)? {
                        0 => theme::print_info("no project-local skills found"),
                        n => theme::print_ok(&format!(
                            "trusted {n} project skill(s) as they stand now - edits will need `nur skills trust` again"
                        )),
                    }
                    agent::skill_cache::invalidate_cache();
                }
                cli::SkillsCmd::Untrust => {
                    if agent::skill_trust::untrust(&cwd)? {
                        theme::print_ok("this project's skills are held again");
                        agent::skill_cache::invalidate_cache();
                    } else {
                        theme::print_info("this project's skills were not trusted");
                    }
                }
                // The market's HTTP client is blocking; inside this async main
                // it must run on the blocking pool (dropping it here panics).
                cli::SkillsCmd::Search { query, json } => {
                    let index = tokio::task::spawn_blocking(skills_market::load_index)
                        .await
                        .map_err(|e| error::NurError::Other(e.to_string()))??;
                    let hits = skills_market::search(&index, &query.join(" "), 30);
                    if *json {
                        println!("{}", serde_json::to_string_pretty(&hits)?);
                    } else if hits.is_empty() {
                        theme::print_info("no market skills match");
                    } else {
                        for hit in hits {
                            println!("{}", skills_market::describe(hit, true));
                        }
                        if let Some(note) = &index.unsigned {
                            theme::print_info(note);
                        }
                    }
                }
                cli::SkillsCmd::Add { id, as_name, replace } => {
                    let (id, as_name, replace) = (id.clone(), as_name.clone(), *replace);
                    let msg = tokio::task::spawn_blocking(move || {
                        skills_market::install(&id, as_name.as_deref(), replace)
                    })
                    .await
                    .map_err(|e| error::NurError::Other(e.to_string()))??;
                    theme::print_ok(&msg);
                    agent::skill_cache::warm_global();
                }
                cli::SkillsCmd::Remove { name } => {
                    theme::print_ok(&skills_market::remove(name)?);
                }
                cli::SkillsCmd::Verify => {
                    let (report, changed) = skills_market::verify();
                    println!("{report}");
                    if changed {
                        return Err(error::NurError::Other(
                            "a market skill changed since it was installed".into(),
                        ));
                    }
                }
                cli::SkillsCmd::Scan { dir } => {
                    let (report, blocked) = skills_market::scan_report(dir)?;
                    print!("{report}");
                    if blocked {
                        return Err(error::NurError::Other(
                            "the scan blocks this skill".into(),
                        ));
                    }
                }
            }
            return Ok(());
        }
        Some(Commands::Ledger { period, json, home, refresh_prices }) => {
            let report=ledger::run(period,home.as_deref(),*refresh_prices)?;
            println!("{}",if *json {serde_json::to_string_pretty(&report)?} else {ledger::format(&report)});
            return Ok(());
        }
        Some(Commands::Sessions { limit }) => {
            print_sessions(*limit)?;
            return Ok(());
        }
        Some(Commands::InstallHook) => {
            ade::install_orca_hook()?;
            return Ok(());
        }
        Some(Commands::Install | Commands::SelfInstall) => {
            // Explicit one-stop install (same as double-clicking the release EXE).
            bootstrap::run_full_install()?;
            return Ok(());
        }
        Some(Commands::Update { check }) => {
            if *check {
                bootstrap::run_update_check()?;
            } else {
                bootstrap::run_update()?;
            }
            return Ok(());
        }
        Some(Commands::Doctor) => {
            run_doctor()?;
            return Ok(());
        }
        Some(Commands::Jev { action }) => {
            run_jev(action.clone())?;
            return Ok(());
        }
        Some(Commands::Ecosystem { action }) => {
            match action {
                cli::EcosystemCmd::Ensure { force } => {
                    theme::print_info(
                        "provisioning graphify · plur · ruflo · browser · excalidraw · penecho · skills…",
                    );
                    let st = ecosystem::ensure_ecosystem(*force);
                    println!("{}", st.report());
                    if !(st.graphify.available && st.plur.available && st.ruflo.available) {
                        // Partial success still exits 0 if at least one works;
                        // exit 1 only when everything failed.
                        if !st.graphify.available && !st.plur.available && !st.ruflo.available {
                            return Err(error::NurError::Other(
                                "ecosystem ensure failed — install Node.js 20+ and uv, then re-run nur ecosystem ensure"
                                    .into(),
                            ));
                        }
                        theme::print_info("partial ecosystem — missing components noted above");
                    } else if !st.excalidraw.available {
                        theme::print_info(
                            "core ready; excalidraw-cli missing — needs Node/npm (npm i -g excalidraw-cli)",
                        );
                    } else {
                        theme::print_ok("ecosystem ready");
                    }
                }
                cli::EcosystemCmd::Status => {
                    print!("{}", ecosystem::quick_status());
                }
                cli::EcosystemCmd::RefreshSkills => {
                    match ecosystem::install_bundled_skills() {
                        Ok(names) => theme::print_ok(&format!(
                            "first-party skill pack v{}: {} packs in place",
                            env!("CARGO_PKG_VERSION"),
                            names.len()
                        )),
                        Err(e) => theme::print_info(&format!(
                            "first-party skill pack not installed: {e} (kept what is on disk)"
                        )),
                    }
                    let count = agent::skill_cache::refresh_global()
                        .map_err(|error| error::NurError::Other(format!("skill metadata refresh failed: {error}")))?;
                    theme::print_ok(&format!("refreshed {count} global skills"));
                }
                cli::EcosystemCmd::Install { name, yes } => {
                    let out = ecosystem::run_install(name, *yes)
                        .map_err(error::NurError::Other)?;
                    print!("{out}");
                }
            }
            return Ok(());
        }
        Some(Commands::Browser { action }) => {
            match action {
                cli::BrowserCmd::Setup => run_browser_setup(true)?,
                cli::BrowserCmd::Status => {
                    theme::print_info("browser tool status");
                    print!("{}", ecosystem::browser_setup::setup_summary());
                    if ecosystem::find_bin("agent-browser-cli").is_some() {
                        theme::print_ok("agent-browser-cli present");
                    } else {
                        theme::print_info(
                            "agent-browser-cli not on PATH — run `nur ecosystem ensure`",
                        );
                    }
                }
            }
            return Ok(());
        }
        Some(Commands::Plugins { action }) => {
            run_plugins_cli(action.as_ref())?;
            return Ok(());
        }
        Some(Commands::Local { action }) => {
            // Local models need no API key/auth — handle before the auth path.
            local::run_local(action).await?;
            return Ok(());
        }
        None
            // Interactive launch: one-stop install FIRST when needed (release EXE
            // or never bootstrapped). Never open the TUI while packs are still
            // installing in the background for a first-time machine.
            if bootstrap::should_bootstrap_on_launch() => {
                bootstrap::run_full_install()?;
                // Release artifact → re-exec the installed `nur` for a clean TUI.
                if bootstrap::looks_like_release_artifact() && !bootstrap::is_running_from_install()
                {
                    bootstrap::reexec_installed_tui()?;
                    return Ok(());
                }
            }
            // The release check already fired at the top of `real_main` for
            // every invocation shape — nothing extra to do here.
        _ => {}
    }

    let mut cfg = load_config()?;
    // Apply the saved palette before any headless status text or TUI frame is
    // rendered. Unknown hand-edited values fail soft to Nur Gold.
    let selected_theme = cfg
        .theme
        .as_deref()
        .filter(|id| theme::is_theme(id))
        .unwrap_or("gold");
    let _ = theme::set_theme(selected_theme);
    // Layer `[theme]` accent overrides (config) on top of the picked theme so a
    // personal accent color survives every `/theme` switch.
    theme::apply_theme_config_global(&cfg.theme_setup);
    theme::set_transparent(cfg.theme_setup.transparent);
    theme::set_reduced_motion(theme::resolve_reduced_motion(
        &cfg.theme_setup.motion,
        &|k| std::env::var(k).ok(),
    ));
    // Override precedence: `--model` (explicit, always wins), then NUR_MODEL from
    // a *user* environment, then a `[[path_models]]` entry, then config.
    //
    // Inherited values are excluded. nur exports NUR_MODEL/NUR_PROVIDER/
    // NUR_SESSION_ID to its own children so the ADE/Orca hook can report
    // usage, so `nur run` inside a nur session used to adopt the parent's model
    // instead of its own config - observed live as a 400 (`Model
    // "deepseek-v4.1-flash" is not supported on this endpoint`) because the
    // parent's exported, already-mangled id replaced the correct
    // `deepseek/deepseek-v4.1-flash` from config.toml.
    //
    // NUR_PROVIDER picks the account for this process the same way: the
    // catalog host and default model follow it, and `--model` / NUR_MODEL below
    // still choose the model. An id nothing recognises is a config error, not a
    // silent run on whatever provider config.toml names.
    if let Ok(p) = std::env::var("NUR_PROVIDER") {
        let p = p.trim().to_string();
        if !p.is_empty() && launched_by_a_nur_session() {
            theme::print_info(&format!(
                "ignoring inherited NUR_PROVIDER={p} (this process was started by a nur session)"
            ));
        } else if !p.is_empty() {
            let Some(provider) =
                providers::by_id(&p).or_else(|| providers::resolve_provider_alias(&p))
            else {
                return Err(error::NurError::Config(format!(
                    "NUR_PROVIDER: {}",
                    providers::unknown_provider_message(&p)
                )));
            };
            if provider.id != cfg.provider {
                config::apply_provider_defaults(&mut cfg, provider.id, false);
            }
            cfg.route_pinned = true;
        }
    }
    if let Some(m) = &cli.model {
        cfg.model = m.clone();
        cfg.route_pinned = true;
    } else if let Ok(m) = std::env::var("NUR_MODEL") {
        if !m.trim().is_empty() && !launched_by_a_nur_session() {
            cfg.model = m;
            cfg.route_pinned = true;
        } else if !m.trim().is_empty() {
            theme::print_info(&format!(
                "ignoring inherited NUR_MODEL={m} (this process was started by a nur session; \
                 pass --model to override)"
            ));
        }
    }
    // CLI `--model opencode-go/<id>` or bare Go id like `kimi-k3` must also
    // correct the endpoint; same logic as the TUI picker and config migration.
    // A custom base (proxy/mirror) opts out of the Zen/Go host split entirely.
    if cfg.provider == "opencode" && crate::providers::opencode_host_split_applies(&cfg.base_url) {
        let (bare, base) = crate::providers::normalize_opencode_selection(&cfg.model);
        // Free models always snap to Zen, even if config still has the Go host
        // leftover from a previous metered model.
        if crate::providers::is_opencode_free_model(&cfg.model) {
            cfg.model = bare;
            cfg.base_url = base.to_string();
        } else {
            // Only mutate when the selection actually wants Go or the stored model
            // had the explicit prefix — otherwise preserve a user-custom base_url.
            let wants_go = base == crate::providers::OPENCODE_GO_BASE_URL;
            let has_go_prefix = cfg
                .model
                .trim()
                .to_ascii_lowercase()
                .starts_with("opencode-go/");
            let is_go_model = crate::providers::is_opencode_go_model(&cfg.model);
            if has_go_prefix || (is_go_model && wants_go) {
                cfg.model = bare;
                cfg.base_url = base.to_string();
            } else if has_go_prefix {
                cfg.model = bare;
            } else if cfg
                .base_url
                .trim_end_matches('/')
                .to_ascii_lowercase()
                .contains("/zen/go/")
                && !crate::providers::is_opencode_go_model(&cfg.model)
            {
                // User switched from a Go model to a Zen id via --model but the
                // persisted base_url is still Go — that would 404. Snap back to
                // Zen for obvious Zen families; leave custom bases alone.
                let ml = cfg.model.to_ascii_lowercase();
                let zen_hint = ml.contains("claude")
                    || ml.contains("sonnet")
                    || ml.contains("opus")
                    || ml.contains("gpt")
                    || ml.contains("gemini")
                    || ml == "claude-sonnet-5"
                    || crate::providers::is_opencode_free_model(&ml);
                if zen_hint {
                    cfg.base_url = crate::providers::OPENCODE_ZEN_BASE_URL.to_string();
                }
            }
        }
    }
    if let Some(e) = &cli.effort {
        cfg.reasoning_effort = crate::providers::canonical_effort(e);
    }
    if let Some(t) = cli.max_turns {
        cfg.max_turns = t;
    }
    // The directory picks the model before the credential is resolved, so a
    // path model on another provider signs in to that provider.
    let path_note = cli
        .cwd
        .as_ref()
        .map(PathBuf::from)
        .or_else(|| std::env::current_dir().ok())
        .and_then(|dir| cfg.scope_to(&dir));

    if matches!(cli.command, Some(Commands::Config { dump: true })) {
        println!("{}", config_dump::redacted_dump(&cfg)?);
        return Ok(());
    }

    // models.dev list prices → status-line $ estimates (background refresh).
    if !deferred_tui {
        pricing::spawn_catalog_refresh();
        pricing::maybe_apply_context_window(&mut cfg);
    }

    // Interactive TUI can start without a key and prompt `/login`; headless
    // `run` still needs a key up front (no place to prompt).
    // Resolve against the *active* provider so a Grok OAuth session is not
    // silently reused against OpenAI/etc. after a config switch.
    let interactive = cli.command.is_none();
    let acp_start = matches!(cli.command, Some(Commands::Acp));
    let mut acp_auth_failure = None;
    let api_key = if deferred_tui {
        String::new()
    } else {
        match auth::resolve_api_key_for(Some(cfg.provider.as_str())) {
            Ok(k) => k,
            Err(error::NurError::NotAuthenticated) => {
                // NUR_API_KEY only. A vendor variable (META_API_KEY, …) is read by
                // its own provider; used here it was sent to whatever provider was
                // active and saved as that provider's key.
                let env_key = std::env::var("NUR_API_KEY")
                    .ok()
                    .map(|k| k.trim().to_string())
                    .filter(|k| !k.is_empty());
                if let Some(k) = env_key {
                    let _ = save_api_key(&k);
                    k
                } else if interactive {
                    // Empty key → TUI opens signed-out and auto-opens /login.
                    String::new()
                } else if acp_start {
                    acp_auth_failure = Some(error::NurError::NotAuthenticated.to_string());
                    String::new()
                } else {
                    return Err(error::NurError::NotAuthenticated);
                }
            }
            Err(e) => {
                // Provider mismatch: interactive → open TUI unauthed; headless → fail.
                let msg = e.to_string();
                if acp_start
                    && matches!(
                        e,
                        error::NurError::NoSignInFor { .. }
                            | error::NurError::SignInExpired { .. }
                    )
                {
                    acp_auth_failure = Some(msg);
                    String::new()
                } else if interactive
                    && (msg.contains("mismatch")
                        || matches!(e, error::NurError::SignInExpired { .. }))
                {
                    theme::print_info(&msg);
                    String::new()
                } else if interactive {
                    String::new()
                } else {
                    return Err(e);
                }
            }
        }
    };

    let explicit_cwd = cli.cwd.is_some();
    let requested = cli
        .cwd
        .as_ref()
        .map(PathBuf::from)
        .unwrap_or(std::env::current_dir()?);

    // Safe workspace: auto-fallback when user starts at C:\ / / (common on Windows).
    let (cwd, why) = tools::resolve_safe_workspace(&requested, explicit_cwd)?;
    // Don't print workspace tips to stdout before the TUI — that races with
    // alternate-screen enter and can look like a crash (tips, then shell).
    // Hand the note into the TUI instead.
    let workspace_note = why.map(|reason| {
        format!(
            "workspace  {}  ·  {reason}\n\
             tip  /cd into your repo, or set NUR_CWD for a default",
            cwd.display()
        )
    });
    let workspace_note = match (workspace_note, path_note) {
        (Some(workspace), Some(path)) => Some(format!("{workspace}\n{path}")),
        (workspace, path) => workspace.or(path),
    };
    // Enter the workspace so relative paths / shell feel natural.
    let _ = std::env::set_current_dir(&cwd);
    let cwd_str = cwd.display().to_string();

    // Lazy /models resolution for local placeholders: `local-model` provably 400s
    // on a real llama.cpp server (Group C). Try to pick a real id at startup
    // so the first turn doesn't die before the TUI can show `/model`.
    if !deferred_tui && providers::is_placeholder_local_model(&cfg.model) {
        let resolved = crate::api::models::resolve_local_model_if_needed(
            &cfg.base_url,
            &cfg.provider,
            &api_key,
            &cfg.model,
        );
        if resolved != cfg.model {
            if !matches!(cli.command, Some(Commands::Acp)) {
                theme::print_info(&format!(
                    "local model placeholder → resolved to `{resolved}` via /models"
                ));
            }
            cfg.model = resolved;
        }
    }

    // Honor the saved provider's API shape (Responses / Chat / Anthropic Messages).
    let style = providers::by_id(&cfg.provider)
        .map(|p| p.style)
        .unwrap_or(providers::ApiStyle::Responses);
    let client = if deferred_tui {
        // Unused until the provider worker returns. No credential-store reads
        // or OAuth routing on the first-frame path.
        ApiClient::new(&cfg.base_url, "")?
    } else {
        ApiClient::for_provider(&cfg.base_url, &api_key, &cfg.provider)?
    }
    .with_style(style);

    let start_mode = if cli.yes {
        PermissionMode::Auto
    } else if let Some(m) = &cli.mode {
        PermissionMode::parse(m).ok_or_else(|| {
            error::NurError::Config(format!("invalid --mode '{m}' - use manual, plan, or auto"))
        })?
    } else {
        PermissionMode::Manual
    };

    if acp_start {
        std::env::remove_var("NUR_SESSION_ID");
        for (key, value) in [
            ("NUR_STATUS_PATH", config::status_path().display().to_string()),
            ("NUR_USAGE_LOG_PATH", config::usage_log_path().display().to_string()),
            ("NUR_CHILD", "1".to_string()),
            ("NUR_MODEL", cfg.model.clone()),
            ("NUR_PROVIDER", cfg.provider.clone()),
            ("NUR_HOME", config::nur_home().display().to_string()),
            ("CLAUDE_FLOW_DB_PATH", ecosystem::ruflo_db_path().display().to_string()),
            ("CLAUDE_FLOW_MEMORY_PATH", ecosystem::ruflo_home().display().to_string()),
        ] {
            std::env::set_var(key, value);
        }
        acp::serve(client, cfg, start_mode, acp_auth_failure)
            .await
            .map_err(|error| error::NurError::Other(error.to_string()))?;
        return Ok(());
    }

    let mut session = if let Some(id) = &cli.resume {
        theme::print_info(&format!("resuming session {id}…"));
        Session::load(id)?
    } else if cli.continue_session {
        theme::print_info("continuing last session for this directory…");
        Session::continue_for_cwd(&cwd_str)?
    } else {
        Session::new_for_provider(&cfg.model, &cfg.provider, &cwd_str)
    };

    // Keep model in sync if user overrode
    if session.model != cfg.model {
        session.model = cfg.model.clone();
    }
    if !session.provider.is_empty() && session.provider != cfg.provider {
        theme::print_info(&format!(
            "session originated on provider '{}' - continuing on explicitly selected '{}'",
            session.provider, cfg.provider
        ));
    }
    session.provider = cfg.provider.clone();
    session.cwd = cwd_str.clone();

    let mut usage = UsageTracker::new(session.id.clone(), cfg.model.clone(), cwd.clone());
    usage.set_provider(cfg.provider.clone());
    // Seed tracker with prior session usage so host panel totals stay cumulative
    if session.usage.total_tokens > 0 {
        usage.seed_session(session.usage.clone());
    }

    let home_s = config::nur_home().display().to_string();
    let status_s = config::status_path().display().to_string();
    let usage_s = config::usage_log_path().display().to_string();
    for (key, val) in [
        ("NUR_STATUS_PATH", status_s.as_str()),
        ("NUR_USAGE_LOG_PATH", usage_s.as_str()),
        ("NUR_SESSION_ID", session.id.as_str()),
        // Marker for children: their NUR_MODEL/NUR_PROVIDER are inherited
        // context, not a user override (see `launched_by_a_nur_session`).
        ("NUR_CHILD", "1"),
        ("NUR_MODEL", cfg.model.as_str()),
        ("NUR_PROVIDER", cfg.provider.as_str()),
        ("NUR_HOME", home_s.as_str()),
    ] {
        std::env::set_var(key, val);
    }
    // Ruflo global memory (shared store under nur home).
    std::env::set_var(
        "CLAUDE_FLOW_DB_PATH",
        ecosystem::ruflo_db_path().display().to_string(),
    );
    std::env::set_var(
        "CLAUDE_FLOW_MEMORY_PATH",
        ecosystem::ruflo_home().display().to_string(),
    );

    if !deferred_tui {
        ade::write_ade_manifest(
            &session.id,
            &cfg.model,
            &cwd_str,
            usage.session_usage(),
            "idle",
        );
        let _ = session.save();
    }

    // First open already ran a full foreground install when needed. Background
    // ensure is TTL repair only (skips fast when the marker is fresh).
    //
    // Only for sessions that live long enough to finish it: a one-shot `nur run`
    // exits when its turn ends, which used to cut global `npm install -g` runs
    // off mid-write and leave an `executor` daemon behind in whatever home the
    // run used. NUR_SKIP_BOOTSTRAP opts out here too, as it does for bootstrap.
    let eco_summary = if deferred_tui {
        String::new()
    } else {
        ecosystem::launch_snapshot()
    };
    let long_lived = matches!(cli.command, None | Some(Commands::Gateway { .. }));
    if !deferred_tui
        && cfg.ecosystem_auto_ensure
        && long_lived
        && bootstrap::should_repair_ecosystem()
    {
        std::thread::spawn(|| {
            let _ = ecosystem::ensure_ecosystem(false);
        });
    }

    let permission_mode = SharedMode::new(start_mode);

    match &cli.command {
        // `nur jev` is dispatched (and returns) before the client is built: it
        // manages a local engine and needs no provider credential.
        Some(Commands::Jev { .. } | Commands::Ledger { .. }) => {}
        // `--continuous` drives the continuous runner, which is only wired to the
        // no-subcommand path; accepting it on `run` silently ignored it.
        Some(Commands::Run { .. }) if cli.continuous => {
            return Err(error::NurError::Other(
                "--continuous does not apply to `nur run` (that is one headless turn). Use \
                 `nur \"<goal>\" --continuous`, or drop the flag."
                    .into(),
            ));
        }
        Some(Commands::Run {
            prompt,
            yes,
            output_format,
        }) => {
            let prompt = prompt.join(" ");
            if *yes {
                permission_mode.set(PermissionMode::Auto);
            }
            // End-of-turn chime for the headless path (the TUI signals from
            // push_turn_done). Captured before `cfg` moves into the runner.
            let notify = (cfg.notifications.chime, cfg.notifications.command.clone());
            let code = run_headless(
                client,
                cfg,
                cwd,
                session,
                usage,
                &prompt,
                permission_mode,
                cli.verbose,
                *output_format,
            )
            .await?;
            crate::notifications::chime(notify.0, &notify.1);
            if code != error::exit::OK {
                std::process::exit(code);
            }
        }
        None if cli.continuous => {
            let goal = cli
                .prompt
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let Some(goal) = goal else {
                return Err(error::NurError::Other(
                    "--continuous needs a goal, e.g.  nur \"keep the tests green\" --continuous"
                        .into(),
                ));
            };
            let notify = (cfg.notifications.chime, cfg.notifications.command.clone());
            let code = run_continuous(
                client,
                cfg,
                cwd,
                session,
                usage,
                &goal,
                permission_mode,
                cli.verbose,
                cli.max_iters,
                cli.yes,
            )
            .await?;
            crate::notifications::chime(notify.0, &notify.1);
            if code != error::exit::OK {
                std::process::exit(code);
            }
        }
        None => {
            tui::run_tui(
                client,
                cfg,
                cwd,
                permission_mode,
                session,
                usage,
                cli.prompt.clone(),
                eco_summary,
                workspace_note,
            )
            .await?;
        }
        Some(Commands::Gateway { token, chat, user }) => {
            gateway::run_gateway(
                client,
                cfg,
                cwd,
                session,
                usage,
                token.clone(),
                *chat,
                *user,
            )
            .await?;
        }
        Some(Commands::Acp) => unreachable!("ACP was dispatched before session startup"),
        Some(Commands::Bench { action }) => {
            bench::run_bench(action, client, cfg, cwd).await?;
        }
        Some(Commands::Config { .. })
        | Some(Commands::Auth { .. })
        | Some(Commands::Usage)
        | Some(Commands::Permissions { .. })
        | Some(Commands::Skills { .. })
        | Some(Commands::Secrets { .. })
        | Some(Commands::Sessions { .. })
        | Some(Commands::InstallHook)
        | Some(Commands::Install)
        | Some(Commands::SelfInstall)
        | Some(Commands::Update { .. })
        | Some(Commands::Doctor)
        | Some(Commands::Ecosystem { .. })
        | Some(Commands::Browser { .. })
        | Some(Commands::Local { .. })
        | Some(Commands::Plugins { .. }) => unreachable!(),
    }

    Ok(())
}

/// Fire the GitHub release check for this launch. Returns `true` when the caller
/// should exit because something else took over the session.
///
/// Opted out per-command, not per-mode:
/// - `install` / `self-install` / `update` rewrite `~/.local/bin/nur` in the
///   foreground; a background thread writing the same file is how you brick PATH.
/// - `update --check` and `doctor` exist to *report* the auto-update state, so
///   they must not mutate the timestamp they are about to print.
fn maybe_auto_update_on_launch(command: &Option<Commands>) -> bool {
    if matches!(
        command,
        Some(Commands::Install)
            | Some(Commands::SelfInstall)
            | Some(Commands::Update { .. })
            | Some(Commands::Doctor)
            | Some(Commands::Config { .. })
    ) {
        return false;
    }
    // Missing/corrupt config must not disable updates — default on.
    let enabled = load_config().map(|c| c.auto_update).unwrap_or(true);
    bootstrap::maybe_auto_update_on_launch(enabled)
}

fn run_permissions_cli(action: Option<&cli::PermissionsCmd>, cwd: &std::path::Path) -> Result<()> {
    use agent::permissions::{trust_project, untrust_project, PermissionRules};
    use cli::PermissionsCmd;
    match action {
        None | Some(PermissionsCmd::Show) => {
            println!("{}", PermissionRules::load(cwd).summary());
        }
        Some(PermissionsCmd::Trust) => {
            let allow = trust_project(cwd)?;
            if allow.is_empty() {
                theme::print_info(
                    "this project's .nur/permissions.toml has no allow rules to trust",
                );
            } else {
                theme::print_ok(&format!(
                    "trusted {} allow rule(s) for {}: {}",
                    allow.len(),
                    cwd.display(),
                    allow.join(", ")
                ));
            }
        }
        Some(PermissionsCmd::Untrust) => {
            if untrust_project(cwd)? {
                theme::print_ok("this project's allow rules are held again");
            } else {
                theme::print_info("this project's allow rules were not trusted");
            }
        }
    }
    Ok(())
}

fn run_plugins_cli(action: Option<&cli::PluginsCmd>) -> Result<()> {
    use cli::PluginsCmd;
    match action {
        None | Some(PluginsCmd::List) => {
            theme::print_info("plugin marketplace");
            println!("{}", plugins::quick_status());
            for r in plugins::marketplace_rows() {
                let at = if r.commit.is_empty() {
                    String::new()
                } else {
                    format!("  @ {}", r.commit)
                };
                println!("  {:<16}  {:<14}  {}{at}", r.id, r.status_badge(), r.name);
            }
            println!("\n  nur plugins install <id>");
            println!("  /plugins  in the TUI for the full picker");
        }
        Some(PluginsCmd::Install { id }) => {
            theme::print_info(&format!("installing {id}…"));
            match plugins::install_plugin(id) {
                Ok(msg) => theme::print_ok(&msg),
                Err(e) => return Err(error::NurError::Other(e)),
            }
        }
        Some(PluginsCmd::Enable { id }) => {
            plugins::set_enabled(id, true).map_err(error::NurError::Other)?;
            theme::print_ok(&format!("enabled {id}"));
        }
        Some(PluginsCmd::Disable { id }) => {
            plugins::set_enabled(id, false).map_err(error::NurError::Other)?;
            theme::print_ok(&format!("disabled {id}"));
        }
        Some(PluginsCmd::Uninstall { id }) => match plugins::uninstall_plugin(id) {
            Ok(msg) => theme::print_ok(&msg),
            Err(e) => return Err(error::NurError::Other(e)),
        },
    }
    if !matches!(action, None | Some(PluginsCmd::List)) {
        agent::skill_cache::warm_global();
    }
    Ok(())
}

/// Prepare the real-Chrome `browser` tool: ensure the CLI + extension are
/// staged, detect the default browser, and (for `setup`) open its extensions
/// page so the one-time "load unpacked" step is a single action. Everything
/// else — CLI install, extension files, default-browser targeting — is
/// automatic; the load click is a Chromium security boundary we can't script.
fn run_browser_setup(open: bool) -> Result<()> {
    use ecosystem::browser_setup as bs;
    theme::print_info("browser tool setup");

    // Make sure the CLI is present (provisions it if a package manager exists).
    if ecosystem::find_bin("agent-browser-cli").is_none() {
        theme::print_info("installing agent-browser-cli…");
        let _ = ecosystem::ensure_ecosystem(false);
    }

    // Stage the extension out of the installed package (no download needed).
    let staged = bs::stage_extension_from_cli().or_else(|| {
        let d = bs::staged_extension_dir();
        d.join("manifest.json").is_file().then_some(d)
    });
    let browser = bs::detect_default_browser();
    theme::print_ok(&format!("default browser · {}", browser.label()));

    match &staged {
        Some(dir) => theme::print_ok(&format!("extension staged · {}", dir.display())),
        None => theme::print_err(
            "could not stage the extension — run `nur ecosystem ensure` first, \
             or load it from the agent-browser-cli release zip",
        ),
    }

    if !browser.is_chromium() {
        theme::print_info(
            "your default browser isn't Chromium — the bridge needs \
             Arc / Chrome / Edge / Brave / Chromium set as default",
        );
        return Ok(());
    }

    if let Some(dir) = &staged {
        println!();
        theme::print_info(&format!(
            "one-time load in {} (Chromium security requires this click):",
            browser.label()
        ));
        println!("    1. open  {}", browser.extensions_url());
        println!("    2. toggle  Developer mode  (top-right)");
        println!("    3. click  Load unpacked  →  choose:");
        println!("         {}", dir.display());
        println!("    4. keep at least one normal web tab open");
        // Copy the path so the folder picker is a paste away.
        if crate::ade::copy_to_clipboard(&dir.display().to_string()) {
            theme::print_ok("extension path copied to clipboard");
        }
        if open {
            // Open the extensions page in the default browser. `chrome://` URLs
            // only resolve inside a Chromium browser, so hand it to the OS
            // opener which routes to the default browser.
            let _ = crate::open_uri::open(browser.extensions_url());
            theme::print_ok(&format!(
                "opened {} in {}",
                browser.extensions_url(),
                browser.label()
            ));
        }
    }
    println!();
    theme::print_ok("after loading once, the `browser` tool works in every session");
    Ok(())
}

/// `nur jev …` - the local-engine control surface.
///
/// Everything here is about making "typed decisions on this machine, no key" a
/// single command: start an engine, point nur at it, check what this device can
/// run. Nothing here is required for the hosted TypeSafe path.
fn run_jev(action: cli::JevCmd) -> Result<()> {
    let cfg = load_config().unwrap_or_default();
    match action {
        cli::JevCmd::Models { search, json } => {
            println!("{}", jev_catalog::list(search.as_deref(), json))
        }
        cli::JevCmd::Info { engine } => println!("{}", jev_catalog::info(&engine)?),
        cli::JevCmd::Login { engine } => {
            let selected = jev_catalog::find(&engine)?;
            let engine = &selected.id;
            if selected.key_optional {
                // Still save it: the endpoint checks none today, and a stored
                // key is sent as-is, so a future paid tier needs no new path.
                theme::print_info(&format!(
                    "{engine} checks no API key - `nur jev use --engine {engine}` already works with nothing stored; a key saved here is still sent"
                ));
            }
            let key = rpassword::prompt_password(format!("API key for {engine} (hidden): "))?;
            // An engine that reads a shared slot (Liquid's d1 family, a
            // gateway's chat key) must be saved there: `nur jev use` points
            // the layer at that slot, so a `jev:<id>` copy would never be read.
            match selected.credential_provider.as_deref() {
                Some(slot) => {
                    auth::save_provider_key(slot, &key)?;
                    let shared = if providers::by_id(slot).is_some() {
                        format!(" (also the {slot} chat provider's key)")
                    } else {
                        String::new()
                    };
                    theme::print_ok(&format!(
                        "saved credential for {engine} in the `{slot}` slot{shared}; every engine on that slot uses it"
                    ));
                }
                None => {
                    auth::save_provider_key(&format!("jev:{engine}"), &key)?;
                    theme::print_ok(&format!(
                        "saved credential for {engine}; other engine keys are unchanged"
                    ));
                }
            }
        }
        cli::JevCmd::Status => {
            theme::print_info("nur jev · local typed decisions");
            for line in jev_local::status_lines(&cfg.typesafe) {
                println!("{line}");
            }
        }
        cli::JevCmd::Start {
            engine,
            model,
            upstream,
            protocol,
            key_env,
            adapter,
            adapter_dir,
            adapter_options,
            backend,
            port,
            verdict_model,
            nimble_dir,
            laya_model,
            laya_max_tokens,
            device,
        } => {
            // Forwarded verbatim: the bridge's own CLI is the source of truth for
            // these, and a wrong one fails in the foreground with its own message.
            let mut extra: Vec<String> = Vec::new();
            let selected = engine.as_deref().map(jev_catalog::find).transpose()?;
            let upstream = upstream.or_else(|| selected.and_then(|e| e.endpoint.clone()));
            let adapter_options = adapter_options
                .or_else(|| selected.and_then(|e| e.options.as_ref().map(|v| v.to_string())));
            let adapter_mode = selected.is_some() || upstream.is_some() || adapter.is_some();
            let backend = if adapter_mode {
                "adapter".to_string()
            } else {
                backend
            };
            if adapter_mode {
                let resolved_adapter = adapter.or_else(|| {
                    engine
                        .as_deref()
                        .and_then(jev_catalog::local_adapter)
                        .map(str::to_string)
                });
                if upstream.is_none() && resolved_adapter.is_none() {
                    return Err(error::NurError::Other(format!("this engine needs its native server (--upstream) or source library (--adapter).\n{}",jev_catalog::info(engine.as_deref().unwrap_or(""))?)));
                }
                let protocol = protocol.unwrap_or_else(|| {
                    selected
                        .map(|e| e.protocol.clone())
                        .unwrap_or_else(|| "systemone".into())
                });
                if upstream.is_some() && protocol == "adapter" {
                    return Err(error::NurError::Other("specify the server's --protocol; this benchmark entry has a model-specific adapter".into()));
                }
                if let Some(url) = &upstream {
                    typesafe::client::validate_endpoint(url).map_err(error::NurError::Other)?;
                }
                let credential = selected.map(|e| {
                    e.credential_provider
                        .clone()
                        .unwrap_or_else(|| format!("jev:{}", e.id))
                });
                // Mirror `nur jev use`: an explicit --key-env wins, then the
                // catalog's own env var when it is set, then a stored key
                // injected into the bridge as NUR_JEV_ENGINE_KEY.
                let key_env = key_env
                    .or_else(|| {
                        selected
                            .and_then(|e| e.key_env.clone())
                            .filter(|env| std::env::var(env).is_ok_and(|v| !v.trim().is_empty()))
                    })
                    .or_else(|| {
                        credential
                            .as_ref()
                            .filter(|id| auth::load_provider_key(id).is_some())
                            .map(|_| "NUR_JEV_ENGINE_KEY".into())
                    });
                if let Some(slot) = &key_env {
                    typesafe::client::validate_key_env(slot).map_err(error::NurError::Other)?;
                }
                for (flag, value) in [
                    (
                        "--model",
                        model.or_else(|| selected.and_then(|e| e.model.clone())),
                    ),
                    ("--upstream", upstream),
                    ("--protocol", Some(protocol)),
                    ("--key-env", key_env),
                    ("--adapter", resolved_adapter),
                    ("--adapter-dir", adapter_dir),
                    ("--adapter-options", adapter_options),
                    ("--credential-provider", credential),
                ] {
                    if let Some(value) = value {
                        extra.extend([flag.into(), value]);
                    }
                }
            }
            for (flag, value) in [
                ("--verdict-model", verdict_model),
                ("--nimble-dir", nimble_dir),
                ("--laya-model", laya_model),
                ("--device", device),
            ] {
                if let Some(v) = value {
                    extra.push(flag.to_string());
                    extra.push(v);
                }
            }
            if let Some(n) = laya_max_tokens {
                extra.push("--laya-max-tokens".to_string());
                extra.push(n.to_string());
            }
            let report = jev_local::start(&backend, port, &extra)?;
            theme::print_ok(&report);
            if jev_local::probe_port(port).is_some() {
                theme::print_info(&format!(
                    "point nur at it:  nur jev use --port {port}   (or export \
                     NUR_JEV_LOCAL_URL=http://127.0.0.1:{port}/v1/systemone)"
                ));
            }
        }
        cli::JevCmd::Stop => {
            let report = jev_local::stop()?;
            theme::print_ok(&report);
        }
        cli::JevCmd::Use {
            port,
            hosted,
            engine,
            url,
            model,
            key_env,
        } => {
            let report = if hosted {
                jev_local::use_hosted()?
            } else if url.is_some() || engine.is_some() {
                let selected = engine.as_deref().map(jev_catalog::find).transpose()?;
                if selected.is_some_and(|e| e.protocol != "systemone") {
                    return Err(error::NurError::Other("this engine needs `nur jev start --engine <id> --upstream <url>` to translate its interface".into()));
                }
                let url=url.or_else(||selected.and_then(|e|e.endpoint.clone())).ok_or_else(||error::NurError::Other("supply the engine's native --url; benchmark GPU endpoints are private and are never reused".into()))?;
                let url = typesafe::client::normalize_local_bridge_url(&url)
                    .ok_or_else(|| error::NurError::Other("empty Jev endpoint".into()))?;
                typesafe::client::validate_endpoint(&url).map_err(error::NurError::Other)?;
                if let Some(slot) = &key_env {
                    typesafe::client::validate_key_env(slot).map_err(error::NurError::Other)?;
                }
                // A gateway-hosted engine (OpenRouter, SubQ) is paid for with the
                // gateway's own key: default to its env slot when that is set, and
                // otherwise to the credential slot its chat provider already uses.
                let catalog_env = selected
                    .and_then(|e| e.key_env.clone())
                    .filter(|env| std::env::var(env).is_ok_and(|v| !v.trim().is_empty()));
                let key_env = key_env.or(catalog_env);
                let credential_provider = selected
                    .map(|e| {
                        e.credential_provider
                            .clone()
                            .unwrap_or_else(|| format!("jev:{}", e.id))
                    })
                    .unwrap_or_default();
                let mut cfg = load_config()?;
                jev_local::preserve_inline_credential(&mut cfg.typesafe)?;
                cfg.typesafe.base_url = url.clone();
                cfg.typesafe.enabled = true;
                cfg.typesafe.model = model
                    .or_else(|| selected.and_then(|e| e.model.clone()))
                    .unwrap_or_default();
                cfg.typesafe.key_env = key_env.clone().unwrap_or_default();
                cfg.typesafe.credential_provider = credential_provider.clone();
                config::save_config(&cfg)?;
                typesafe::client::invalidate_fallback_probe();
                let credential = match (&key_env, credential_provider.as_str()) {
                    (Some(env), _) => format!("key from ${env}"),
                    (None, "") => "no key (loopback or key-optional endpoint)".to_string(),
                    (None, slot)
                        if selected.is_some_and(|e| e.key_optional)
                            && auth::load_provider_key(slot).is_none() =>
                    {
                        "no key needed (the endpoint checks none; a saved key would still be sent)"
                            .to_string()
                    }
                    (None, slot) => format!("key from credential slot `{slot}`"),
                };
                format!("Jev endpoint set to {url}; {credential}; isolated from the TypeSafe hosted key")
            } else {
                jev_local::use_port(port)?
            };
            theme::print_ok(&report);
        }
        cli::JevCmd::Selftest => {
            let report = jev_local::selftest()?;
            println!("{report}");
            if !report.contains("all checks passed") {
                return Err(error::NurError::Other(
                    "the local bridge selftest reported failures".into(),
                ));
            }
        }
        cli::JevCmd::Probe => {
            let info = jev_local::probe_backends()?;
            println!(
                "{}",
                serde_json::to_string_pretty(&info).unwrap_or_else(|_| "{}".into())
            );
        }
        cli::JevCmd::Eval {
            set,
            reserved,
            limit,
        } => {
            use crate::typesafe::harness;
            let Some(_) = harness::ready(&cfg.typesafe) else {
                return Err(error::NurError::Other(
                    "no judgment layer active - set a Jev key (nur auth login --provider \
                     typesafe) or point at a local engine (nur jev start + nur jev use)"
                        .into(),
                ));
            };
            let records = jev_eval::load_set(&set).map_err(error::NurError::Other)?;
            let client = harness::ready(&cfg.typesafe).expect("checked above");
            let report = jev_eval::run_eval_with(&client, &records, limit.unwrap_or(usize::MAX));
            println!("{}", jev_eval::format_report(&set, &report));
            if let Some(held) = reserved {
                let held_records = jev_eval::load_set(&held).map_err(error::NurError::Other)?;
                let held_report =
                    jev_eval::run_eval_with(&client, &held_records, limit.unwrap_or(usize::MAX));
                println!("{}", jev_eval::format_report(&held, &held_report));
                println!(
                    "tune wording and thresholds on `{set}`; `{held}` is reserved - promote \
                     only when the reserved run agrees too"
                );
            }
        }
    }
    Ok(())
}

fn run_doctor() -> Result<()> {
    theme::print_info(&format!("nur doctor · v{}", env!("CARGO_PKG_VERSION")));
    println!();

    // Binary / PATH
    let exe = std::env::current_exe()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| "(unknown)".into());
    theme::print_ok(&format!("binary  {exe}"));

    // Config
    match load_config() {
        Ok(cfg) => {
            let cost_cap = cfg
                .max_session_cost_usd
                .map(|c| format!("${c:.2}"))
                .unwrap_or_else(|| "∞$".into());
            let tok_cap = cfg
                .max_session_tokens
                .map(|t| t.to_string())
                .unwrap_or_else(|| "∞tok".into());
            let turns = if cfg.max_turns == 0 {
                "∞".into()
            } else {
                cfg.max_turns.to_string()
            };
            // The rung this route receives, not a saved level it would not get.
            let style = providers::by_id(&cfg.provider)
                .map(|p| p.style)
                .unwrap_or(providers::ApiStyle::Responses);
            let levels = ApiClient::for_provider(&cfg.base_url, "", &cfg.provider)
                .map(|c| c.with_style(style).effort_levels(&cfg.model))
                .unwrap_or_default();
            let effort = providers::effort_display(levels, &cfg.reasoning_effort);
            theme::print_ok(&format!(
                "config  model={} effort={} max_turns={} budget={}/{}  ({})",
                cfg.model,
                effort,
                turns,
                cost_cap,
                tok_cap,
                config::config_path().display()
            ));
        }
        Err(e) => theme::print_err(&format!("config  {e}")),
    }

    // Auth (never print key)
    match resolve_api_key() {
        Ok(k) => {
            let tip: String = k
                .chars()
                .rev()
                .take(4)
                .collect::<String>()
                .chars()
                .rev()
                .collect();
            theme::print_ok(&format!("auth    key set (…{tip})"));
        }
        Err(_) => theme::print_err("auth    not set — run: nur auth login"),
    }
    theme::print_info("provider auth routes (local, no network)");
    for line in auth::provider_health_report() {
        if line.contains("login needed") {
            theme::print_info(&line);
        } else {
            theme::print_ok(&line);
        }
    }

    // TypeSafe / Jev: the boost layer that budgets every other provider's
    // tokens. Reported whether or not a key exists - the reason matters.
    println!();
    let ts_cfg = load_config().map(|c| c.typesafe).unwrap_or_default();
    // A local engine needs no key, so "no key" is not the same as "inactive": the
    // report must not tell a user with a working local bridge that Jev is off.
    if ts_cfg.enabled && typesafe::harness::available(&ts_cfg) {
        if typesafe::client::api_key(&ts_cfg).is_some() {
            theme::print_ok("typesafe Jev judgments active (tool `typesafe` · /typesafe)");
        } else {
            theme::print_ok(&format!(
                "typesafe Jev judgments active on this machine (local engine · {} · no key \
                 needed)",
                typesafe::client::effective_base_url(&ts_cfg)
            ));
        }
    } else {
        theme::print_info(
            "typesafe inactive — set TYPESAFE_API_KEY or /auth → `TypeSafe · Jev` (pinned at the \
             top of the provider list)",
        );
    }
    for line in typesafe::doctor_report(&ts_cfg).lines() {
        theme::print_info(&format!("  {line}"));
    }

    // Auto-update — the only place a user can see whether the launch check is
    // actually running. `doctor` deliberately does not trigger one, so these
    // numbers describe real launches, not this command.
    println!();
    for line in bootstrap::auto_update_report() {
        if line.contains("error:") || line.starts_with("auto-update  off") {
            theme::print_info(&line);
        } else {
            theme::print_ok(&line);
        }
    }
    theme::print_info("live check: nur update --check   ·   apply now: nur update");
    println!();

    // Paths
    theme::print_ok(&format!("home    {}", config::nur_home().display()));
    theme::print_ok(&format!("status  {}", config::status_path().display()));
    theme::print_ok(&format!("usage   {}", config::usage_log_path().display()));
    theme::print_ok(&format!("sessions {}", config::sessions_dir().display()));

    // Ecosystem
    println!();
    theme::print_info("ecosystem");
    print!("{}", ecosystem::quick_status());

    // Plugins marketplace
    println!();
    theme::print_info("plugins");
    print!("{}", plugins::quick_status());

    // Shell backend
    println!();
    let sh = tools::shell_backend();
    theme::print_ok(&format!("shell   {}", sh.label));
    #[cfg(feature = "image-peek")]
    {
        let (protocol, inline) = load_config()
            .map(|c| (c.theme_setup.protocol.clone(), c.theme_setup.inline_images))
            .unwrap_or_else(|_| ("auto".into(), true));
        theme::print_ok(&format!(
            "images  {}",
            terminal_image::doctor_line(&protocol, inline)
        ));
    }

    // Optional tools on PATH
    for name in [
        "rg", "sgrep", "ast-grep", "git", "node", "npm", "uv", "bun", "ffmpeg",
    ] {
        let found = if name == "sgrep" {
            sgrep::sgrep_bin()
        } else if name == "ast-grep" {
            ast_grep::ast_grep_bin()
        } else {
            which_bin(name)
        };
        if let Some(p) = found {
            theme::print_ok(&format!("{name:<7} {p}"));
        } else if name == "sgrep" {
            theme::print_info(&format!(
                "sgrep   not installed (semantic search falls back to ripgrep) - {}",
                sgrep::INSTALL_HINT
            ));
        } else if name == "ast-grep" {
            theme::print_info(&format!(
                "ast-grep not installed (no structural search) - {}",
                ast_grep::INSTALL_HINT
            ));
        } else if name == "ffmpeg" {
            theme::print_info(
                "ffmpeg  not on PATH (optional — extract_frames / design-from-video)",
            );
        } else if name == "bun" {
            theme::print_info("bun     not on PATH (optional - akm runtime, omp)");
        } else {
            theme::print_info(&format!("{name:<7} not on PATH"));
        }
    }
    theme::print_ok("vision  look · extract_frames (input_image / input_video)");

    // Binary integrity (written by install.ps1 / install.sh)
    println!();
    let hash_path = bootstrap::install_dir().join("nur.sha256");
    if hash_path.is_file() {
        if let (Ok(expected_line), Ok(exe)) =
            (std::fs::read_to_string(&hash_path), std::env::current_exe())
        {
            let expected = expected_line
                .split_whitespace()
                .next()
                .unwrap_or("")
                .to_lowercase();
            match bootstrap::file_sha256(&exe) {
                Ok(actual) if !expected.is_empty() && actual == expected => {
                    theme::print_ok(&format!("sha256  {actual}  (matches install record)"));
                }
                Ok(actual) if !expected.is_empty() => {
                    theme::print_err(&format!(
                        "sha256  {actual}  ≠ recorded {expected}  (re-run install)"
                    ));
                }
                Ok(actual) => theme::print_info(&format!("sha256  {actual}")),
                Err(e) => theme::print_info(&format!("sha256  (could not hash: {e})")),
            }
        }
    } else {
        theme::print_info("sha256  no nur.sha256 next to install (optional integrity record)");
    }

    println!();
    theme::print_ok("doctor complete");
    Ok(())
}

fn which_bin(name: &str) -> Option<String> {
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        for cand in [
            dir.join(name),
            dir.join(format!("{name}.exe")),
            dir.join(format!("{name}.cmd")),
        ] {
            if cand.is_file() {
                return Some(cand.display().to_string());
            }
        }
    }
    None
}

/// Did a nur session launch this process?
///
/// nur exports `NUR_SESSION_ID` (and now `NUR_CHILD`) plus its own model and
/// provider to children, for the ADE/Orca hook and status reporting. Those
/// exports describe the *parent* session, so they must never be read back as
/// routing overrides - otherwise a child silently inherits the parent's model
/// and provider, and any config it has of its own is ignored.
fn launched_by_a_nur_session() -> bool {
    std::env::var("NUR_CHILD").is_ok()
        || std::env::var("NUR_SESSION_ID").is_ok_and(|v| !v.trim().is_empty())
}

#[allow(clippy::too_many_arguments)]
async fn run_headless(
    client: ApiClient,
    cfg: Config,
    cwd: PathBuf,
    session: Session,
    usage: UsageTracker,
    prompt: &str,
    permission_mode: SharedMode,
    verbose: bool,
    output_format: cli::OutputFormat,
) -> Result<i32> {
    use headless::{Emitter, Outcome};
    ade::disable_terminal_title();
    let out = Emitter::new(output_format, verbose);
    #[cfg(feature = "image-peek")]
    let out = out.with_inline_images(
        cfg.theme_setup.inline_images,
        &cwd,
        &cfg.theme_setup.protocol,
    );
    let mut out = out;
    let peer_session_id = std::env::var("NUR_SESSION_ID").unwrap_or_else(|_| session.id.clone());
    let peer_cwd = cwd.to_string_lossy().into_owned();
    let session_id = session.id.clone();
    let model = cfg.model.clone();
    let provider = cfg.provider.clone();
    let permissions = agent::SharedPermissions::load(&cwd);
    if let Some(note) = permissions.held_notice() {
        eprintln!("note: {note}");
    }
    // The probe may launch Python; it reports through its own channel so the
    // event loop below prints it whenever it lands, never before the request.
    let (layers_tx, mut layers_rx) = tokio::sync::mpsc::unbounded_channel();
    layers::announce(&cfg, move |layers| {
        let _ = layers_tx.send(layers);
    });
    agent::prompt::prefetch_slow_sources(&cwd, &cfg);
    let auto_continue = cfg.auto_continue.clone();
    let mut resume_attempts = 0u32;
    // Captured before `cfg` moves into the runner: the interactive prompts
    // below need it to sound the attention chime when they appear.
    let notify = (cfg.notifications.chime, cfg.notifications.command.clone());
    let runner = Arc::new(AgentRunner {
        client,
        config: cfg,
        cwd: cwd.clone(),
        permission_mode,
        approved_tools: Arc::new(Mutex::new(HashSet::new())),
        tools: tools::ToolHost::default(),
        permissions,
        hooks: agent::hooks::HooksConfig::load(),
        is_subagent: false,
        interactive_children: false,
        prewalk_override: Arc::new(Mutex::new(None)),
        approved_domains: Arc::new(Mutex::new(HashSet::new())),
        subagent_depth: 0,
    });

    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let cancel = tokio_util::sync::CancellationToken::new();
    agent::spawn_turn(
        runner.clone(),
        session,
        usage,
        prompt.to_string(),
        tx,
        cancel.clone(),
    );

    let mut final_result: std::result::Result<String, String> = Ok(String::new());
    let mut final_usage: Option<Box<UsageTracker>> = None;
    let mut final_code = error::exit::OK;

    loop {
        let ev = tokio::select! {
            ev = rx.recv() => match ev {
                Some(ev) => ev,
                None => break,
            },
            Some(layers) = layers_rx.recv() => {
                out.layers(&layers);
                continue;
            }
        };
        match ev {
            AgentEvent::TextDelta(d) => out.text_delta(&d),
            AgentEvent::StreamRestart { discard } => out.stream_restart(discard),
            AgentEvent::Advice { model, note } => out.advice(&model, &note),
            AgentEvent::AssistantMessage(m) => out.assistant_message(&m),
            AgentEvent::ReasoningDelta(_) => {}
            AgentEvent::Status(s) => out.status(&s),
            AgentEvent::ChildStatus { status, finished, .. } => {
                if !finished { out.status(&format!("subagent · {status}")); }
            }
            AgentEvent::ToolStart { name, args, .. } => out.tool_start(&name, &args),
            AgentEvent::ToolEnd {
                name, result, ok, ..
            } => out.tool_end(&name, ok, &secrets::redact(&result)),
            AgentEvent::ApprovalRequest {
                name,
                args,
                respond,
                ..
            } => {
                // Interactive terminal prompt (headless without -y), on stderr
                // so a captured stdout stays the answer. Sound first: the
                // user may have walked away mid-turn, and this prompt is the
                // only thing standing between the run and its next step.
                crate::notifications::attention(notify.0, &notify.1);
                let decision = tokio::task::spawn_blocking(move || {
                    eprintln!();
                    eprintln!("  {name} {}", truncate_line(&args, 200));
                    eprint!(
                        "  approve? [y]es / [a]lways ({}) / [N]o: ",
                        agent::permissions::session_grant_label(&name, &args)
                    );
                    let mut line = String::new();
                    let _ = std::io::stdin().read_line(&mut line);
                    match line.trim().to_lowercase().as_str() {
                        "y" | "yes" => ApprovalDecision::Approve,
                        "a" | "always" => ApprovalDecision::ApproveAlways,
                        _ => ApprovalDecision::Deny,
                    }
                })
                .await
                .unwrap_or(ApprovalDecision::Deny);
                let _ = respond.send(decision);
            }
            AgentEvent::Usage { .. } => {}
            AgentEvent::TodosChanged(text) => out.status(&format!("todos\n{text}")),
            // Same channel as the TUI modal, over stdin: numbered options.
            AgentEvent::QuestionRequest {
                question,
                header,
                options,
                multi_select,
                respond,
                ..
            } => {
                crate::notifications::attention(notify.0, &notify.1);
                let answer = tokio::task::spawn_blocking(move || {
                    eprintln!();
                    eprintln!("  {header}: {question}");
                    for (i, (label, desc)) in options.iter().enumerate() {
                        if desc.trim().is_empty() {
                            eprintln!("    {}: {label}", i + 1);
                        } else {
                            eprintln!("    {}: {label} - {desc}", i + 1);
                        }
                    }
                    eprint!(
                        "  pick [1-{}]{} or empty to skip: ",
                        options.len(),
                        if multi_select {
                            " (comma-separated)"
                        } else {
                            ""
                        }
                    );
                    let mut line = String::new();
                    let _ = std::io::stdin().read_line(&mut line);
                    let picks: Vec<String> = line
                        .split([',', ' '])
                        .filter_map(|t| t.trim().parse::<usize>().ok())
                        .filter(|n| *n >= 1 && *n <= options.len())
                        .map(|n| options[n - 1].0.clone())
                        .collect();
                    if picks.is_empty() || (!multi_select && picks.len() != 1) {
                        agent::QuestionAnswer::dismissed()
                    } else {
                        agent::QuestionAnswer::picked(picks)
                    }
                })
                .await
                .unwrap_or_else(|_| agent::QuestionAnswer::dismissed());
                let _ = respond.send(answer);
            }
            AgentEvent::LoginRequired {
                provider_id,
                provider_name,
                ..
            } => {
                // Headless: no TUI modal — print how to auth. Spawn is already
                // blocked (no silent parent fallback); user must re-run after login.
                out.notice(&format!(
                    "not signed in to {provider_name} - subagent blocked. Sign in with `nur auth login --provider {provider_id}` (or export its API key), then run again"
                ));
            }
            AgentEvent::FusionLoginRequired {
                provider_id,
                provider_name,
                ..
            } => {
                out.notice(&format!(
                    "not signed in to {provider_name} - fusion blocked. Run `nur` then `/auth` or `/provider {provider_id}`, then retry"
                ));
            }
            AgentEvent::PlanSubmitted(text) => out.status(&format!("plan\n{text}")),
            // No masked prompt here: the request is answered "no user" when
            // `respond` drops, and the user is told how to save it.
            AgentEvent::SecretRequest { name, .. } => out.notice(&format!(
                "the agent asked for ${name} - save it with `nur secrets set {name}`, then run again"
            )),
            AgentEvent::Done {
                session,
                usage,
                result,
                exit_code,
                ..
            } => {
                // A limit or an outage: wait it out in place and continue the
                // same session (`agent::resume`), unless Ctrl+C.
                if let Err(error) = &result {
                    resume_attempts += 1;
                    let now = agent::resume::now_secs();
                    if let Some(plan) =
                        agent::resume::plan(error, resume_attempts, &auto_continue, now)
                    {
                        out.notice(&format!(
                            "{} · Ctrl+C stops",
                            agent::resume::describe(&plan, now)
                        ));
                        let wait = std::time::Duration::from_secs(plan.at.saturating_sub(now));
                        let stopped = tokio::select! {
                            _ = tokio::time::sleep(wait) => false,
                            _ = tokio::signal::ctrl_c() => true,
                        };
                        if !stopped {
                            let (next_tx, next_rx) = tokio::sync::mpsc::unbounded_channel();
                            rx = next_rx;
                            agent::spawn_turn(
                                runner.clone(),
                                *session,
                                *usage,
                                agent::resume::CONTINUE_PROMPT.to_string(),
                                next_tx,
                                cancel.clone(),
                            );
                            continue;
                        }
                    }
                }
                final_usage = Some(usage);
                final_result = result;
                final_code = exit_code;
                break;
            }
        }
    }

    crate::agent::mailbox::stop_live_watch(&peer_cwd, &peer_session_id);

    // The probe usually lands during the first request; a run that ended
    // first still reports it rather than dropping the line.
    if out.layers_pending() {
        if let Ok(Some(layers)) =
            tokio::time::timeout(std::time::Duration::from_secs(6), layers_rx.recv()).await
        {
            out.layers(&layers);
        }
    }

    // A declared blocker is a legal ending with its own exit code, so a
    // caller can route it to a human without parsing the answer.
    let blocked = final_result
        .as_ref()
        .ok()
        .and_then(|text| agent::goal::find_blocker(text));
    if blocked.is_some() && final_code == error::exit::OK {
        final_code = error::exit::BLOCKED;
    }

    let code = out.finish(Outcome {
        result: final_result,
        exit_code: final_code,
        blocked,
        session_id: &session_id,
        model: &model,
        provider: &provider,
        usage: final_usage.as_ref().map(|u| u.session_usage()),
    });
    Ok(code)
}

/// Continuous / sovereign mode: loop headless turns on one session toward a
/// goal until the model replies `DONE`, Ctrl+C, or `--max-iters`. Ported from
/// wizard's `--continuous`. Tools auto-approve only with `--yes` (or
/// `--mode auto`); otherwise each mutating call asks on stderr, like
/// `nur run` without `-y`. The per-turn agent loop auto-compacts context so
/// long missions stay bounded.
#[allow(clippy::too_many_arguments)]
async fn run_continuous(
    client: ApiClient,
    cfg: Config,
    cwd: PathBuf,
    session: Session,
    usage: UsageTracker,
    goal: &str,
    permission_mode: SharedMode,
    verbose: bool,
    max_iters: u32,
    yes: bool,
) -> Result<i32> {
    use error::exit;
    if yes {
        permission_mode.set(PermissionMode::Auto);
    }
    ade::disable_terminal_title();
    layers::announce(&cfg, |layers| eprintln!("{}", layers::status_line(&layers)));
    let quality_gate = cfg.quality_gate.clone();
    let ts_cfg = cfg.typesafe.clone();
    let auto_continue = cfg.auto_continue.clone();
    // Captured before `cfg` moves into the runner, for the interactive
    // approval prompt below.
    let notify = (cfg.notifications.chime, cfg.notifications.command.clone());
    let mut resume_attempts = 0u32;

    let runner = Arc::new(AgentRunner {
        client,
        config: cfg,
        cwd: cwd.clone(),
        permission_mode: permission_mode.clone(),
        approved_tools: Arc::new(Mutex::new(HashSet::new())),
        tools: tools::ToolHost::default(),
        permissions: agent::SharedPermissions::load(&cwd),
        hooks: agent::hooks::HooksConfig::load(),
        is_subagent: false,
        interactive_children: false,
        prewalk_override: Arc::new(Mutex::new(None)),
        approved_domains: Arc::new(Mutex::new(HashSet::new())),
        subagent_depth: 0,
    });

    let cancel = tokio_util::sync::CancellationToken::new();
    {
        let c = cancel.clone();
        tokio::spawn(async move {
            let _ = tokio::signal::ctrl_c().await;
            c.cancel();
        });
    }

    theme::print_info(&format!("continuous · goal: {goal}"));
    if permission_mode.get().auto_approves() {
        theme::print_info("auto-approving tools (--yes) · Ctrl+C stops after the current step");
    } else {
        theme::print_info(
            "manual approval per mutating tool (pass --yes to auto-approve) · Ctrl+C stops after the current step",
        );
    }
    if max_iters > 0 {
        theme::print_info(&format!("continuous · max {max_iters} steps"));
    }

    // Held in Options so the loop stays move-safe: each turn takes ownership and
    // hands them back via `Done`. If a turn's task ever dies without `Done`, they
    // stay `None` and the final save is simply skipped.
    let mut session = Some(session);
    let mut usage = Some(usage);
    let mut iter = 0u32;
    let mut errors_in_a_row = 0u32;
    // Steps with no tool activity and no DONE: a model that stalls out
    // without declaring `BLOCKED:` would otherwise burn `max_iters` doing
    // nothing. Three idle steps in a row stops the run with the stall shown.
    let mut idle_in_a_row = 0u32;
    // Exit code of the step that ended the run; the loop's own stops (Ctrl+C,
    // max steps, BLOCKED, stall) set it explicitly.
    let mut last_exit_code = exit::OK;
    let mut final_code = exit::OK;

    loop {
        if cancel.is_cancelled() {
            theme::print_info("continuous · stopped (Ctrl+C)");
            final_code = exit::CANCELLED;
            break;
        }
        iter += 1;
        if max_iters > 0 && iter > max_iters {
            theme::print_info(&format!("continuous · reached max {max_iters} steps"));
            final_code = exit::BUDGET;
            break;
        }
        theme::print_info(&format!("── step {iter} ──"));

        let prompt = agent::continuous::continuous_prompt(goal, iter);
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let (Some(sess), Some(usg)) = (session.take(), usage.take()) else {
            break;
        };
        agent::spawn_turn(runner.clone(), sess, usg, prompt, tx, cancel.clone());

        let mut midline = false;
        type ContinuousTurnResult = (
            Box<Session>,
            Box<UsageTracker>,
            std::result::Result<String, String>,
            bool,
        );
        let mut done: Option<ContinuousTurnResult> = None;
        let mut tools_this_step = 0u32;
        while let Some(ev) = rx.recv().await {
            if midline && !matches!(ev, AgentEvent::TextDelta(_)) {
                println!();
                midline = false;
            }
            match ev {
                AgentEvent::TextDelta(d) => {
                    midline = !d.ends_with('\n');
                    print!("{d}");
                    let _ = std::io::stdout().flush();
                }
                // Printed text cannot be taken back; the newline the match
                // guard above already wrote separates the replay from it.
                AgentEvent::StreamRestart { .. } => {
                    theme::print_info("connection dropped - replaying the answer");
                }
                AgentEvent::Status(s) => {
                    if verbose {
                        theme::print_info(&s);
                    }
                }
                AgentEvent::ToolStart { name, args, .. } => {
                    tools_this_step += 1;
                    if verbose {
                        theme::print_tool(&name, &truncate_line(&args, 120));
                    }
                }
                AgentEvent::ToolEnd {
                    name, result, ok, ..
                } => {
                    let result = secrets::redact(&result);
                    if verbose {
                        let tag = if ok { "done" } else { "failed" };
                        theme::print_info(&format!(
                            "{name} {tag}: {}",
                            truncate_line(&result, 160)
                        ));
                    }
                }
                AgentEvent::Done {
                    session: s,
                    usage: u,
                    result,
                    interrupted,
                    exit_code: code,
                } => {
                    last_exit_code = code;
                    done = Some((s, u, result, interrupted));
                    break;
                }
                // Headless by design: no one to answer. The model gets the
                // redirect text and proceeds, defers, or declares BLOCKED:.
                AgentEvent::QuestionRequest { respond, .. } => {
                    let _ = respond.send(agent::QuestionAnswer::unavailable());
                }
                // Without --yes the mode stays Manual: ask on stderr and read
                // the answer from stdin, exactly like `nur run` without -y.
                AgentEvent::ApprovalRequest {
                    name,
                    args,
                    respond,
                    ..
                } => {
                    crate::notifications::attention(notify.0, &notify.1);
                    let decision = tokio::task::spawn_blocking(move || {
                        eprintln!();
                        eprintln!("  {name} {}", truncate_line(&args, 200));
                        eprint!(
                            "  approve? [y]es / [a]lways ({}) / [N]o: ",
                            agent::permissions::session_grant_label(&name, &args)
                        );
                        let mut line = String::new();
                        let _ = std::io::stdin().read_line(&mut line);
                        match line.trim().to_lowercase().as_str() {
                            "y" | "yes" => ApprovalDecision::Approve,
                            "a" | "always" => ApprovalDecision::ApproveAlways,
                            _ => ApprovalDecision::Deny,
                        }
                    })
                    .await
                    .unwrap_or(ApprovalDecision::Deny);
                    let _ = respond.send(decision);
                }
                _ => {}
            }
        }

        let Some((s, u, result, interrupted)) = done else {
            break;
        };
        session = Some(*s);
        usage = Some(*u);

        match result {
            Ok(text) => {
                errors_in_a_row = 0;
                resume_attempts = 0;
                if interrupted {
                    theme::print_info("continuous · interrupted");
                    final_code = exit::CANCELLED;
                    break;
                }
                match agent::continuous::accept_done(&text, &cwd, &quality_gate) {
                    Ok(true) => {
                        // DONE is a claim, not proof: when the model tracked
                        // the goal with tool `goal` and it is still Active,
                        // the claim is premature - send it back in.
                        let premature = session
                            .as_ref()
                            .and_then(|s| crate::agent::goal::load(&s.id))
                            .is_some_and(|g| g.status == crate::agent::goal::GoalStatus::Active);
                        if premature {
                            theme::print_info(
                                "continuous · DONE claimed but the tracked goal is still \
                                 Active - continuing (call goal action=complete with evidence, \
                                 or declare BLOCKED:)",
                            );
                            if let Some(s) = session.as_mut() {
                                s.push_user(
                                    "[harness] You replied DONE but the tracked goal is still \
                                     Active: no goal action=complete was recorded. Either keep \
                                     working, or call goal action=complete with the evidence \
                                     for every part, or reply BLOCKED: <what you need>.",
                                );
                            }
                            continue;
                        }
                        // A tracked goal already completed in-loop was verified
                        // there; otherwise verify the DONE claim part by part
                        // against the transcript before it counts.
                        let tracked_done = session
                            .as_ref()
                            .and_then(|s| crate::agent::goal::load(&s.id))
                            .is_some_and(|g| g.status == crate::agent::goal::GoalStatus::Completed);
                        if !tracked_done {
                            let parts = crate::agent::goal::split_parts(goal);
                            let evidence = session
                                .as_ref()
                                .map(|s| {
                                    crate::agent::goal::completion_evidence(&s.input_items, 12_000)
                                })
                                .unwrap_or_default();
                            let state = serde_json::json!({ "goal": goal, "evidence": evidence });
                            let verify_cfg = ts_cfg.clone();
                            let verdict = tokio::task::spawn_blocking(move || {
                                crate::agent::goal::verify_completion(&verify_cfg, &parts, &state)
                            })
                            .await
                            .unwrap_or_else(|_| {
                                crate::agent::goal::GoalVerification { parts: Vec::new() }
                            });
                            if !verdict.unavailable() && !verdict.parts.is_empty() {
                                if verdict.passed() {
                                    theme::print_ok(&format!(
                                        "continuous · goal complete (DONE, Jev verified {})",
                                        verdict.summary()
                                    ));
                                    break;
                                }
                                let detail = verdict
                                    .confident_failures()
                                    .iter()
                                    .map(|(part, conf)| {
                                        format!("- {part} (confidently not done, conf {conf:.2})")
                                    })
                                    .collect::<Vec<_>>()
                                    .join("\n");
                                theme::print_info(
                                    "continuous · DONE rejected by Jev verification - continuing",
                                );
                                if let Some(s) = session.as_mut() {
                                    s.push_user(&format!(
                                        "[harness] DONE rejected: Jev judged these goal parts \
                                         NOT done against the transcript evidence:\n{detail}\n\
                                         Keep working the failed parts. Reply DONE only when \
                                         every part is done and verified, or BLOCKED: <what \
                                         you need>."
                                    ));
                                }
                                continue;
                            }
                        }
                        theme::print_ok("continuous · goal complete (DONE)");
                        break;
                    }
                    Ok(false) => {
                        // A declared blocker is a legal ending: report it and
                        // stop instead of burning steps to max_iters.
                        if let Some(blocker) = crate::agent::goal::find_blocker(&text) {
                            theme::print_info("continuous · goal BLOCKED - needs you; stopping");
                            theme::print_info(&format!("blocked: {blocker}"));
                            final_code = exit::BLOCKED;
                            break;
                        }
                        if tools_this_step == 0 {
                            idle_in_a_row += 1;
                            if idle_in_a_row >= 3 {
                                theme::print_info(
                                    "continuous · 3 steps with no tool activity and no \
                                     DONE/BLOCKED - stopping (model stalled; re-run with \
                                     a smaller-scoped goal)",
                                );
                                final_code = exit::GENERAL;
                                break;
                            }
                        } else {
                            idle_in_a_row = 0;
                        }
                    }
                    Err(gate_err) => {
                        // Prime pattern: failed quality gate returns output to the agent.
                        theme::print_info(&format!(
                            "continuous · DONE rejected by quality gate — continuing\n{gate_err}"
                        ));
                        if let Some(s) = session.as_mut() {
                            s.push_user(&format!(
                                "[harness] Quality gate failed after you said DONE:\n{gate_err}\n\
                                 Fix the failures and only reply DONE when the gate would pass."
                            ));
                        }
                    }
                }
            }
            Err(e) => {
                // A usage limit or an outage is waited out (`agent::resume`):
                // the step runs again once it lifts and is not counted as an
                // error or against max steps.
                resume_attempts += 1;
                let now = agent::resume::now_secs();
                if let Some(plan) = agent::resume::plan(&e, resume_attempts, &auto_continue, now) {
                    theme::print_info(&format!(
                        "continuous · {} · Ctrl+C stops",
                        agent::resume::describe(&plan, now)
                    ));
                    let wait = std::time::Duration::from_secs(plan.at.saturating_sub(now));
                    tokio::select! {
                        _ = tokio::time::sleep(wait) => {}
                        _ = cancel.cancelled() => {}
                    }
                    iter -= 1;
                    continue;
                }
                errors_in_a_row += 1;
                theme::print_info(&format!("continuous · step error: {e}"));
                if errors_in_a_row >= 3 {
                    theme::print_info("continuous · 3 errors in a row — stopping");
                    final_code = if last_exit_code == exit::OK {
                        exit::GENERAL
                    } else {
                        last_exit_code
                    };
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_secs(2 * errors_in_a_row as u64))
                    .await;
            }
        }
    }

    if let Some(s) = session {
        let _ = s.save();
    }
    Ok(final_code)
}

use headless::truncate_line;

#[cfg(test)]
mod child_env_tests {
    use clap::CommandFactory;

    /// nur exports NUR_MODEL to its own children. If clap bound `--model` to
    /// that variable, every child session would inherit the parent's model as
    /// if the user had typed it. Checked on clap's own argument table, so no
    /// process environment is mutated (env edits in tests race).
    #[test]
    fn model_flag_never_reads_the_inherited_environment() {
        let cmd = super::cli::Cli::command();
        let model = cmd
            .get_arguments()
            .find(|a| a.get_id() == "model")
            .expect("--model exists");
        assert!(model.get_env().is_none(), "--model must not read NUR_MODEL");
    }
}
