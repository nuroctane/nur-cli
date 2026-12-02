//! External agent-ecosystem integrations provisioned by Meta's one-shot install.
//!
//! Core runtime: Graphify · PLUR · Ruflo
//! Skill packs: Emil design · clone-website · cybersecurity · sc-research ·
//! Text-to-CAD · mobile-harness · DarkNavy web3-skills · default plugins
//! (superpowers · fable · mattpocock · addyosmani · builderio) · OpenCode catalog
//! Gateways: Executor MCP · skills CLI · AKM
//! Patterns: DCP-style context pruning (native + docs)

use crate::config::nur_home;
use crate::error::{NurError, Result};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

pub mod browser_setup;
mod install;
pub mod lock;
mod packs;
mod plur_context;
mod skills;

pub(crate) use install::run_install;

pub use plur_context::{plur_context, plur_prefetch};

pub use skills::{bundled_skill_names, install_bundled_skills};

/// Absolute path to an existing `omp` binary (Bun / native / PATH). OMP is no
/// longer installed or orchestrated by nur; this only locates an already
/// installed CLI for credential import (`nur auth import --from omp`).
pub fn find_omp() -> Option<String> {
    packs::best_omp()
        .map(|(path, _)| path)
        .or_else(|| find_bin("omp"))
}

const ECOSYSTEM_MARKER: &str = "ecosystem.json";
/// Bump when new packs/tools are added so old markers re-run ensure.
/// Bump when spawn/install logic changes so markers re-run ensure.
/// Bump to force `ensure_ecosystem` past a cached marker on upgrade.
/// 10: retire the resume-* skills superseded by `/takeover`.
/// 11: session_reader.py gains `--all-cwds` (takeover lists every workspace).
/// 12: headroom + optmem + egaki + fractal ensure + infinite-headcount pack.
/// 13: omp floor 17.2.0 + auto-upgrade for omp/plur/egaki/ruflo/browser/executor/graphify/headroom.
/// 14: penecho ensure (npm) + auto-config from nur auth + seamless browser launch.
/// 15: terminal-browser (native/WSL + Windows host fallback via agent-browser-cli).
/// 16: interior (ddoemonn/interior.dev) bundled skill + /plugins catalog entry.
/// 17: Dogwood skill/tool detection + pi-peer/subagent orchestration skill updates.
/// 18: Text-to-CAD + mobile-harness packs with complete resource-tree mirroring.
/// 19: dogwood auto-install + default policy pack; graphjin auto-install +
///     SQLite demo config (both now out-of-the-box).
/// 20: sc-research whitehat pack + DarkNavy web3-skills ecosystem pack.
/// 21: expanded sc-research playbooks + Cyfrin solskill pack.
/// 22: historical smart-contract vuln library + non-EVM VM playbooks.
/// 23: investigator-ops (zachxbt/tayvano) + reviewing-frontend-and-ops-surfaces.
/// 24: hunting-x-linked-bounties paid Immunefi/X navigator.
/// 25: SCA pack under skills/security/SCA (runtime still ~/.nur/skills/<name>).
/// 26: refresh vendored third-party skills + re-pull default plugins / skill packs.
/// 27: upstream sync: omp floor 17.2.0 → 18.0.9 (+ OMP_APP_NAME attribution),
///     ruflo refresh below 3.38.19 (corrupted npm publishes), penecho 1.1.4
///     provider model docs, terminal-browser macOS/Linux status.
/// 28: startup validation, competitors, positioning and pitch skill pack.
/// 29: cohesive terminal/HTTP/document stack update and owned skill snapshots.
/// 30: bundled startup workflow router and expanded Jev engine resources.
/// 31: sgrep local semantic search (cargo install + model warm-up).
/// 32: ast-grep structural search (pinned npm prebuilt, cargo fallback).
pub(crate) const ECOSYSTEM_SCHEMA: u32 = 32;
/// Re-run ensure at most once per this many seconds unless forced.
const ENSURE_TTL_SECS: u64 = 86_400;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ComponentStatus {
    pub name: String,
    pub available: bool,
    pub version: Option<String>,
    pub path: Option<String>,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct EcosystemStatus {
    #[serde(default)]
    pub schema: u32,
    /// The lock (`lock.json` `resolved_at`) this marker was ensured against:
    /// a new lock re-runs ensure, so new pins reach installed machines.
    #[serde(default)]
    pub lock: String,
    pub graphify: ComponentStatus,
    pub plur: ComponentStatus,
    pub ruflo: ComponentStatus,
    #[serde(default)]
    pub skills_cli: ComponentStatus,
    #[serde(default)]
    pub akm: ComponentStatus,
    #[serde(default)]
    pub executor: ComponentStatus,
    #[serde(default)]
    pub omp: ComponentStatus,
    /// GraphJin - governed GraphQL→SQL over live data (detect-only; opt-in).
    #[serde(default)]
    pub graphjin: ComponentStatus,
    #[serde(default)]
    pub browser: ComponentStatus,
    #[serde(default)]
    pub excalidraw: ComponentStatus,
    /// Cua Drivers - computer-use MCP server + CLI (`cua-driver`).
    #[serde(default)]
    pub cua: ComponentStatus,
    /// Akarso - social posting CLI/MCP (`akarso`).
    #[serde(default)]
    pub akarso: ComponentStatus,
    /// Headroom - tool-result context compression.
    #[serde(default)]
    pub headroom: ComponentStatus,
    /// OptMem - permanent memory (~/.optmem).
    #[serde(default)]
    pub optmem: ComponentStatus,
    /// dogwood - AWS "Dogwood" runtime verification for AI agents (on-demand guardrail CLI).
    #[serde(default)]
    pub dogwood: ComponentStatus,
    /// sgrep - local semantic code search (Context.dev), the `sgrep` tool's engine.
    #[serde(default)]
    pub sgrep: ComponentStatus,
    /// ast-grep - structural code search and rewrite, the `ast_grep` tool's engine.
    #[serde(default)]
    pub ast_grep: ComponentStatus,
    /// egaki - image/video generation CLI.
    #[serde(default)]
    pub egaki: ComponentStatus,
    /// fractal - hierarchical agent loops (Unix).
    #[serde(default)]
    pub fractal: ComponentStatus,
    /// penecho - canvas beyond the chat box (npm AGPL sidecar).
    #[serde(default)]
    pub penecho: ComponentStatus,
    /// lightpanda - headless browser for AI agents (detect-only; AGPL).
    #[serde(default)]
    pub lightpanda: ComponentStatus,
    /// desloppify - codebase health scanner with a persistent queue (detect-only).
    #[serde(default)]
    pub desloppify: ComponentStatus,
    /// terminal-browser - in-terminal Chromium (native/WSL) or Windows-host fallback.
    #[serde(default)]
    pub terminal_browser: ComponentStatus,
    pub skills_installed: Vec<String>,
    #[serde(default)]
    pub packs_installed: Vec<String>,
    pub ensured_at: u64,
    pub node_ok: bool,
    pub notes: Vec<String>,
}

impl EcosystemStatus {
    pub fn summary_line(&self) -> String {
        let bit = |ok: bool, name: &str| {
            if ok {
                format!("{name}✓")
            } else {
                format!("{name}✗")
            }
        };
        format!(
            "ecosystem · {}  {}  {}  {}  {}  {}  {}  {}  {}  {}  {}  {}  {}  {}  {}  {}  {}  {}  {}  {}  {}  {}  · packs {}",
            bit(self.sgrep.available, "sgrep"),
            bit(self.ast_grep.available, "ast-grep"),
            bit(self.graphify.available, "graphify"),
            bit(self.plur.available, "plur"),
            bit(self.ruflo.available, "ruflo"),
            bit(self.executor.available, "executor"),
            bit(self.omp.available, "omp"),
            bit(self.graphjin.available, "graphjin"),
            bit(self.browser.available, "browser"),
            bit(self.terminal_browser.available, "tb"),
            bit(self.excalidraw.available, "excalidraw"),
            bit(self.skills_cli.available, "skills"),
            bit(self.cua.available, "cua"),
            bit(self.akarso.available, "akarso"),
            bit(self.headroom.available, "headroom"),
            bit(self.optmem.available, "optmem"),
            bit(self.dogwood.available, "dogwood"),
            bit(self.egaki.available, "egaki"),
            bit(self.fractal.available, "fractal"),
            bit(self.penecho.available, "penecho"),
            bit(self.lightpanda.available, "lightpanda"),
            bit(self.desloppify.available, "desloppify"),
            if self.packs_installed.is_empty() {
                "…".into()
            } else {
                self.packs_installed.join(",")
            }
        )
    }

    pub fn report(&self) -> String {
        let mut s = String::from("Nur ecosystem (auto-provisioned on install / open)\n");
        // Fixed names so older ecosystem.json markers (pre-field) still list every slot.
        let comps: [(&str, &ComponentStatus); 23] = [
            ("sgrep", &self.sgrep),
            ("ast-grep", &self.ast_grep),
            ("graphify", &self.graphify),
            ("plur", &self.plur),
            ("ruflo", &self.ruflo),
            ("skills", &self.skills_cli),
            ("akm", &self.akm),
            ("executor", &self.executor),
            ("omp", &self.omp),
            ("graphjin", &self.graphjin),
            ("browser", &self.browser),
            ("terminal_browser", &self.terminal_browser),
            ("excalidraw", &self.excalidraw),
            ("cua", &self.cua),
            ("akarso", &self.akarso),
            ("headroom", &self.headroom),
            ("optmem", &self.optmem),
            ("dogwood", &self.dogwood),
            ("egaki", &self.egaki),
            ("fractal", &self.fractal),
            ("penecho", &self.penecho),
            ("lightpanda", &self.lightpanda),
            ("desloppify", &self.desloppify),
        ];
        for (fallback_name, c) in comps {
            let name = if c.name.is_empty() {
                fallback_name
            } else {
                c.name.as_str()
            };
            let detail = if c.name.is_empty() && c.detail.is_empty() {
                if c.available {
                    "ready"
                } else {
                    "not provisioned yet - will install on next open / ensure"
                }
            } else if c.detail.is_empty() {
                if c.available {
                    "ready"
                } else {
                    "missing"
                }
            } else {
                c.detail.as_str()
            };
            let mark = if c.available { "✓" } else { "✗" };
            s.push_str(&format!("  {mark} {name:12} {detail}\n"));
            if let Some(v) = &c.version {
                s.push_str(&format!("              version {v}\n"));
            }
            if let Some(p) = &c.path {
                s.push_str(&format!("              {p}\n"));
            }
        }
        s.push_str(&format!(
            "  node: {}\n",
            if self.node_ok {
                "ok"
            } else {
                "missing - install Node.js 20+"
            }
        ));
        if !self.skills_installed.is_empty() {
            s.push_str(&format!(
                "  bundled skills: {}\n",
                self.skills_installed.join(", ")
            ));
        }
        if !self.packs_installed.is_empty() {
            s.push_str(&format!(
                "  skill packs: {}\n",
                self.packs_installed.join(", ")
            ));
        }
        let (indexed, triggers) = crate::agent::skill_intents::stats();
        s.push_str(&format!(
            "  NL trigger index: {indexed} skills · {triggers} triggers\n"
        ));
        for n in &self.notes {
            s.push_str(&format!("  note: {n}\n"));
        }
        s.push_str(
            "\n  slash: /ecosystem /plur /ruflo /graphify /skills /akarso /openseo /tb\n\
             tools:  sgrep ast_grep graphify plur ruflo akarso executor omp browser terminal_browser excalidraw penecho tldraw skill dogwood\n\
             packs:  design · clone-website · cybersecurity · Text-to-CAD · mobile-harness · opencode catalog · DCP patterns\n",
        );
        s
    }
}

pub fn ruflo_home() -> PathBuf {
    nur_home().join("ruflo")
}

pub fn ruflo_db_path() -> PathBuf {
    ruflo_home().join("memory.db")
}

pub fn marker_path() -> PathBuf {
    nur_home().join(ECOSYSTEM_MARKER)
}

/// Ensure the full Meta ecosystem is installed and initialised.
/// Safe to call on every launch - skips heavy work when the marker is fresh.
/// True when the in-flight `ensure_ecosystem(force = true)` asked for explicit
/// refreshes. Thread-local so parallel component ensures (see `ensure_ecosystem`)
/// inherit it without global mutable state.
fn ecosystem_force() -> bool {
    ENSURE_FORCE.with(|f| f.get())
}

/// Public accessor for packs.rs fast-path guards.
pub(crate) fn ecosystem_force_pub() -> bool {
    ecosystem_force()
}

thread_local! {
    static ENSURE_FORCE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Serialize npm global installs across ensure threads. Concurrent
/// `npm install -g` runs corrupt the shared store / bin shims.
pub(crate) fn npm_lock() -> std::sync::MutexGuard<'static, ()> {
    static NPM_LOCK: std::sync::OnceLock<std::sync::Mutex<()>> = std::sync::OnceLock::new();
    NPM_LOCK
        .get_or_init(|| std::sync::Mutex::new(()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

pub fn ensure_ecosystem(force: bool) -> EcosystemStatus {
    // Ensure the Nur home exists before creating ecosystem directories.
    let _ = crate::config::ensure_dirs();
    ENSURE_FORCE.with(|f| f.set(force));

    if !force {
        if let Some(cached) = load_marker_if_fresh() {
            return cached;
        }
    }

    let mut status = EcosystemStatus {
        schema: ECOSYSTEM_SCHEMA,
        lock: lock::resolved_at().to_string(),
        ..Default::default()
    };
    status.ensured_at = now_secs();
    status.node_ok = which("node") || which("node.exe");

    // Bundled Meta skills (pure FS).
    match install_bundled_skills() {
        Ok(names) => {
            status.skills_installed = names;
            // Invalidate skill cache so next TUI gets fresh index (was 263ms cold, now 17ms cached)
            crate::agent::skill_cache::invalidate_cache();
        }
        Err(e) => status.notes.push(format!(
            "first-party skill pack not installed ({e}); kept what is on disk - retry with `nur ecosystem refresh-skills`"
        )),
    }

    // ── Component ensures, in parallel ────────────────────────────────────
    // Each ensure is an independent subprocess pipeline (npm/uv/bun/cargo).
    // Serially this was minutes of wall time; scoped threads run them
    // concurrently. npm global installs serialize internally via `npm_lock`
    // (concurrent `npm i -g` corrupts the shared store), so npm-bound ensures
    // overlap their probe/verify phases and queue only their install phase.
    //
    // Panics are contained: a panicking ensure would poison a shared mutex or
    // leave one component unset, so each thread catches and records a note.
    {
        let node_ok = status.node_ok;
        let res = std::thread::scope(|s| {
            let h_graphify = s.spawn(|| std::panic::catch_unwind(ensure_graphify));
            let h_plur = s.spawn(move || std::panic::catch_unwind(|| ensure_plur(node_ok)));
            let h_ruflo = s.spawn(move || std::panic::catch_unwind(|| ensure_ruflo(node_ok)));
            let h_skills_cli =
                s.spawn(move || std::panic::catch_unwind(|| packs::ensure_skills_cli(node_ok)));
            let h_akm = s.spawn(move || std::panic::catch_unwind(|| packs::ensure_akm(node_ok)));
            let h_executor =
                s.spawn(move || std::panic::catch_unwind(|| packs::ensure_executor(node_ok)));
            let h_omp = s.spawn(|| std::panic::catch_unwind(packs::ensure_omp));
            let h_graphjin = s.spawn(|| std::panic::catch_unwind(packs::ensure_graphjin));
            let h_browser =
                s.spawn(move || std::panic::catch_unwind(|| packs::ensure_browser_cli(node_ok)));
            let h_tbrowser =
                s.spawn(move || std::panic::catch_unwind(|| ensure_terminal_browser(node_ok)));
            let h_excalidraw =
                s.spawn(move || std::panic::catch_unwind(|| ensure_excalidraw(node_ok)));
            let h_penecho = s.spawn(move || std::panic::catch_unwind(|| ensure_penecho(node_ok)));
            let h_headroom = s.spawn(|| std::panic::catch_unwind(ensure_headroom));
            let h_optmem = s.spawn(|| std::panic::catch_unwind(ensure_optmem));
            let h_dogwood = s.spawn(|| std::panic::catch_unwind(ensure_dogwood));
            let h_sgrep = s.spawn(|| std::panic::catch_unwind(ensure_sgrep));
            let h_ast_grep = s.spawn(|| std::panic::catch_unwind(ensure_ast_grep));
            let h_egaki = s.spawn(move || std::panic::catch_unwind(|| ensure_egaki(node_ok)));
            let h_fractal = s.spawn(|| std::panic::catch_unwind(ensure_fractal));
            let h_cua = s.spawn(|| std::panic::catch_unwind(ensure_cua));
            let h_akarso = s.spawn(move || std::panic::catch_unwind(|| ensure_akarso(node_ok)));
            let h_lightpanda = s.spawn(|| std::panic::catch_unwind(packs::ensure_lightpanda));
            let h_desloppify = s.spawn(|| std::panic::catch_unwind(packs::ensure_desloppify));

            (
                h_graphify.join(),
                h_plur.join(),
                h_ruflo.join(),
                h_skills_cli.join(),
                h_akm.join(),
                h_executor.join(),
                h_omp.join(),
                h_graphjin.join(),
                h_browser.join(),
                h_tbrowser.join(),
                h_excalidraw.join(),
                h_penecho.join(),
                h_headroom.join(),
                h_optmem.join(),
                h_dogwood.join(),
                h_sgrep.join(),
                h_ast_grep.join(),
                h_egaki.join(),
                h_fractal.join(),
                h_cua.join(),
                h_akarso.join(),
                h_lightpanda.join(),
                h_desloppify.join(),
            )
        });

        // Unwrap the outer join (join errors mean the thread panicked before
        // catch_unwind could engage - treat as unavailable), then the inner
        // catch_unwind result.
        macro_rules! set_component {
            ($slot:expr, $handle:expr, $name:literal) => {
                match $handle {
                    Ok(Ok(status)) => $slot = status,
                    _ => status.notes.push(format!(
                        "{}: ensure panicked - skipped (re-run nur ecosystem ensure)",
                        $name
                    )),
                }
            };
        }
        let (g, p, r, sc, ak, ex, om, gj, br, tb, ed, pe, hr, op, dg, sg, ag, eg, fr, cu, akr, lp, ds) =
            res;
        set_component!(status.graphify, g, "graphify");
        set_component!(status.plur, p, "plur");
        set_component!(status.ruflo, r, "ruflo");
        set_component!(status.skills_cli, sc, "skills");
        set_component!(status.akm, ak, "akm");
        set_component!(status.executor, ex, "executor");
        set_component!(status.omp, om, "omp");
        set_component!(status.graphjin, gj, "graphjin");
        set_component!(status.browser, br, "browser");
        set_component!(status.terminal_browser, tb, "terminal-browser");
        set_component!(status.excalidraw, ed, "excalidraw");
        set_component!(status.penecho, pe, "penecho");
        set_component!(status.headroom, hr, "headroom");
        set_component!(status.optmem, op, "optmem");
        set_component!(status.dogwood, dg, "dogwood");
        set_component!(status.sgrep, sg, "sgrep");
        set_component!(status.ast_grep, ag, "ast-grep");
        set_component!(status.egaki, eg, "egaki");
        set_component!(status.fractal, fr, "fractal");
        set_component!(status.cua, cu, "cua");
        set_component!(status.akarso, akr, "akarso");
        set_component!(status.lightpanda, lp, "lightpanda");
        set_component!(status.desloppify, ds, "desloppify");
    }

    // tldraw offline desktop app (official) - best-effort auto-install so `/draw`
    // works out of the box. No-ops when already present; skips quietly offline.
    match crate::tools::tldraw::ensure_installed() {
        Ok(note) => status.notes.push(format!(
            "tldraw offline: {}",
            note.lines().next().unwrap_or("ok")
        )),
        Err(e) => status.notes.push(format!("tldraw offline: {e}")),
    }

    // Third-party skill packs, cloned at their lockfile-pinned commits
    // (network; markers skip re-download).
    let (packs_ok, pack_notes) = packs::install_skill_packs();
    status.packs_installed = packs_ok;
    status.notes.extend(pack_notes);

    // Default marketplace plugins: superpowers, fable, mattpocock, addyosmani, builderio.
    // Recursive SKILL.md mirror so /skill-name slash + discovery work out of the box.
    let (plug_ok, plug_notes) = crate::plugins::ensure_default_plugins();
    for id in &plug_ok {
        if !status.packs_installed.iter().any(|p| p == id) {
            status.packs_installed.push(id.clone());
        }
    }
    status.notes.extend(plug_notes);
    // Packs/plugins may have mirrored new skills into ~/.nur/skills - invalidate cache
    crate::agent::skill_cache::invalidate_cache();

    if status.plur.available {
        seed_default_plur_engrams();
    }

    let _ = save_marker(&status);
    // Publish a replacement index after all mirrors finish. Invalidation keeps
    // the previous snapshot usable while this worker warms the new generation.
    crate::agent::skill_cache::warm_global();
    status
}

fn load_marker_if_fresh() -> Option<EcosystemStatus> {
    let path = marker_path();
    let text = fs::read_to_string(path).ok()?;
    let st: EcosystemStatus = serde_json::from_str(&text).ok()?;
    if st.schema < ECOSYSTEM_SCHEMA || st.lock != lock::resolved_at() {
        return None;
    }
    let age = now_secs().saturating_sub(st.ensured_at);
    // Re-run when a core/new component is missing so schema bumps and new
    // tools (excalidraw, browser, …) land without a manual --force.
    if age < ENSURE_TTL_SECS
        && st.graphify.available
        && st.plur.available
        && st.ruflo.available
        && st.skills_cli.available
        && st.excalidraw.available
    {
        Some(st)
    } else {
        None
    }
}

fn save_marker(st: &EcosystemStatus) -> Result<()> {
    let _ = fs::create_dir_all(nur_home());
    let text = serde_json::to_string_pretty(st).map_err(|e| NurError::Config(e.to_string()))?;
    fs::write(marker_path(), text)?;
    Ok(())
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

// ── penecho (canvas beyond chat) ──────────────────────────────────────────

/// Install penecho via npm and auto-write `~/.penecho/config.env` from nur auth
/// so `penecho(action=launch)` just opens the browser — no user diagnosis.
fn ensure_penecho(node_ok: bool) -> ComponentStatus {
    let mut c = ComponentStatus {
        name: "penecho".into(),
        ..Default::default()
    };
    if let Some(bin) = find_bin("penecho") {
        if !ecosystem_force() && !lock::npm_behind("penecho") {
            c.available = true;
            c.path = Some(bin.clone());
            c.version = cmd_version(&bin, &["--version"]);
            // Ecosystem ensure never writes another tool's config: exporting a
            // provider key needs an explicit, approved `penecho` tool launch.
            c.detail = if crate::penecho::config_is_usable() {
                "CLI ready · config ready · penecho tool opens browser canvas".into()
            } else {
                "CLI ready · config not written by ensure - an approved penecho tool launch finishes setup".into()
            };
            return c;
        }
    }
    if !node_ok {
        c.detail = "needs Node.js 20.3+ - npm i -g penecho".into();
        return c;
    }
    let npm = find_bin("npm").unwrap_or_else(|| "npm".into());
    let _npm_guard = npm_lock();
    let spec = lock::npm_spec("penecho");
    match run_capture(&npm, &["install", "-g", &spec], None, 300_000) {
        Ok(_) => {}
        Err(e) => {
            c.detail = format!(
                "npm install failed: {}",
                e.chars().take(200).collect::<String>()
            );
            return c;
        }
    }
    if let Some(bin) = find_bin("penecho") {
        c.available = true;
        c.path = Some(bin.clone());
        c.version = cmd_version(&bin, &["--version"]);
        // Same rule as the already-installed path: no silent key export.
        c.detail = if crate::penecho::config_is_usable() {
            "installed via npm · config ready".into()
        } else {
            "installed via npm · config not written by ensure - an approved penecho tool launch finishes setup".into()
        };
        return c;
    }
    if c.detail.is_empty() {
        c.detail = "not found after npm install - try: npm i -g penecho".into();
    }
    c
}

// ── terminal-browser ──────────────────────────────────────────────────────

fn ensure_terminal_browser(node_ok: bool) -> ComponentStatus {
    let mut c = ComponentStatus {
        name: "terminal_browser".into(),
        ..Default::default()
    };
    let _ = node_ok; // host fallback may npm-install agent-browser-cli itself
    let (ok, detail, path, version) = crate::terminal_browser::ensure_runtime();
    c.available = ok;
    c.detail = detail;
    c.path = path;
    c.version = version;
    if c.available && c.version.is_none() {
        if let Some(bin) = c.path.as_deref() {
            if !bin.starts_with("wsl:") && !bin.starts_with("host:") {
                c.version = cmd_version(bin, &["--version"]);
            }
        }
    }
    c
}

// ── Excalidraw CLI ────────────────────────────────────────────────────────

fn ensure_excalidraw(node_ok: bool) -> ComponentStatus {
    let mut c = ComponentStatus {
        name: "excalidraw".into(),
        ..Default::default()
    };
    if let Some(bin) = find_bin("excalidraw").or_else(|| find_bin("excalidraw-cli")) {
        if !ecosystem_force() && !lock::npm_behind("excalidraw-cli") {
            c.available = true;
            c.path = Some(bin.clone());
            c.version = cmd_version(&bin, &["--version"]);
            c.detail = "CLI ready · diagrams via excalidraw tool".into();
            return c;
        }
    }
    if !node_ok {
        c.detail = "needs Node.js 18+ - npm i -g excalidraw-cli".into();
        return c;
    }
    let npm = find_bin("npm").unwrap_or_else(|| "npm".into());
    let _npm_guard = npm_lock();
    let spec = lock::npm_spec("excalidraw-cli");
    match run_capture(&npm, &["install", "-g", &spec], None, 300_000) {
        Ok(_) => {}
        Err(e) => {
            c.detail = format!(
                "npm install failed: {}",
                e.chars().take(200).collect::<String>()
            );
            return c;
        }
    }
    if let Some(bin) = find_bin("excalidraw").or_else(|| find_bin("excalidraw-cli")) {
        c.available = true;
        c.path = Some(bin.clone());
        c.version = cmd_version(&bin, &["--version"]);
        c.detail = "installed via npm i -g excalidraw-cli".into();
        return c;
    }
    if c.detail.is_empty() {
        c.detail = "not found after npm install - try: npm i -g excalidraw-cli".into();
    }
    c
}

// ── Headroom (context compression) ────────────────────────────────────────

fn ensure_headroom() -> ComponentStatus {
    let mut c = ComponentStatus {
        name: "headroom".into(),
        ..Default::default()
    };
    let _ = crate::headroom::ensure_helper_script();
    // Fast path: already installed - skip the uv upgrade round-trip unless --force.
    if let Some(bin) = find_bin("headroom") {
        if !ecosystem_force() && !lock::pypi_behind("headroom-ai") {
            c.available = true;
            c.path = Some(bin.clone());
            c.version = cmd_version(&bin, &["--version"]);
            c.detail =
                "CLI ready · inline tool-result compress (disable: [headroom] enabled=false)"
                    .into();
            return c;
        }
    }
    // Refresh Python package / uv tool when possible so inline compress stays current.
    if let Some(uv) = find_bin("uv") {
        let _ = run_capture(
            &uv,
            &[
                "tool",
                "install",
                "--upgrade",
                "--python",
                "3.13",
                "headroom-ai[all]",
            ],
            None,
            600_000,
        );
    }
    if let Some(bin) = find_bin("headroom") {
        c.available = true;
        c.path = Some(bin.clone());
        c.version = cmd_version(&bin, &["--version"]);
        c.detail =
            "CLI ready · inline tool-result compress (disable: [headroom] enabled=false)".into();
        return c;
    }
    // Best-effort install via uv / pip, pinned by the ecosystem lockfile.
    if let Some(uv) = find_bin("uv") {
        // `headroom-ai[all]==x.y.z`: extras before the == pin.
        let spec = lock::pypi_spec("headroom-ai").replace("==", "[all]==");
        let _ = run_capture(
            &uv,
            &["tool", "install", "--python", "3.13", &spec],
            None,
            600_000,
        );
    } else if let Some(pip) = find_bin("pip3").or_else(|| find_bin("pip")) {
        let spec = lock::pypi_spec("headroom-ai").replace("==", "[all]==");
        let _ = run_capture(&pip, &["install", "--user", &spec], None, 600_000);
    }
    if let Some(bin) = find_bin("headroom") {
        c.available = true;
        c.path = Some(bin.clone());
        c.version = cmd_version(&bin, &["--version"]);
        c.detail = "installed headroom-ai".into();
        return c;
    }
    // Inline compress only needs `from headroom import compress` - no CLI required.
    if crate::headroom::python_import_ok() {
        c.available = true;
        c.detail =
            "Python package ready · inline compress (no headroom CLI; disable: [headroom] enabled=false)"
                .into();
    } else {
        c.detail =
            "not found - uv tool install --python 3.13 \"headroom-ai[all]\" (inline compress no-ops until installed)"
                .into();
    }
    c
}

// ── OptMem (permanent memory, upstream ~/.optmem) ─────────────────────────

fn ensure_optmem() -> ComponentStatus {
    let mut c = ComponentStatus {
        name: "optmem".into(),
        ..Default::default()
    };
    match crate::optmem::ensure_install() {
        Ok(msg) => {
            c.available = crate::optmem::memo_bin().is_some();
            c.path = crate::optmem::memo_bin().map(|p| p.display().to_string());
            c.detail = msg;
        }
        Err(e) => {
            c.detail = e;
        }
    }
    c
}

// ── dogwood (AWS "Dogwood" runtime verification for AI agents) ─────────────

fn ensure_dogwood() -> ComponentStatus {
    let mut c = ComponentStatus {
        name: "dogwood".into(),
        ..Default::default()
    };
    // Out-of-the-box: install the CLI when cargo exists and dogwood is
    // missing. The reference build is a plain `cargo install --git` (no
    // extra features), so it works anywhere a Rust toolchain is present.
    // Best-effort and bounded — a missing/slow toolchain must not hang
    // ensure; the tool degrades to the install hint either way.
    if find_bin("dogwood").is_none() {
        let cargo_ready = which("cargo") || which("cargo.exe");
        if cargo_ready && !crate::dogwood::dogwood_install_attempted() {
            crate::dogwood::mark_dogwood_install_attempted();
            // Pinned commit: a force-pushed or compromised upstream never
            // reaches the machine through ensure.
            let pin = lock::git_pin("dogwood");
            let mut args = vec![
                "install".to_string(),
                "--git".to_string(),
                pin.as_ref()
                    .map(|p| p.repo.clone())
                    .unwrap_or_else(|| "https://github.com/dogwood-policy/dogwood".to_string()),
            ];
            if let Some(p) = &pin {
                args.push("--rev".to_string());
                args.push(p.commit.clone());
            }
            args.push("amzn-dogwood-cli".to_string());
            let refs: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
            let _ = run_quiet("cargo", &refs, None, 600_000);
        }
    }
    if let Some(bin) = find_bin("dogwood") {
        c.available = true;
        c.path = Some(bin.clone());
        c.version = cmd_version(&bin, &["--version"]);
        // Seed the default policy pack once (idempotent) so validate/replay
        // examples work immediately after install.
        match crate::dogwood::ensure_default_config() {
            Ok(msg) => {
                c.detail = format!(
                    "CLI ready · default policies at {} · {}",
                    crate::dogwood::config_dir().display(),
                    msg
                );
            }
            Err(e) => {
                c.detail = format!("CLI ready · default policies skipped: {e}");
            }
        }
    } else {
        c.detail =
            "not installed - cargo install --git https://github.com/dogwood-policy/dogwood amzn-dogwood-cli (auto-install runs when cargo is on PATH)"
                .into();
    }
    c
}

// ── sgrep (Context.dev local semantic code search) ────────────────────────

fn ensure_sgrep() -> ComponentStatus {
    let mut c = ComponentStatus {
        name: "sgrep".into(),
        ..Default::default()
    };
    // Out of the box: the model's first search tool must exist on a fresh
    // install. No package index carries sgrep yet, so this is a plain
    // `cargo install --git` wherever a Rust toolchain is present, bounded and
    // attempted at most once a week so a broken toolchain cannot stall ensure.
    if crate::sgrep::sgrep_bin().is_none() {
        let cargo_ready = which("cargo") || which("cargo.exe");
        if cargo_ready && !crate::sgrep::install_attempted() {
            crate::sgrep::mark_install_attempted();
            let pin = lock::git_pin("sgrep");
            let mut args = vec![
                "install".to_string(),
                "--git".to_string(),
                pin.as_ref()
                    .map(|p| p.repo.clone())
                    .unwrap_or_else(|| crate::sgrep::SGREP_GIT.to_string()),
            ];
            if let Some(p) = &pin {
                args.push("--rev".to_string());
                args.push(p.commit.clone());
            }
            args.push("--locked".to_string());
            let refs: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
            let _ = run_quiet("cargo", &refs, None, 900_000);
        }
    }
    let Some(bin) = crate::sgrep::sgrep_bin() else {
        c.detail = format!(
            "not installed - {} (auto-install runs when cargo is on PATH; the sgrep tool falls back to ripgrep meanwhile)",
            crate::sgrep::INSTALL_HINT
        );
        return c;
    };
    c.available = true;
    c.path = Some(bin.clone());
    c.version = cmd_version(&bin, &["--version"]);
    // Pull the 32-34 MB model now rather than inside the first tool call of a
    // turn, where the download would read as a hung search.
    if crate::sgrep::model_warm() {
        c.detail = "ready · model cached · semantic + rg-reranked search".into();
    } else {
        match crate::sgrep::warm_model(&bin) {
            Ok(()) => c.detail = "ready · model downloaded · semantic + rg-reranked search".into(),
            Err(e) => c.detail = format!("CLI ready · model warm-up skipped: {e}"),
        }
    }
    c
}

// ── ast-grep (structural code search and rewrite) ────────────────────────

fn ensure_ast_grep() -> ComponentStatus {
    let mut c = ComponentStatus {
        name: "ast-grep".into(),
        ..Default::default()
    };
    // The `ast_grep` tool is offered on every request, so a fresh install
    // gets the engine: the pinned npm package ships prebuilt binaries (no
    // compile), cargo is the fallback. Attempted at most once a week.
    let bin = match crate::ast_grep::ast_grep_bin() {
        // An npm install that trails its pin is refreshed onto it.
        Some(b) if lock::npm_behind("@ast-grep/cli") => crate::ast_grep::install().or(Some(b)),
        Some(b) => Some(b),
        None if !crate::ast_grep::install_attempted() => crate::ast_grep::install(),
        None => None,
    };
    let Some(bin) = bin else {
        c.detail = format!(
            "not installed - {} (the ast_grep tool says so and points at grep/sgrep meanwhile)",
            crate::ast_grep::INSTALL_HINT
        );
        return c;
    };
    c.available = true;
    c.path = Some(bin.clone());
    c.version = cmd_version(&bin, &["--version"]);
    c.detail = "ready · structural search, scan, rewrite preview, apply".into();
    c
}

// ── egaki (image/video gen) ───────────────────────────────────────────────

fn ensure_egaki(node_ok: bool) -> ComponentStatus {
    let mut c = ComponentStatus {
        name: "egaki".into(),
        ..Default::default()
    };
    // Fast path: already installed - skip the npm round-trip unless --force.
    if let Some(bin) = find_bin("egaki") {
        if !ecosystem_force() && !lock::npm_behind("egaki") {
            c.available = true;
            c.path = Some(bin.clone());
            c.version = cmd_version(&bin, &["--version"]);
            c.detail =
                "CLI ready · egaki login --provider chatgpt | xai-oauth | egaki --key …".into();
            return c;
        }
    }
    if !node_ok {
        c.detail = "needs Node.js - npm i -g egaki@latest".into();
        return c;
    }
    let npm = find_bin("npm").unwrap_or_else(|| "npm".into());
    let _npm_guard = npm_lock();
    let _ = run_capture(
        &npm,
        &["install", "-g", &lock::npm_spec("egaki")],
        None,
        300_000,
    );
    if let Some(bin) = find_bin("egaki") {
        c.available = true;
        c.path = Some(bin.clone());
        c.version = cmd_version(&bin, &["--version"]);
        c.detail = "CLI ready · egaki login --provider chatgpt | xai-oauth | egaki --key …".into();
    } else {
        c.detail = "not found after npm install - try: npm i -g egaki@latest".into();
    }
    c
}

// ── fractal (Unix hierarchical loops) ─────────────────────────────────────

fn ensure_fractal() -> ComponentStatus {
    let mut c = ComponentStatus {
        name: "fractal".into(),
        ..Default::default()
    };
    #[cfg(windows)]
    {
        c.detail = crate::fractal::PLATFORM_UNSUPPORTED.to_string();
        // Still report binary presence for awareness
        if let Some(bin) = crate::fractal::find_on_path("fractal") {
            c.path = Some(bin.display().to_string());
        }
        c
    }
    #[cfg(not(windows))]
    {
        if let Some(bin) = crate::fractal::find_on_path("fractal") {
            let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
            let probe = crate::fractal::probe_at(&cwd);
            c.available = probe.usable;
            c.path = Some(bin.display().to_string());
            c.version = probe.version;
            if probe.usable {
                c.detail = "CLI ready · /fractal · unattended nodes bypass approvals".into();
                let _ = run_capture(&bin.to_string_lossy(), &["install"], None, 60_000);
            } else {
                c.detail = probe
                    .unusable_reason
                    .unwrap_or_else(|| "fractal present but not usable".into());
            }
            return c;
        }
        if let Some(uv) = find_bin("uv") {
            let spec = lock::pypi_spec("plasma-fractal");
            let _ = run_capture(
                &uv,
                &[
                    "tool",
                    "install",
                    &spec,
                    "--with-executables-from",
                    "plasma-wiki",
                ],
                None,
                600_000,
            );
        } else if let Some(pipx) = find_bin("pipx") {
            let spec = lock::pypi_spec("plasma-fractal");
            let _ = run_capture(&pipx, &["install", &spec], None, 600_000);
        }
        if let Some(bin) = crate::fractal::find_on_path("fractal") {
            c.available = true;
            c.path = Some(bin.display().to_string());
            c.detail = "installed plasma-fractal".into();
        } else {
            c.detail = "not found - uv tool install plasma-fractal (Unix only)".into();
        }
        c
    }
}

// ── Akarso (social posting CLI/MCP) ─────────────────────────────────────────

/// Akarso - post/schedule/reply across 14 social platforms (`akarso` npm CLI).
/// Best-effort global install so the `akarso` tool + `/akarso` work out of the
/// box; the user still runs `akarso auth login` once to connect. Never blocks
/// ensure on failure (no account required to install the CLI).
fn ensure_akarso(node_ok: bool) -> ComponentStatus {
    let mut c = ComponentStatus {
        name: "akarso".into(),
        ..Default::default()
    };
    if let Some(bin) = find_bin("akarso") {
        if !ecosystem_force() && !lock::npm_behind("akarso") {
            c.available = true;
            c.path = Some(bin.clone());
            c.version = cmd_version(&bin, &["--version"]);
            c.detail =
                "CLI ready · social posting via the akarso tool (run `akarso auth login`)".into();
            return c;
        }
    }
    if !node_ok {
        c.detail = "needs Node.js 18+ - npm i -g akarso".into();
        return c;
    }
    let _npm_guard = npm_lock();
    let _ = run_quiet(
        "npm",
        &["install", "-g", &lock::npm_spec("akarso")],
        None,
        600_000,
    );
    if let Some(bin) = find_bin("akarso") {
        c.available = true;
        c.path = Some(bin.clone());
        c.version = cmd_version(&bin, &["--version"]);
        c.detail = "installed via npm i -g akarso · run `akarso auth login`".into();
    } else {
        c.detail = "not found - npm install -g akarso".into();
    }
    c
}

// ── Cua Drivers (computer-use MCP + CLI) ────────────────────────────────────

/// Locate the `cua-driver` binary. Falls back to the Windows installer's fixed
/// LOCALAPPDATA location so we find it right after install, before a new shell
/// picks up the updated User PATH.
fn cua_driver_bin() -> Option<String> {
    if let Some(bin) = find_bin("cua-driver") {
        return Some(bin);
    }
    #[cfg(windows)]
    if let Some(local) = dirs::data_local_dir() {
        let p = local
            .join("Programs")
            .join("Cua")
            .join("cua-driver")
            .join("bin")
            .join("cua-driver.exe");
        if p.is_file() {
            return Some(p.to_string_lossy().to_string());
        }
    }
    None
}

/// Public locator for the `cua-driver` binary (used by the `/cua` command).
pub fn cua_driver_path() -> Option<String> {
    cua_driver_bin()
}

/// Cua Drivers - computer-use MCP server + CLI (`cua-driver`) from trycua/cua.
/// Installed via the vendor's official script. On Windows we pass `-NoAutoStart`
/// so nur never silently registers an **elevated** background daemon: the useful
/// binary lands on PATH, and you start it on demand (`cua-driver serve`) or wire
/// its MCP (`cua-driver mcp-config`). Best-effort - a failure never blocks ensure.
fn ensure_cua() -> ComponentStatus {
    let mut c = ComponentStatus {
        name: "cua".into(),
        ..Default::default()
    };
    if let Some(bin) = cua_driver_bin() {
        c.available = true;
        c.version = cmd_version(&bin, &["--version"]);
        c.path = Some(bin);
        c.detail = "cua-driver ready · computer-use MCP/CLI (no autostart daemon)".into();
        return c;
    }

    #[cfg(windows)]
    let install = run_capture(
        "powershell",
        &[
            "-NoProfile",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
            "& ([scriptblock]::Create((irm https://cua.ai/driver/install.ps1))) -NoAutoStart",
        ],
        None,
        300_000,
    );
    #[cfg(not(windows))]
    let install = run_capture(
        "bash",
        &["-c", "curl -fsSL https://cua.ai/driver/install.sh | bash"],
        None,
        300_000,
    );

    if let Err(e) = install {
        c.detail = format!(
            "cua-driver install failed: {}",
            e.chars().take(200).collect::<String>()
        );
        return c;
    }

    if let Some(bin) = cua_driver_bin() {
        c.available = true;
        c.version = cmd_version(&bin, &["--version"]);
        c.path = Some(bin);
        c.detail = "cua-driver installed · computer-use MCP/CLI (no autostart daemon)".into();
    } else {
        c.detail = "installed but cua-driver not on PATH yet - open a new shell".into();
    }
    c
}

// ── Graphify ──────────────────────────────────────────────────────────────

fn ensure_graphify() -> ComponentStatus {
    let mut c = ComponentStatus {
        name: "graphify".into(),
        ..Default::default()
    };
    // Fast path: already installed - skip the uv upgrade round-trip (it can
    // take tens of seconds and re-resolves the whole toolchain). `--force`
    // still refreshes so users can opt into an explicit upgrade.
    if let Some(bin) = find_bin("graphify") {
        if !ecosystem_force() && !lock::pypi_behind("graphifyy") {
            c.available = true;
            c.path = Some(bin.clone());
            c.version = cmd_version(&bin, &["--version"]);
            c.detail = "CLI ready".into();
            return c;
        }
    }
    // Prefer upgrading via uv when available so ensure tracks the pinned graphifyy.
    if which("uv") || which("uv.exe") {
        let spec = lock::pypi_spec("graphifyy");
        let _ = run_quiet("uv", &["tool", "install", &spec], None, 300_000);
    }
    if let Some(bin) = find_bin("graphify") {
        c.available = true;
        c.path = Some(bin.clone());
        c.version = cmd_version(&bin, &["--version"]);
        c.detail = "CLI ready".into();
        let _ = run_quiet(&bin, &["install", "--platform", "agents"], None, 120_000);
        return c;
    }
    c.detail = "not found - install: uv tool install graphifyy".into();
    c
}

// ── PLUR ──────────────────────────────────────────────────────────────────

fn ensure_plur(node_ok: bool) -> ComponentStatus {
    let mut c = ComponentStatus {
        name: "plur".into(),
        ..Default::default()
    };
    if !node_ok {
        c.detail = "needs Node.js 18+".into();
        return c;
    }
    // Fast path: already installed - skip the npm round-trip unless --force.
    if let Some(bin) = find_bin("plur") {
        if !ecosystem_force() && !lock::npm_behind("@plur-ai/cli") {
            c.available = true;
            c.path = Some(bin.clone());
            c.version = cmd_version(&bin, &["--version"]);
            let home = crate::config::home_dir()
                .unwrap_or_else(|| PathBuf::from("."))
                .join(".plur");
            c.detail = format!("store {}", home.display());
            return c;
        }
    }
    // Refresh to the pinned versions on every ensure (marker TTL / schema bump gated).
    let _npm_guard = npm_lock();
    let plur_cli = lock::npm_spec("@plur-ai/cli");
    let plur_mcp = lock::npm_spec("@plur-ai/mcp");
    let _ = run_quiet(
        "npm",
        &["install", "-g", &plur_cli, &plur_mcp],
        None,
        600_000,
    );
    if let Some(bin) = find_bin("plur") {
        c.available = true;
        c.path = Some(bin.clone());
        c.version = cmd_version(&bin, &["--version"]);
        // Touch store (status creates ~/.plur if missing).
        let _ = run_quiet(&bin, &["status", "--json"], None, 60_000);
        let home = crate::config::home_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join(".plur");
        c.detail = format!("store {}", home.display());
    } else {
        c.detail = "not found - npm install -g @plur-ai/cli @plur-ai/mcp".into();
    }
    c
}

fn seed_default_plur_engrams() {
    let Some(bin) = find_bin("plur") else { return };
    // Only seed when the store is empty so we never spam duplicates.
    if let Ok(out) = run_capture(&bin, &["status", "--json"], None, 30_000) {
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(&out) {
            let n = v.get("engram_count").and_then(|x| x.as_u64()).unwrap_or(1);
            if n > 0 {
                return;
            }
        }
    }
    let seeds = [
        "When editing code in nur-cli or similar agents, prefer apply_patch / multi_edit over full file rewrites for multi-hunk changes.",
        "Never commit secrets, API keys, or ~/.nur/auth.json. Keys live only in local auth storage.",
        "Prefer graphify query/path/explain over broad grep when graphify-out/graph.json exists for architecture questions.",
        "PLUR engrams are shared memory - learn corrections and preferences so future sessions remember them.",
        "Ruflo memory is vector memory for patterns and trajectories; use it for cross-session swarm knowledge.",
    ];
    for s in seeds {
        let _ = run_quiet(&bin, &["learn", s, "--quiet"], None, 30_000);
    }
}

// ── Ruflo ─────────────────────────────────────────────────────────────────

fn ensure_ruflo(node_ok: bool) -> ComponentStatus {
    let mut c = ComponentStatus {
        name: "ruflo".into(),
        ..Default::default()
    };
    if !node_ok {
        c.detail = "needs Node.js 20+".into();
        return c;
    }
    // npm publishes 3.38.17/3.38.18 shipped corrupted dependency graphs and were
    // deprecated upstream. The audited floor also includes subsequent Windows,
    // memory-path, dependency, and index fixes.
    const RUFLO_VERSION_FLOOR: (u64, u64, u64) = (3, 48, 0);
    // Fast path: installed and current - skip the npm round-trip unless --force.
    if let Some(bin) = find_bin("ruflo") {
        if !ecosystem_force() {
            let version = cmd_version(&bin, &["--version"]);
            if packs::version_meets_floor(version.as_deref().unwrap_or(""), RUFLO_VERSION_FLOOR) {
                c.available = true;
                c.path = Some(bin.clone());
                c.version = version;
                let home = ruflo_home();
                let _ = fs::create_dir_all(&home);
                c.detail = format!("db {}", ruflo_db_path().display());
                return c;
            }
            // Stale or unreadable version: fall through to the npm refresh.
        }
    }
    // Refresh ruflo to the pinned version on ensure.
    let npm = find_bin("npm").unwrap_or_else(|| "npm".into());
    let _npm_guard = npm_lock();
    let spec = lock::npm_spec("ruflo");
    let _ = run_quiet(
        &npm,
        &["install", "-g", &spec, "--omit=optional"],
        None,
        600_000,
    );
    if find_bin("ruflo").is_none() {
        let _ = run_quiet(&npm, &["install", "-g", &spec], None, 600_000);
    }
    let Some(bin) = find_bin("ruflo") else {
        c.detail = "not found - npm install -g ruflo".into();
        return c;
    };
    c.available = true;
    c.path = Some(bin.clone());
    c.version = cmd_version(&bin, &["--version"]);

    let home = ruflo_home();
    let _ = fs::create_dir_all(&home);
    let db = ruflo_db_path();

    // Initialise memory DB once (global under ~/.nur/ruflo - does not pollute projects).
    if !db.is_file() {
        let path_s = db.to_string_lossy().into_owned();
        let _ = run_quiet(
            &bin,
            &["memory", "init", "-p", &path_s, "--verify"],
            Some(&home),
            180_000,
        );
        // Fallback: init in ruflo home (creates .swarm/memory.db there).
        if !db.is_file() {
            let _ = run_quiet(&bin, &["memory", "init"], Some(&home), 180_000);
            // Prefer explicit path if swarm db appeared under home.
            let alt = home.join(".swarm").join("memory.db");
            if alt.is_file() && !db.is_file() {
                let _ = fs::copy(&alt, &db);
            }
        }
    }
    c.detail = format!("memory {}", db.display());
    c
}

// ── Public helpers for tools ──────────────────────────────────────────────

/// Resolve a CLI to an **absolute** path when possible.
///
/// On Windows we never return a bare name like `"npm"` / `"skills"` - those
/// are `.cmd` shims and `std::process::Command` cannot CreateProcess them
/// without going through `cmd /C`. Returning `…\npm.cmd` (or `where`’s path)
/// makes spawns reliable.
pub fn find_bin(name: &str) -> Option<String> {
    let home = crate::config::home_dir()?;
    let mut candidates: Vec<PathBuf> = vec![
        home.join(".local").join("bin").join(format!("{name}.exe")),
        home.join(".local").join("bin").join(format!("{name}.cmd")),
        home.join(".local").join("bin").join(name),
        home.join("AppData")
            .join("Roaming")
            .join("npm")
            .join(format!("{name}.cmd")),
        home.join("AppData")
            .join("Roaming")
            .join("npm")
            .join(format!("{name}.exe")),
        home.join("AppData").join("Roaming").join("npm").join(name),
        PathBuf::from(r"C:\Program Files\nodejs").join(format!("{name}.cmd")),
        PathBuf::from(r"C:\Program Files\nodejs").join(format!("{name}.exe")),
        PathBuf::from(r"C:\Program Files\nodejs").join(name),
        // Bun global installs (`bun install -g`) - e.g. the omp coding agent.
        home.join(".bun").join("bin").join(format!("{name}.exe")),
        home.join(".bun").join("bin").join(format!("{name}.cmd")),
        home.join(".bun").join("bin").join(name),
        // cargo installs (sgrep, dogwood, rg) when ~/.cargo/bin is not on PATH.
        home.join(".cargo").join("bin").join(format!("{name}.exe")),
        home.join(".cargo").join("bin").join(name),
    ];

    // The fixed locations cover nearly every install and cost a stat each.
    if let Some(found) = candidates.iter().find(|c| c.is_file()) {
        return Some(found.to_string_lossy().into_owned());
    }
    // Then PATH: `where` / `which` return absolute paths and cost one small
    // process. It answers for interpreters (`py`, `python`) as well.
    if let Some(found) = resolve_where(name) {
        return Some(found);
    }

    // Last, the npm global prefix and uv's tool bin dir, for installs that are
    // on neither. Each probe starts a runtime (`npm prefix -g` is a Node
    // launch, ~1-3s on Windows) and the answer is fixed for the process, so
    // resolve both once: uncached, a single headless turn spent ~30s re-asking
    // before its first model request. Asked before PATH, they cost the first
    // turn of every session about two seconds while OptMem looked for `py`.
    candidates.clear();
    if let Some(p) = npm_global_prefix() {
        candidates.push(p.join(format!("{name}.cmd")));
        candidates.push(p.join(format!("{name}.exe")));
        candidates.push(p.join(name));
        candidates.push(p.join("bin").join(name));
    }
    if let Some(dir) = uv_tool_bin_dir() {
        candidates.push(dir.join(format!("{name}.exe")));
        candidates.push(dir.join(format!("{name}.cmd")));
        candidates.push(dir.join(name));
    }
    candidates
        .iter()
        .find(|c| c.is_file())
        .map(|c| c.to_string_lossy().into_owned())
}

fn probe_dir(program: Option<String>, args: &[&str]) -> Option<PathBuf> {
    // These probes can run in a detached prefetch worker. Supervise their
    // process tree even when the turn has already finished, so a stuck npm or
    // uv cannot outlive nur and keep its caller's output pipes open.
    let cancel = tokio_util::sync::CancellationToken::new();
    let output = run_capture_inner(&program?, args, None, 2_000, Some(&cancel), &[], CaptureMode::Probe).ok()?;
    let dir = output.lines().next()?.trim();
    (!dir.is_empty() && dir != "(no output)").then(|| PathBuf::from(dir))
}

/// Version of a globally installed npm package, read from its `package.json`
/// under npm's global root (no npm process beyond the cached prefix probe).
pub(crate) fn npm_installed_version(package: &str) -> Option<String> {
    let mut roots = Vec::new();
    #[cfg(windows)]
    if let Some(appdata) = std::env::var_os("APPDATA") {
        roots.push(PathBuf::from(appdata).join("npm").join("node_modules"));
    }
    if let Some(prefix) = npm_global_prefix() {
        roots.push(prefix.join("node_modules"));
        roots.push(prefix.join("lib").join("node_modules"));
    }
    roots.into_iter().find_map(|root| {
        let text = fs::read_to_string(root.join(package).join("package.json")).ok()?;
        let json: serde_json::Value = serde_json::from_str(&text).ok()?;
        json.get("version")?.as_str().map(str::to_string)
    })
}

/// Version of a `uv tool` install (`uv tool list` prints `name vX.Y.Z`).
pub(crate) fn uv_tool_version(package: &str) -> Option<String> {
    static LIST: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    let list = LIST.get_or_init(|| {
        let uv = resolve_where("uv").or_else(|| find_file_only("uv"))?;
        run_capture(&uv, &["tool", "list"], None, 20_000).ok()
    });
    list.as_deref()?.lines().find_map(|line| {
        let mut words = line.split_whitespace();
        (words.next()? == package)
            .then(|| words.next())
            .flatten()
            .map(|v| v.trim_start_matches('v').to_string())
    })
}

fn npm_global_prefix() -> Option<PathBuf> {
    static PREFIX: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
    // cmd-safe npm resolution (never `find_bin`, which would recurse).
    PREFIX
        .get_or_init(|| probe_dir(resolve_where("npm"), &["prefix", "-g"]))
        .clone()
}

fn uv_tool_bin_dir() -> Option<PathBuf> {
    static DIR: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
    DIR.get_or_init(|| {
        probe_dir(
            resolve_where("uv").or_else(|| find_file_only("uv")),
            &["tool", "dir", "--bin"],
        )
    })
    .clone()
}

fn find_file_only(name: &str) -> Option<String> {
    let home = crate::config::home_dir()?;
    for c in [
        home.join(".local").join("bin").join(format!("{name}.exe")),
        home.join(".cargo").join("bin").join(format!("{name}.exe")),
        home.join(".local").join("bin").join(name),
    ] {
        if c.is_file() {
            return Some(c.to_string_lossy().into_owned());
        }
    }
    None
}

/// First absolute path from `where name` (Windows) or `which -a` (Unix).
fn resolve_where(name: &str) -> Option<String> {
    #[cfg(windows)]
    {
        let out = Command::new("where.exe").arg(name).output().ok()?;
        if !out.status.success() {
            return None;
        }
        let text = String::from_utf8_lossy(&out.stdout);
        // Prefer .cmd / .exe over extensionless shim scripts.
        let mut first: Option<String> = None;
        for line in text.lines() {
            let p = line.trim();
            if p.is_empty() {
                continue;
            }
            let lower = p.to_ascii_lowercase();
            if lower.ends_with(".cmd") || lower.ends_with(".exe") || lower.ends_with(".bat") {
                return Some(p.to_string());
            }
            if first.is_none() {
                first = Some(p.to_string());
            }
        }
        first
    }
    #[cfg(not(windows))]
    {
        let out = Command::new("which").arg(name).output().ok()?;
        if !out.status.success() {
            return None;
        }
        let p = String::from_utf8_lossy(&out.stdout)
            .lines()
            .next()?
            .trim()
            .to_string();
        if p.is_empty() {
            None
        } else {
            Some(p)
        }
    }
}

pub fn which(name: &str) -> bool {
    find_bin(name).is_some()
}

/// Build a Command that can actually start npm/skills/executor shims on Windows.
fn spawn_program(bin: &str, args: &[&str]) -> Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let lower = bin.to_ascii_lowercase();
        let needs_cmd = lower.ends_with(".cmd")
            || lower.ends_with(".bat")
            || (!bin.contains('\\') && !bin.contains('/'));
        let mut c = if needs_cmd {
            let mut c = Command::new("cmd.exe");
            c.arg("/D").arg("/C").arg(bin);
            for a in args {
                c.arg(a);
            }
            c
        } else {
            let mut c = Command::new(bin);
            c.args(args);
            c
        };
        // CREATE_NO_WINDOW - keep background/ensure children off nur's console so
        // their cmd/npm `SetConsoleTitle` never clobbers nur's animated moon-phase
        // window title (and no console window flashes on install).
        c.creation_flags(0x0800_0000);
        c
    }
    #[cfg(not(windows))]
    {
        let mut c = Command::new(bin);
        c.args(args);
        c
    }
}

pub fn run_capture(
    bin: &str,
    args: &[&str],
    cwd: Option<&Path>,
    timeout_ms: u64,
) -> std::result::Result<String, String> {
    run_capture_inner(bin, args, cwd, timeout_ms, None, &[], CaptureMode::Standard)
}

/// Capture a child process while honoring the agent turn's cancellation token.
/// Cancellation kills the full process tree so delegated agents cannot keep
/// editing or spending after the user presses Esc.
pub fn run_capture_cancelled(
    bin: &str,
    args: &[&str],
    cwd: Option<&Path>,
    timeout_ms: u64,
    cancel: &tokio_util::sync::CancellationToken,
) -> std::result::Result<String, String> {
    run_capture_inner(bin, args, cwd, timeout_ms, Some(cancel), &[], CaptureMode::Standard)
}

/// Run a native tool without passing provider keys implicitly.
pub fn run_native_tool_capture(
    bin: &str,
    args: &[&str],
    cwd: Option<&Path>,
    timeout_ms: u64,
    cancel: &tokio_util::sync::CancellationToken,
) -> std::result::Result<String, String> {
    let resolved = std::fs::canonicalize(bin).map_err(|error| format!("Cannot resolve native executable: {error}"))?;
    let resolved = resolved.to_string_lossy();
    #[cfg(windows)]
    if !resolved.to_ascii_lowercase().ends_with(".exe") {
        return Err("A native executable is required; command scripts cannot safely accept desktop input".into());
    }
    run_capture_inner(&resolved, args, cwd, timeout_ms, Some(cancel), &[], CaptureMode::Native)
}

#[derive(PartialEq, Eq)]
enum CaptureMode {
    Standard,
    Native,
    Probe,
}

fn run_capture_inner(
    bin: &str,
    args: &[&str],
    cwd: Option<&Path>,
    timeout_ms: u64,
    cancel: Option<&tokio_util::sync::CancellationToken>,
    extra_env: &[(&str, &str)],
    mode: CaptureMode,
) -> std::result::Result<String, String> {
    let scrub_provider_keys = mode == CaptureMode::Native;
    if cancel.is_some_and(|token| token.is_cancelled()) {
        return Err(format!("{bin} cancelled before launch"));
    }
    // Re-resolve bare names to absolute paths (Windows .cmd safety).
    let resolved = if bin.contains('\\')
        || bin.contains('/')
        || bin.ends_with(".cmd")
        || bin.ends_with(".exe")
    {
        bin.to_string()
    } else {
        find_bin(bin).unwrap_or_else(|| bin.to_string())
    };

    let mut cmd = spawn_program(&resolved, args);
    if scrub_provider_keys {
        crate::tools::tool_env(&mut cmd);
    }
    if let Some(c) = cwd {
        cmd.current_dir(c);
    }
    for (key, value) in extra_env {
        cmd.env(key, value);
    }
    // Capture output manually to enforce timeout; never inherit TUI stdin.
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());

    // Ruflo global memory path for any child that respects it.
    if let Ok(db) = ruflo_db_path().into_os_string().into_string() {
        cmd.env("CLAUDE_FLOW_DB_PATH", &db);
        cmd.env("CLAUDE_FLOW_MEMORY_PATH", ruflo_home());
    }
    // Ensure npm global bin is on PATH for child processes.
    if let Some(home) = crate::config::home_dir() {
        let npm_bin = home.join("AppData").join("Roaming").join("npm");
        if npm_bin.is_dir() {
            let path = std::env::var_os("PATH").unwrap_or_default();
            let mut paths = std::env::split_paths(&path).collect::<Vec<_>>();
            paths.insert(0, npm_bin);
            if let Ok(joined) = std::env::join_paths(paths) {
                cmd.env("PATH", joined);
            }
        }
    }
    let (mut child, tree) = if cancel.is_some() {
        let (child, tree) = crate::process_tree::ProcessTree::spawn_with_flags(
            &mut cmd,
            crate::process_tree::CREATE_NO_WINDOW,
        )
        .map_err(|e| format!("failed to spawn {resolved}: {e}"))?;
        (child, Some(tree))
    } else {
        (
            cmd.spawn().map_err(|e| format!("failed to spawn {resolved}: {e}"))?,
            None,
        )
    };

    let stdout = child.stdout.take();
    let stderr = child.stderr.take();

    // Drain pipes on background threads with cap to avoid deadlock
    let out_handle = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(s) = stdout {
            use std::io::Read;
            let mut limited = s.take(2_000_001); // one extra byte detects truncation
            let _ = limited.read_to_end(&mut buf);
        }
        buf
    });
    let err_handle = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(s) = stderr {
            use std::io::Read;
            let mut limited = s.take(500_000);
            let _ = limited.read_to_end(&mut buf);
        }
        buf
    });

    let deadline =
        std::time::Instant::now() + std::time::Duration::from_millis(timeout_ms.max(1_000));
    let mut stopped_early = None;
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) => {
                if cancel.is_some_and(|token| token.is_cancelled()) {
                    stopped_early = Some(format!("{resolved} cancelled (process tree killed)"));
                    if let Some(tree) = &tree {
                        tree.terminate(&mut child);
                    }
                    break child
                        .wait()
                        .map_err(|error| format!("wait after cancel failed: {error}"))?;
                }
                if std::time::Instant::now() >= deadline {
                    stopped_early = Some(format!(
                        "{resolved} timed out after {timeout_ms}ms (process tree killed)"
                    ));
                    if let Some(tree) = &tree {
                        tree.terminate(&mut child);
                    } else {
                        kill_process_tree(&mut child);
                    }
                    break child
                        .wait()
                        .map_err(|error| format!("wait after timeout failed: {error}"))?;
                }
                std::thread::sleep(std::time::Duration::from_millis(30));
            }
            Err(e) => return Err(format!("wait failed for {resolved}: {e}")),
        }
    };

    let mut stdout_bytes = join_capture(out_handle, 2_000);
    let stderr_bytes = join_capture(err_handle, 2_000);
    if let Some(reason) = stopped_early {
        return Err(reason);
    }
    if let Some(tree) = tree {
        tree.disarm();
    }
    if stdout_bytes.len() > 2_000_000 {
        if scrub_provider_keys {
            return Err(format!("{resolved} output exceeded the 2 MB capture limit"));
        }
        stdout_bytes.truncate(2_000_000);
    }
    let mut out = String::from_utf8_lossy(&stdout_bytes).trim().to_string();
    let err = String::from_utf8_lossy(&stderr_bytes).trim().to_string();
    if !err.is_empty() && mode == CaptureMode::Standard {
        if !out.is_empty() {
            out.push_str("\n\n");
        }
        let filtered: Vec<&str> = err.lines().filter(|l| !l.starts_with("[DEBUG]")).collect();
        if !filtered.is_empty() {
            out.push_str(&filtered.join("\n"));
        }
    }
    if !status.success() && out.is_empty() {
        return Err(format!("{resolved} exited with {}", status));
    }
    if !status.success() {
        return Err(out);
    }
    Ok(if out.is_empty() {
        "(no output)".into()
    } else {
        out
    })
}

fn join_capture(handle: std::thread::JoinHandle<Vec<u8>>, timeout_ms: u64) -> Vec<u8> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(handle.join().unwrap_or_default());
    });
    rx.recv_timeout(std::time::Duration::from_millis(timeout_ms))
        .unwrap_or_default()
}

fn kill_process_tree(child: &mut std::process::Child) {
    let _ = child.kill();
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let _ = std::process::Command::new("taskkill")
            .args(["/PID", &child.id().to_string(), "/T", "/F"])
            .creation_flags(0x0800_0000)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
    }
}

pub(crate) fn run_quiet(bin: &str, args: &[&str], cwd: Option<&Path>, timeout_ms: u64) -> bool {
    run_capture(bin, args, cwd, timeout_ms).is_ok()
}

fn cmd_version(bin: &str, args: &[&str]) -> Option<String> {
    cmd_version_pub(bin, args)
}

pub(crate) fn cmd_version_pub(bin: &str, args: &[&str]) -> Option<String> {
    run_capture(bin, args, None, 15_000)
        .ok()
        .map(|s| s.lines().next().unwrap_or(&s).trim().to_string())
}

/// PLUR inject for the current task - used to seed the system prompt.
pub fn plur_inject(task: &str) -> Option<String> {
    let bin = find_bin("plur")?;
    // Prefer --fast so cold start does not stall on ONNX download.
    let out = run_capture(&bin, &["inject", task, "--fast", "--json"], None, 45_000)
        .or_else(|_| run_capture(&bin, &["inject", task, "--fast"], None, 45_000))
        .ok()?;
    if out.trim().is_empty() || out.contains("\"count\":0") {
        return None;
    }
    // Cap prompt injection size.
    let capped: String = out.chars().take(4_000).collect();
    Some(capped)
}

/// Status for `/ecosystem` and doctor. This is deliberately read-only and
/// never launches package managers or rewrites the ecosystem marker.
pub fn quick_status() -> String {
    let marker = fs::read_to_string(marker_path()).ok();
    quick_status_from_marker(marker.as_deref())
}

fn quick_status_from_marker(marker: Option<&str>) -> String {
    marker
        .and_then(|text| serde_json::from_str::<EcosystemStatus>(text).ok())
        .map(|status| status.report())
        .unwrap_or_else(|| {
            "ecosystem status unavailable (read-only) - run: nur ecosystem ensure\n".into()
        })
}

/// One-line snapshot for TUI open. Instant; no npm/uv.
pub fn launch_snapshot() -> String {
    if let Ok(text) = fs::read_to_string(marker_path()) {
        if let Ok(st) = serde_json::from_str::<EcosystemStatus>(&text) {
            return st.summary_line();
        }
    }
    "ecosystem · provisioning in background…".into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stalled_directory_probe_is_bounded() {
        let started = std::time::Instant::now();
        #[cfg(windows)]
        let result = probe_dir(Some("cmd.exe".into()), &["/c", "ping -n 15 127.0.0.1 >NUL"]);
        #[cfg(not(windows))]
        let result = probe_dir(Some("/bin/sh".into()), &["-c", "sleep 15"]);
        assert!(result.is_none());
        assert!(started.elapsed() < std::time::Duration::from_secs(8));
    }

    #[test]
    fn directory_probe_does_not_treat_stderr_as_a_path() {
        #[cfg(windows)]
        let result = probe_dir(Some("cmd.exe".into()), &["/c", "echo warning 1>&2"]);
        #[cfg(not(windows))]
        let result = probe_dir(Some("/bin/sh".into()), &["-c", "echo warning >&2"]);
        assert!(result.is_none());
    }

    #[test]
    fn cancelled_capture_does_not_launch() {
        let cancel = tokio_util::sync::CancellationToken::new();
        cancel.cancel();
        let result = run_capture_cancelled(
            "nur-test-nonexistent-cancelled-executable",
            &[],
            None,
            60_000,
            &cancel,
        );
        assert!(result.unwrap_err().contains("cancelled"));
    }

    #[test]
    fn cancelling_running_capture_stops_it() {
        let cwd = tempfile::tempdir().unwrap();
        let cancel = tokio_util::sync::CancellationToken::new();
        let trigger = cancel.clone();
        let signal = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_secs(2));
            trigger.cancel();
        });
        #[cfg(windows)]
        let result = {
            let script = cwd.path().join("launcher.cmd");
            std::fs::write(&script, "@echo off\r\nstart /b cmd /c \"echo started > started.txt & ping -n 6 127.0.0.1 >NUL & echo escaped > marker.txt\" >NUL 2>&1\r\nping -n 30 127.0.0.1 >NUL\r\n").unwrap();
            run_capture_cancelled(script.to_str().unwrap(), &[], Some(cwd.path()), 60_000, &cancel)
        };
        #[cfg(not(windows))]
        let result = run_capture_cancelled(
            "sh", &["-c", "(echo started > started.txt; sleep 5; echo escaped > marker.txt) </dev/null >/dev/null 2>&1 & sleep 120"],
            Some(cwd.path()), 60_000, &cancel,
        );
        signal.join().unwrap();
        assert!(result.unwrap_err().contains("cancelled"));
        assert!(cwd.path().join("started.txt").exists(), "worker did not start before cancellation");
        std::thread::sleep(std::time::Duration::from_secs(6));
        assert!(!cwd.path().join("marker.txt").exists(), "worker survived cancellation");
    }

    #[test]
    fn successful_capture_preserves_detached_worker() {
        let cwd = tempfile::tempdir().unwrap();
        let cancel = tokio_util::sync::CancellationToken::new();
        #[cfg(windows)]
        let result = {
            let script = cwd.path().join("launcher.cmd");
            std::fs::write(&script, "@echo off\r\nstart /b cmd /c \"ping -n 6 127.0.0.1 >NUL & echo survived > marker.txt\" >NUL 2>&1\r\n").unwrap();
            run_capture_cancelled(script.to_str().unwrap(), &[], Some(cwd.path()), 15_000, &cancel)
        };
        #[cfg(not(windows))]
        let result = run_capture_cancelled(
            "sh", &["-c", "(sleep 5; echo survived > marker.txt) </dev/null >/dev/null 2>&1 &"],
            Some(cwd.path()), 15_000, &cancel,
        );
        assert!(result.is_ok(), "{result:?}");
        assert!(!cwd.path().join("marker.txt").exists(), "worker exited before the launcher returned");
        std::thread::sleep(std::time::Duration::from_secs(7));
        assert!(cwd.path().join("marker.txt").exists(), "detached worker was killed");
    }

    #[test]
    fn quick_status_fallback_is_explicitly_read_only() {
        let fallback = quick_status_from_marker(None);
        assert!(fallback.contains("read-only"));
        assert!(fallback.contains("ecosystem ensure"));
        assert_eq!(quick_status_from_marker(Some("not json")), fallback);

        let marker = serde_json::to_string(&EcosystemStatus::default()).unwrap();
        let report = quick_status_from_marker(Some(&marker));
        assert_ne!(report, fallback);
    }
}
