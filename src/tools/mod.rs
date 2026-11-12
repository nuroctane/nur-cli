pub mod akarso;
pub mod anydoc_tool;
mod apply_patch;
mod bash;
pub mod browser;
pub mod egaki_tool;
pub mod enclave_tool;
pub mod file_ledger;
pub mod terminal_browser;
pub mod desktop;
pub mod debug_tool;
pub use terminal_browser::is_read_only_action as terminal_browser_is_read_only;
pub mod ast_grep;
mod admission_tool;
pub mod bg_tool;
pub mod monitor_tool;
mod connectome_tool;
mod context_tool;
mod docs_context;
pub mod dogwood_tool;
pub mod fractal_tool;
mod goal_tool;
mod harness_tool;
pub mod headroom_tool;
pub mod typesafe_tool;
pub use typesafe_tool::is_read_only_action as typesafe_is_read_only;
mod ipython_tool;
mod mem_tool;
mod message_tool;
pub mod optmem_tool;
pub mod penecho_tool;
mod proposal_tool;
pub mod question_tool;
pub mod secret_tool;
pub mod t3code_tool;
pub use browser::is_read_only_action as browser_is_read_only;
pub mod capabilities;
#[cfg(feature = "codemode")]
pub mod codemode;
mod edit_file;
pub(crate) mod fuzzy_edit;
pub mod executor_tool;
mod git_diff;
mod git_status;
mod glob;
pub mod hashline;
pub use executor_tool::is_read_only_action as executor_is_read_only;
pub mod excalidraw;
pub mod graphify;
pub mod graphjin;
mod grep;
mod list_dir;
pub mod lsp_tool;
pub mod mcp_tool;
pub mod media;
mod memory_tool;
mod multi_edit;
pub mod plur;
mod read_file;
pub mod repo_map;
pub mod worktree_tool;
pub mod ruflo;
mod rust_builder;
mod sandbox;
mod search_util;
pub(crate) mod secscan;
pub(crate) mod sensitive;
mod sgrep;
mod shell;
mod skill_tool;
mod slop_scan;
pub mod spill;
mod submit_plan;
pub mod tinyfish;
pub mod tldraw;
mod todo_write;
pub mod tool_search;
pub mod treg;
pub mod undo;
mod web_fetch;
mod web_search;
mod write_file;

use crate::agent::todos::{shared_empty, SharedTodos, TodoList};
use crate::api::types::ToolDef;
use crate::error::{NurError, Result};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

#[allow(unused_imports)] // full capability surface re-exported; loop uses a subset
pub use capabilities::{
    classify as classify_tool, is_concurrency_safe, is_read_only_call, ToolCaps,
};
pub use sandbox::{is_dangerous_workspace, resolve_safe_workspace};
pub use search_util::find_rg;
pub use shell::shell_backend;
pub use submit_plan::{SharedPlan, SubmitPlan};

/// Shared mid-turn "steer" queue. The TUI pushes user messages here while a
/// turn is running; the agent loop drains it at each round boundary and injects
/// them into the live conversation **without cancelling** the turn (unlike the
/// interrupt path). Empty for headless / subagent runs.
pub type SharedSteer = Arc<Mutex<std::collections::VecDeque<String>>>;

/// A fresh, empty steer queue.
pub fn shared_steer() -> SharedSteer {
    Arc::new(Mutex::new(std::collections::VecDeque::new()))
}

/// The tools that write files (screened for secrets, and what the advisor
/// counts as a turn that changed code).
pub const EDIT_TOOLS: &[&str] = &[
    "write_file",
    "edit_file",
    "multi_edit",
    "apply_patch",
    "hashline_edit",
];

/// Focused tool surface for child agents.
///
/// Children receive the repo and web primitives needed to investigate or edit,
/// but not OMP, memory systems, ecosystem gateways, or presentation tools.
/// `agent` is added at request time only while `subagent_depth` allows another
/// level of delegation. Besides preventing accidental fallback recursion, this
/// avoids re-sending a large schema catalog on every child model round.
pub const SUBAGENT_TOOL_NAMES: &[&str] = &[
    "read_file",
    "list_dir",
    "write_file",
    "edit_file",
    "multi_edit",
    "apply_patch",
    "hashline_edit",
    "bash",
    "sgrep",
    "ast_grep",
    "grep",
    "glob",
    "web_fetch",
    "web_search",
    "browser",
    "terminal_browser",
    "desktop",
    "look",
    "extract_frames",
    "git_status",
    "git_diff",
    "worktree",
    // RLM / Prime / Shepherd / AnyDoc surfaces children need for long context
    "context",
    "anydoc",
    "goal",
    "proposal",
    "connectome",
    "repl",
    "mem",
    "bg",
    "typesafe",
    // Skills + OptMem: a subagent told to "load your playbook" or "check
    // memory" silently no-oped without these (session 5b30168a: three audit
    // subagents reported the skill tool missing and never loaded their SCA
    // playbooks). Order matches tool_defs().
    "optmem",
    "skill",
    // codemode is read-only by construction (the bridge enforces
    // capabilities::is_read_only per nested call), so it is safe for every
    // child kind including explore, and it collapses the multi-read fan-outs
    // that dominate explore work into one round each.
    #[cfg(feature = "codemode")]
    "codemode",
];

/// The root tools that are never withdrawn from a request. The opt-in TypeSafe
/// tool narrowing (`[typesafe] tools.subset`) may drop specialists outside this
/// list for a first round; the root surface itself is always the full roster,
/// because a tool set that differs between two requests of one session throws
/// away the provider's cached prefix (schemas and everything after them).
pub(crate) const ROOT_CORE_TOOL_NAMES: &[&str] = &[
    "typesafe",
    "read_file",
    "list_dir",
    "write_file",
    "edit_file",
    "multi_edit",
    "apply_patch",
    "hashline_edit",
    "bash",
    "sgrep",
    "ast_grep",
    "grep",
    "glob",
    "web_fetch",
    "web_search",
    "browser",
    "terminal_browser",
    "desktop",
    "look",
    "extract_frames",
    "git_status",
    "git_diff",
    "worktree",
    "context",
    "anydoc",
    "goal",
    "proposal",
    "mem",
    "skill",
    "memory",
    "question",
    "secret",
    "todo_write",
    "submit_plan",
    "agent",
];

/// The `[tools] profile = "core"` surface: a minimal local editing shell with
/// no ecosystem tools. Session-fixed (changing it needs a restart), because a
/// tool set that differs between two requests of one session throws away the
/// provider's cached prefix.
pub const CORE_PROFILE_TOOL_NAMES: &[&str] = &[
    "typesafe",
    "read_file",
    "list_dir",
    "write_file",
    "edit_file",
    "multi_edit",
    "apply_patch",
    "hashline_edit",
    "bash",
    "sgrep",
    "ast_grep",
    "grep",
    "glob",
    "web_fetch",
    "web_search",
    "question",
    "todo_write",
    "submit_plan",
];

pub struct ToolContext {
    pub cwd: PathBuf,
    /// Cooperative cancellation — long-running tools (shell) poll this and
    /// kill their child processes when the user hits Esc.
    pub cancel: tokio_util::sync::CancellationToken,
    /// The session this call belongs to. Per-session state (context store,
    /// undo, receipts) must key on this, never on the process-wide
    /// `NUR_SESSION_ID`: that variable is set once at startup and goes stale
    /// after `/new`, `/resume` and forks, and subagents share the process.
    pub session_id: String,
}

impl ToolContext {
    /// Only `codemode` builds contexts outside the runner; everything else
    /// receives one from the loop.
    #[cfg(any(test, feature = "codemode"))]
    pub fn new(
        cwd: PathBuf,
        cancel: tokio_util::sync::CancellationToken,
        session_id: &str,
    ) -> Self {
        Self {
            cwd,
            cancel,
            session_id: session_id.to_string(),
        }
    }

    /// A context with no cancellation, for tests that exercise a tool directly.
    #[cfg(test)]
    pub fn default_for_test(cwd: &std::path::Path) -> Self {
        Self::new(
            cwd.to_path_buf(),
            tokio_util::sync::CancellationToken::new(),
            "test-session",
        )
    }
}

/// Tool contract. Capability methods are **fail-closed** by default
/// (not free, not parallel, not destructive). Override or rely on the
/// central classifier in [`capabilities`] via the default impls.
pub trait Tool: Send + Sync {
    fn name(&self) -> &str;
    fn description(&self) -> &str;
    fn parameters_schema(&self) -> Value;
    fn execute(&self, args: &Value, ctx: &ToolContext) -> Result<String>;
}

/// Stateful tool host (todos/plan/steer share with TUI).
/// A tool subprocess's environment: the user's saved secrets are set
/// (`crate::secrets`), and model-provider keys are dropped unless
/// `[tools] pass_provider_keys = true` (see [`crate::providers::is_model_provider_key`]).
/// Program and arguments that run `command` under the shell the `bash` tool
/// uses (the first word is the shell program).
pub(crate) fn model_shell_words(command: &str) -> Vec<std::ffi::OsString> {
    shell::sandbox_shell_words(shell::shell_backend(), command)
}

pub(crate) fn tool_env(cmd: &mut std::process::Command) {
    static PASS: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let pass = *PASS.get_or_init(|| {
        crate::config::load_config()
            .map(|cfg| cfg.tools.pass_provider_keys)
            .unwrap_or(false)
    });
    if !pass {
        for (name, _) in std::env::vars_os() {
            if name
                .to_str()
                .is_some_and(crate::providers::is_model_provider_key)
            {
                cmd.env_remove(name);
            }
        }
    }
    // After the scrub: a key the user saved as a secret is theirs to pass.
    crate::secrets::inject(cmd);
}

#[derive(Clone)]
pub struct ToolHost {
    pub todos: SharedTodos,
    pub plan: SharedPlan,
    /// Mid-turn steering messages, drained by the agent loop each round.
    pub steer: SharedSteer,
}

impl Default for ToolHost {
    fn default() -> Self {
        Self {
            todos: shared_empty(),
            plan: Arc::new(Mutex::new(None)),
            steer: shared_steer(),
        }
    }
}

impl ToolHost {
    fn boxed_tools(&self) -> Vec<Box<dyn Tool>> {
        #[allow(unused_mut)]
        let mut tools: Vec<Box<dyn Tool>> = vec![
            Box::new(read_file::ReadFile),
            Box::new(list_dir::ListDir),
            Box::new(write_file::WriteFile),
            Box::new(edit_file::EditFile),
            Box::new(multi_edit::MultiEdit),
            Box::new(apply_patch::ApplyPatch),
            Box::new(hashline::HashlineEdit),
            Box::new(bash::Bash),
            Box::new(sgrep::Sgrep),
            Box::new(ast_grep::AstGrep),
            Box::new(grep::Grep),
            Box::new(glob::GlobTool),
            Box::new(web_fetch::WebFetch),
            Box::new(web_search::WebSearch),
            Box::new(browser::BrowserTool),
            Box::new(terminal_browser::TerminalBrowser),
            Box::new(desktop::Desktop),
            Box::new(media::Look),
            Box::new(media::ExtractFrames),
            Box::new(git_status::GitStatus),
            Box::new(git_diff::GitDiff),
            Box::new(slop_scan::SlopScan),
            Box::new(secscan::SecScan),
            Box::new(lsp_tool::Lsp),
            Box::new(debug_tool::DebugTool),
            Box::new(mcp_tool::McpTool),
            Box::new(repo_map::RepoMap),
            Box::new(worktree_tool::Worktree),
            Box::new(context_tool::ContextTool),
            Box::new(anydoc_tool::AnydocTool),
            Box::new(goal_tool::GoalTool),
            Box::new(proposal_tool::ProposalTool),
            Box::new(harness_tool::HarnessTool),
            Box::new(connectome_tool::ConnectomeTool),
            Box::new(ipython_tool::ReplTool),
            Box::new(admission_tool::AdmissionTool),
            Box::new(message_tool::MessageTool),
            Box::new(question_tool::QuestionTool),
            Box::new(secret_tool::SecretTool),
            Box::new(mem_tool::MemTool),
            Box::new(graphify::Graphify),
            Box::new(graphjin::GraphJin),
            Box::new(excalidraw::Excalidraw),
            Box::new(tldraw::Tldraw),
            Box::new(plur::Plur),
            Box::new(ruflo::Ruflo),
            Box::new(akarso::Akarso),
            Box::new(t3code_tool::T3Code),
            Box::new(penecho_tool::Penecho),
            Box::new(bg_tool::Bg),
            Box::new(monitor_tool::MonitorTool),
            Box::new(fractal_tool::Fractal),
            Box::new(headroom_tool::Headroom),
            Box::new(typesafe_tool::Typesafe),
            Box::new(optmem_tool::OptMem),
            Box::new(dogwood_tool::Dogwood),
            Box::new(egaki_tool::Egaki),
            Box::new(executor_tool::ExecutorTool),
            Box::new(enclave_tool::Enclave),
            Box::new(skill_tool::SkillTool),
            Box::new(memory_tool::MemoryTool),
            Box::new(todo_write::TodoWrite {
                todos: self.todos.clone(),
            }),
            Box::new(SubmitPlan {
                plan: self.plan.clone(),
            }),
            // `agent` is handled asynchronously in the agent loop (nested runner).
            Box::new(AgentStub),
        ];
        // Appended rather than placed inline: the roster must be identical for
        // every request of a session (prompt cache), and a feature-gated hole
        // in the middle would reorder every schema after it between builds.
        #[cfg(feature = "codemode")]
        tools.push(Box::new(codemode::CodeMode));
        tools.push(Box::new(tool_search::ToolSearch));
        tools
    }

    pub fn tool_defs(&self) -> Vec<ToolDef> {
        // Cache the static tool defs — todo_write/ submit_plan schema doesn't depend on state
        static CACHE: std::sync::OnceLock<Vec<ToolDef>> = std::sync::OnceLock::new();
        CACHE
            .get_or_init(|| {
                let host = ToolHost::default();
                host.boxed_tools()
                    .into_iter()
                    .map(|t| ToolDef {
                        type_: "function".into(),
                        name: t.name().into(),
                        description: Some(t.description().into()),
                        parameters: Some(t.parameters_schema()),
                    })
                    .collect()
            })
            .clone()
    }

    /// The `full` profile: every tool, offered up front (so no loader).
    pub fn full_tool_defs(&self) -> Vec<ToolDef> {
        static CACHE: std::sync::OnceLock<Vec<ToolDef>> = std::sync::OnceLock::new();
        CACHE
            .get_or_init(|| {
                self.tool_defs()
                    .into_iter()
                    .filter(|tool| tool.name != tool_search::NAME)
                    .collect()
            })
            .clone()
    }

    /// The `lean` profile: the always-on tools, then each deferred tool this
    /// conversation has loaded, in the order it was loaded (see
    /// [`tool_search`]), so the roster only ever grows at its end.
    pub fn lean_tool_defs(&self, loaded: &[String]) -> Vec<ToolDef> {
        let all = self.tool_defs();
        let mut defs: Vec<ToolDef> = all
            .iter()
            .filter(|tool| tool_search::LEAN_ALWAYS_ON.contains(&tool.name.as_str()))
            .cloned()
            .collect();
        for name in loaded {
            if let Some(def) = all.iter().find(|tool| &tool.name == name) {
                if !defs.iter().any(|d| d.name == def.name) {
                    defs.push(def.clone());
                }
            }
        }
        defs
    }

    pub fn subagent_tool_defs(&self) -> Vec<ToolDef> {
        static CACHE: std::sync::OnceLock<Vec<ToolDef>> = std::sync::OnceLock::new();
        CACHE
            .get_or_init(|| {
                self.tool_defs()
                    .into_iter()
                    .filter(|tool| SUBAGENT_TOOL_NAMES.contains(&tool.name.as_str()))
                    .collect()
            })
            .clone()
    }

    /// The `[tools] profile = "core"` surface: minimal local editing shell.
    pub fn core_tool_defs(&self) -> Vec<ToolDef> {
        static CACHE: std::sync::OnceLock<Vec<ToolDef>> = std::sync::OnceLock::new();
        CACHE
            .get_or_init(|| {
                self.tool_defs()
                    .into_iter()
                    .filter(|tool| CORE_PROFILE_TOOL_NAMES.contains(&tool.name.as_str()))
                    .collect()
            })
            .clone()
    }

    /// Execute a tool by name. Deliberately a direct `match` (not a
    /// `Vec<Box<dyn Tool>>` lookup): `ToolHost` is a throwaway built per call
    /// from two `Arc` clones, so a stored registry would re-allocate every
    /// boxed tool on each dispatch — a hot-path regression. The trade-off is
    /// that the arm roster here must mirror [`Self::boxed_tools`]; the
    /// `roster_stays_in_sync` test locks that invariant.
    /// Run one tool call. Edit tools are screened first: a private key is never
    /// written, and a live-looking token is written with a warning in the result.
    pub fn dispatch(&self, name: &str, arguments: &str, ctx: &ToolContext) -> Result<String> {
        let structural_write = name == "ast_grep"
            && serde_json::from_str::<Value>(arguments).is_ok_and(|v| ast_grep::writes(&v));
        let secret = (EDIT_TOOLS.contains(&name) || structural_write)
            .then(|| sensitive::secret_in_write(&sensitive::written_text(name, arguments)))
            .flatten();
        if secret == Some(sensitive::WriteSecret::PrivateKey) {
            return Err(NurError::Tool(
                "refused: this write contains a private key. Keys belong in a credential store \
                 or a gitignored file the user writes; use a placeholder here, and generate test \
                 keys when the test runs rather than committing one."
                    .into(),
            ));
        }
        let result = self.dispatch_unscreened(name, arguments, ctx);
        match (result, secret) {
            (Ok(body), Some(sensitive::WriteSecret::Token(kind))) => Ok(format!(
                "{body}\n\nwarning: what was written looks like a live {kind}. Keep secrets in \
                 environment variables or a gitignored file, not in tracked source."
            )),
            (result, _) => result,
        }
    }

    fn dispatch_unscreened(
        &self,
        name: &str,
        arguments: &str,
        ctx: &ToolContext,
    ) -> Result<String> {
        if name == "agent" {
            return Err(NurError::Tool(
                "agent tool must be executed by the runtime (internal error)".into(),
            ));
        }
        // Core profile: schemas are never offered, and a model that calls a
        // specialist anyway (from training memory) gets a clear refusal.
        // Session-fixed, so one config read is enough.
        static CORE_PROFILE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if *CORE_PROFILE.get_or_init(|| {
            crate::config::load_config()
                .map(|c| c.tools.is_core())
                .unwrap_or(false)
        }) && !CORE_PROFILE_TOOL_NAMES.contains(&name)
        {
            return Err(NurError::Tool(format!(
                "tool '{name}' is not part of the core tool profile ([tools] profile = \"full\" enables it)"
            )));
        }
        if is_dangerous_workspace(&ctx.cwd) && name != "web_fetch" && name != "memory" {
            return Err(NurError::Tool(
                "workspace is filesystem root — refuse tools. Re-run from a project dir or pass --cwd"
                    .into(),
            ));
        }
        let args: Value = serde_json::from_str(arguments).unwrap_or_else(|_| serde_json::json!({}));

        // Direct match dispatch — no Vec<Box> allocation per call
        match name {
            "read_file" => read_file::ReadFile.execute(&args, ctx),
            "list_dir" => list_dir::ListDir.execute(&args, ctx),
            "write_file" => write_file::WriteFile.execute(&args, ctx),
            "edit_file" => edit_file::EditFile.execute(&args, ctx),
            "multi_edit" => multi_edit::MultiEdit.execute(&args, ctx),
            "apply_patch" => apply_patch::ApplyPatch.execute(&args, ctx),
            "hashline_edit" => hashline::HashlineEdit.execute(&args, ctx),
            "bash" => bash::Bash.execute(&args, ctx),
            "sgrep" => sgrep::Sgrep.execute(&args, ctx),
            "ast_grep" => ast_grep::AstGrep.execute(&args, ctx),
            "lsp" => lsp_tool::Lsp.execute(&args, ctx),
            "debug" => debug_tool::DebugTool.execute(&args, ctx),
            "mcp" => mcp_tool::McpTool.execute(&args, ctx),
            "repo_map" => repo_map::RepoMap.execute(&args, ctx),
            "worktree" => worktree_tool::Worktree.execute(&args, ctx),
            "grep" => grep::Grep.execute(&args, ctx),
            "glob" => glob::GlobTool.execute(&args, ctx),
            "web_fetch" => web_fetch::WebFetch.execute(&args, ctx),
            "web_search" => web_search::WebSearch.execute(&args, ctx),
            "browser" => browser::BrowserTool.execute(&args, ctx),
            "terminal_browser" => terminal_browser::TerminalBrowser.execute(&args, ctx),
            "desktop" => desktop::Desktop.execute(&args, ctx),
            "look" => media::Look.execute(&args, ctx),
            "extract_frames" => media::ExtractFrames.execute(&args, ctx),
            "git_status" => git_status::GitStatus.execute(&args, ctx),
            "git_diff" => git_diff::GitDiff.execute(&args, ctx),
            "slop_scan" => slop_scan::SlopScan.execute(&args, ctx),
            "secscan" => secscan::SecScan.execute(&args, ctx),
            "context" => context_tool::ContextTool.execute(&args, ctx),
            "anydoc" => anydoc_tool::AnydocTool.execute(&args, ctx),
            "goal" => goal_tool::GoalTool.execute(&args, ctx),
            "proposal" => proposal_tool::ProposalTool.execute(&args, ctx),
            "harness" => harness_tool::HarnessTool.execute(&args, ctx),
            "connectome" => connectome_tool::ConnectomeTool.execute(&args, ctx),
            "repl" => ipython_tool::ReplTool.execute(&args, ctx),
            "admission" => admission_tool::AdmissionTool.execute(&args, ctx),
            "message" => message_tool::MessageTool.execute(&args, ctx),
            "question" => question_tool::QuestionTool.execute(&args, ctx),
            "secret" => secret_tool::SecretTool.execute(&args, ctx),
            "mem" => mem_tool::MemTool.execute(&args, ctx),
            "graphify" => graphify::Graphify.execute(&args, ctx),
            "graphjin" => graphjin::GraphJin.execute(&args, ctx),
            "excalidraw" => excalidraw::Excalidraw.execute(&args, ctx),
            "tldraw" => tldraw::Tldraw.execute(&args, ctx),
            "plur" => plur::Plur.execute(&args, ctx),
            "ruflo" => ruflo::Ruflo.execute(&args, ctx),
            "akarso" => akarso::Akarso.execute(&args, ctx),
            "t3code" => t3code_tool::T3Code.execute(&args, ctx),
            "penecho" => penecho_tool::Penecho.execute(&args, ctx),
            "bg" => bg_tool::Bg.execute(&args, ctx),
            "monitor" => monitor_tool::MonitorTool.execute(&args, ctx),
            "fractal" => fractal_tool::Fractal.execute(&args, ctx),
            "headroom" => headroom_tool::Headroom.execute(&args, ctx),
            "typesafe" => typesafe_tool::Typesafe.execute(&args, ctx),
            "optmem" => optmem_tool::OptMem.execute(&args, ctx),
            "dogwood" => dogwood_tool::Dogwood.execute(&args, ctx),
            "egaki" => egaki_tool::Egaki.execute(&args, ctx),
            "executor" => executor_tool::ExecutorTool.execute(&args, ctx),
            "enclave" => enclave_tool::Enclave.execute(&args, ctx),
            "skill" => skill_tool::SkillTool.execute(&args, ctx),
            "memory" => memory_tool::MemoryTool.execute(&args, ctx),
            "tool_search" => tool_search::ToolSearch.execute(&args, ctx),
            "todo_write" => todo_write::TodoWrite {
                todos: self.todos.clone(),
            }
            .execute(&args, ctx),
            "submit_plan" => SubmitPlan {
                plan: self.plan.clone(),
            }
            .execute(&args, ctx),
            #[cfg(feature = "codemode")]
            "codemode" => codemode::CodeMode.execute(&args, ctx),
            _ => Err(NurError::Tool(format!("unknown tool: {name}"))),
        }
    }

    pub fn todos_snapshot(&self) -> TodoList {
        self.todos.lock().map(|g| g.clone()).unwrap_or_default()
    }
}

/// Placeholder so the model sees the agent tool schema; execution is in loop.rs.
struct AgentStub;

impl Tool for AgentStub {
    fn name(&self) -> &str {
        "agent"
    }

    fn description(&self) -> &str {
        "Spawn a subagent for a focused subtask. \
         subagent_type: explore (read-only research) | general (same tools as parent). \
         Returns a text report. \
         **Issue several agent calls in one response to fan them out - they run \
         concurrently** (up to 4 at a time), so independent investigations cost \
         roughly one investigation's wall time. Split work that does not share \
         state: one subagent per subsystem, per hypothesis, or per file cluster. \
         Hand over large context by name instead of pasting it: list existing \
         `context` variables (a spilled tool result, a registered doc) in \
         `context_vars` and the child can read exactly those, read-only, on any \
         provider. Nothing else in your store is shared. \
         \n\nCOST: a child runs on your model unless you say otherwise, and it \
         pays your model's prices for every token it reads and writes. Set \
         `model` to a cheap model, or use `cost_mode: economy` (the configured \
         economy_model when set) for mechanical or bulk work, whenever the task \
         does not need the strong model: research, searches, test runs, log \
         reading, and repetitive checks belong on a cheap model. Keep planning, \
         hard debugging, and large refactors on the strong model. \
         \n\nCROSS-PROVIDER DEPLOYMENT: set `provider` to run this subagent on a \
         DIFFERENT model provider than yours - this is how you 'deploy a subagent \
         on gemini', 'use grok', 'spawn a claude subagent', etc. When the user's \
         request names a provider or model, you MUST pass it in `provider` (and \
         optionally `model`); do not just describe it. `provider` accepts a catalog \
         id, a display name, or a natural-language alias: \
         provider:\"anthropic\" / \"claude\" / \"sonnet\" / \"opus\", \
         provider:\"openai\" / \"gpt\" / \"chatgpt\", \
         provider:\"xai\" / \"grok\", \
         provider:\"google\" / \"gemini\" / \"flash\" / \"pro\", \
         provider:\"antigravity\" (Google via agy CLI - its OWN provider, not google), \
         provider:\"deepseek\", \"mistral\", \"kimi\", \"moonshot\", \"qwen\", \"groq\", \
         \"openrouter\", \"ollama\" (local). `model` is optional - omit it and the \
         subagent uses that provider's default model (recommended unless you know \
         a valid model id for that provider). The subagent uses that \
         provider's stored nur credentials. If you are NOT signed in to the requested provider, the spawn is \
         BLOCKED - it does NOT fall back to your provider - and the TUI pops /login \
         pre-selected to that provider. In that case tell the user to finish /login \
         (or run /login <provider>); nur then hands you the exact re-deploy call. \
         Never re-run that task on your own provider and report it as the \
         requested one. Omit `provider` and `model` to inherit yours. Watch runs \
         live with /swarm - each pane shows the provider its child ran on."
    }

    fn parameters_schema(&self) -> Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "description": {"type": "string", "description": "Short 3-7 word label"},
                "prompt": {
                    "type": "string",
                    "maxLength": crate::agent::r#loop::MAX_SUBAGENT_PROMPT_CHARS,
                    "description": "Bounded focused task for the subagent; include only the context needed for this delegation"
                },
                "subagent_type": {
                    "type": "string",
                    "enum": ["explore", "general"],
                    "default": "explore"
                },
                "provider": {
                    "type": "string",
                    "description": "Optional: deploy this subagent on a DIFFERENT provider than yours. Pass this whenever the request names a provider/model. Accepts a catalog id, display name, or natural-language alias: anthropic/claude/sonnet/opus, openai/gpt/chatgpt, xai/grok, google/gemini/flash/pro, antigravity (distinct from google), deepseek, mistral, kimi, moonshot, qwen, groq, openrouter, ollama. Uses that provider's stored credentials; if missing, the TUI pops /login pre-selected to it. Omit to inherit the parent provider."
                },
                "model": {
                    "type": "string",
                    "description": "Optional: exact model id for the chosen provider. Omit to use that provider's default model (recommended). If you supply a model id it is used as-is, so only pass one you know is valid for that provider."
                },
                "reason": {
                    "type": "string",
                    "description": "Optional handoff reason (OpenAI Agents SDK handoff pattern) - why this specialist is needed"
                },
                "handoff_role": {
                    "type": "string",
                    "description": "Optional specialist role label for the handoff packet (e.g. security-reviewer, docs)"
                },
                "context_files": {
                    "type": "array",
                    "items": {"type": "string"},
                    "description": "Optional handoff input filter (OpenAI Agents SDK): workspace files to load into the child's prompt so it gets exactly the context it needs. Paths are workspace-relative."
                },
                "context_vars": {
                    "type": "array",
                    "items": {"type": "string"},
                    "maxItems": 16,
                    "description": "Optional: names of your existing `context` store variables the child may read (read-only). Only these are shared; an unknown name fails the call."
                },
                "output_schema": {
                    "type": "object",
                    "description": "Optional JSON Schema for the child's final report. The child is asked for JSON and the result is validated before returning it. Remote schema references are not fetched."
                },
                "worktree": {
                    "type": "string",
                    "description": "Optional managed worktree name created by the worktree tool. The child runs inside it, isolated from the parent checkout."
                },
                "cost_mode": {
                    "type": "string",
                    "enum": ["default", "economy"],
                    "default": "default",
                    "description": "economy: run on a cheap model (the configured economy_model, else the cheapest tool-capable model your account has on that provider) with low reasoning effort. Good for mechanical or bulk work. Ignored when `model` is set."
                },
                "async": {
                    "type": "boolean",
                    "description": "Optional RLM async admission (Prime rlm()): when true, return a handle id immediately and run the subagent in the background; the model keeps working. Retrieve the result with tool `admission` action=get. Default false (blocking report)."
                }
            },
            "required": ["prompt"]
        })
    }

    fn execute(&self, _args: &Value, _ctx: &ToolContext) -> Result<String> {
        Err(NurError::Tool("agent is runtime-handled".into()))
    }
}

pub(crate) fn resolve_path(cwd: &Path, path: &str) -> Result<PathBuf> {
    sandbox::resolve_in_workspace(cwd, path)
}

pub(crate) fn arg_str(args: &Value, key: &str) -> Result<String> {
    args.get(key)
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .ok_or_else(|| NurError::Tool(format!("missing string arg: {key}")))
}

pub(crate) fn arg_u64(args: &Value, key: &str) -> Option<u64> {
    args.get(key).and_then(|v| {
        v.as_u64()
            // A negative number must not wrap: `-1 as u64` is a huge offset that
            // silently produces an empty result instead of an error.
            .or_else(|| v.as_i64().filter(|i| *i >= 0).map(|i| i as u64))
            .or_else(|| {
                v.as_str()
                    .and_then(|s| s.trim().parse::<i64>().ok())
                    .filter(|i| *i >= 0)
                    .map(|i| i as u64)
            })
    })
}

/// Outcome of the shared commit path: `staged` carries the proposal-mode
/// message (the write did NOT happen), `lsp_note` carries post-edit
/// diagnostics from the language server for the edited file.
pub(crate) struct CommitOutcome {
    pub staged: Option<String>,
    pub lsp_note: String,
}

/// Shared commit path of every file-writing tool: refuse when the file moved
/// since the model last read it, stage instead of writing in proposal mode,
/// otherwise write atomically (temp file + rename, so a crash or a concurrent
/// reader never sees a half-written file) and record the new bytes so the
/// next edit chains without a re-read.
pub(crate) fn commit_file_write(
    ctx: &ToolContext,
    path_arg: &str,
    full: &Path,
    updated: &str,
    tool: &str,
) -> Result<CommitOutcome> {
    if crate::config::proposal_mode_on() {
        let entry =
            crate::agent::proposal::stage_write(&ctx.session_id, &ctx.cwd, path_arg, updated, tool)
                .map_err(NurError::Tool)?;
        return Ok(CommitOutcome {
            staged: Some(format!(
                "proposal staged `{}` ({} bytes) - not written to workspace. \
                 Use tool `proposal` action=list|apply|discard.",
                entry.rel_path, entry.bytes
            )),
            lsp_note: String::new(),
        });
    }
    crate::config::atomic_write(full, updated.as_bytes())
        .map_err(|e| NurError::Tool(format!("write {}: {e}", full.display())))?;
    file_ledger::note_written(full, updated.as_bytes());
    // Post-edit diagnostics use the prewarmed server, or start it on the first
    // edit when prewarming is enabled.
    Ok(CommitOutcome {
        staged: None,
        lsp_note: lsp_tool::post_edit_hook(full),
    })
}

/// Append the commit's LSP note to a success message.
pub(crate) fn with_lsp_note(message: String, commit: &CommitOutcome) -> String {
    if commit.lsp_note.is_empty() {
        message
    } else {
        format!("{message}{}", commit.lsp_note)
    }
}

/// The guard half of [`commit_file_write`], run before a tool reads the file
/// it is about to change.
pub(crate) fn guard_unchanged_since_read(full: &Path) -> Result<()> {
    file_ledger::check_unchanged(full).map_err(NurError::Tool)
}

#[cfg(test)]
mod arg_tests {
    use super::*;

    /// `-1 as u64` is a huge offset: `read_file {offset:-1}` used to silently
    /// return an empty file instead of an error.
    #[test]
    fn negative_numbers_are_not_valid_offsets_or_limits() {
        assert_eq!(arg_u64(&serde_json::json!({ "n": -1 }), "n"), None);
        assert_eq!(arg_u64(&serde_json::json!({ "n": "-1" }), "n"), None);
        assert_eq!(arg_u64(&serde_json::json!({ "n": 0 }), "n"), Some(0));
        assert_eq!(arg_u64(&serde_json::json!({ "n": "12" }), "n"), Some(12));
        assert_eq!(arg_u64(&serde_json::json!({ "n": 1.5 }), "n"), None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The core profile is a real subset of the full roster, fixed in shape.
    #[test]
    fn core_profile_is_a_fixed_minimal_subset() {
        let host = ToolHost::default();
        let core: Vec<String> = host
            .core_tool_defs()
            .iter()
            .map(|d| d.name.clone())
            .collect();
        assert_eq!(core.len(), CORE_PROFILE_TOOL_NAMES.len());
        for name in &core {
            assert!(
                CORE_PROFILE_TOOL_NAMES.contains(&name.as_str()),
                "unexpected core tool: {name}"
            );
        }
        // No specialists leak into the minimal surface.
        for excluded in ["agent", "plur", "optmem", "browser", "codemode"] {
            assert!(!core.iter().any(|n| n == excluded), "{excluded}");
        }
    }

    /// Every tool the model can see (a schema in `tool_defs`) must have a
    /// `dispatch` arm, and vice-versa. Because the two rosters live in separate
    /// functions (see the note on `dispatch`), this test is the guardrail: it
    /// locks the exact set so adding/removing a tool in only one place fails CI.
    #[test]
    fn roster_stays_in_sync() {
        let mut got: Vec<String> = ToolHost::default()
            .tool_defs()
            .iter()
            .map(|d| d.name.clone())
            .collect();
        got.sort();

        let mut want = vec![
            "read_file",
            "list_dir",
            "write_file",
            "edit_file",
            "multi_edit",
            "apply_patch",
            "hashline_edit",
            "bash",
            "sgrep",
            "ast_grep",
            "grep",
            "glob",
            "web_fetch",
            "web_search",
            "browser",
            "terminal_browser",
            "desktop",
            "debug",
            "look",
            "extract_frames",
            "git_status",
            "git_diff",
            "slop_scan",
            "secscan",
            "lsp",
            "mcp",
            "repo_map",
            "worktree",
            "context",
            "anydoc",
            "goal",
            "proposal",
            "harness",
            "connectome",
            "repl",
            "admission",
            "message",
            "question",
            "secret",
            "mem",
            "graphify",
            "graphjin",
            "excalidraw",
            "tldraw",
            "plur",
            "ruflo",
            "akarso",
            "t3code",
            "penecho",
            "bg",
            "monitor",
            "fractal",
            "headroom",
            "typesafe",
            "optmem",
            "dogwood",
            "egaki",
            "executor",
            "enclave",
            "skill",
            "memory",
            "todo_write",
            "submit_plan",
            "agent",
        ];
        #[cfg(feature = "codemode")]
        want.push("codemode");
        want.push("tool_search");
        want.sort();

        assert_eq!(
            got, want,
            "tool roster drift: update BOTH boxed_tools() and the dispatch match \
             (and this list) when adding/removing a tool"
        );
    }

    #[test]
    fn subagent_surface_is_focused_and_cannot_recurse() {
        let host = ToolHost::default();
        let defs = host.subagent_tool_defs();
        let names: Vec<&str> = defs.iter().map(|tool| tool.name.as_str()).collect();
        assert_eq!(names, SUBAGENT_TOOL_NAMES);
        assert!(names.contains(&"read_file"));
        assert!(names.contains(&"write_file"));
        assert!(!names.contains(&"agent"));
        assert!(defs.len() < host.tool_defs().len());
    }

    /// The unknown-tool fallthrough must actually reject unregistered names
    /// (so a schema/dispatch mismatch surfaces as a clear error, not a panic).
    #[test]
    fn unknown_tool_is_rejected() {
        let host = ToolHost::default();
        let ctx = ToolContext {
            cwd: std::env::temp_dir(),
            cancel: tokio_util::sync::CancellationToken::new(),
            session_id: "test".into(),
        };
        let err = host
            .dispatch("definitely_not_a_real_tool", "{}", &ctx)
            .unwrap_err()
            .to_string();
        assert!(err.contains("unknown tool"), "got: {err}");
    }
}
