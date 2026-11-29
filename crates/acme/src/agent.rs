//! The agent: settings, tools, permission checks, and subagents.
//!
//! The binary owns all data (settings, file contents, tool lists). It calls
//! `acme_core` with borrowed views and collects output into strings.

use crate::exec;
use crate::fm::{self, FmError, ToolSpec};
use crate::mcp_client::{Clients, McpClient, ServerSpec};
use crate::text;
use acme_core::agents_md::{self, Source};
use acme_core::cli::Options;
use acme_core::config::{self, Base};
use acme_core::json::{self, JStr};
use acme_core::mcp;
use acme_core::models::{self, Choice, ModelId};
use acme_core::persona::{self, Persona, ToolAccess};
use acme_core::policy::{Action, Decision, Mode, Policy};
use acme_core::prompt;
use acme_core::shell;
use acme_core::tools::{self, Call, Group, Kind, Shape, ToolDef};
use std::collections::HashSet;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Approval {
    Once,
    Always,
    Reject,
    Cancelled,
}

/// How the agent reports work and asks for permission. One implementation
/// per front end: terminal, ACP, MCP server.
pub trait Events: Send + Sync {
    fn tool_start(&self, call_id: &str, name: &str, title: &str, kind: Kind, args_json: &str);
    fn tool_running(&self, _call_id: &str) {}
    fn tool_end(&self, call_id: &str, ok: bool, output: &str);
    fn ask(&self, call_id: &str, title: &str, kind: Kind, reason: &str) -> Approval;
}

pub fn config_dir() -> String {
    match std::env::var("XDG_CONFIG_HOME") {
        Ok(x) if x.starts_with('/') => format!("{x}/acme"),
        _ => format!("{}/.config/acme", exec::home()),
    }
}

/// Nearest folder at or above `cwd` that contains `.git`, else `cwd`.
pub fn project_root(cwd: &str) -> String {
    let mut cur = cwd.to_string();
    loop {
        if Path::new(&cur).join(".git").exists() {
            return cur;
        }
        if cur == "/" {
            return cwd.to_string();
        }
        cur = acme_core::path::parent(&cur).to_string();
    }
}

/// A persona the binary owns (built-in or from a file).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OwnedPersona {
    pub name: String,
    pub description: String,
    pub instructions: String,
    /// `None`: all tools. `Some(list)`: comma-separated names (empty for none).
    pub tools: Option<String>,
}

impl OwnedPersona {
    fn of(p: &Persona<'_>) -> OwnedPersona {
        OwnedPersona {
            name: p.name.to_string(),
            description: p.description.to_string(),
            instructions: p.instructions.to_string(),
            tools: match p.tools {
                ToolAccess::All => None,
                ToolAccess::Only(l) => Some(l.to_string()),
            },
        }
    }

    pub fn view(&self) -> Persona<'_> {
        Persona {
            name: &self.name,
            description: &self.description,
            instructions: &self.instructions,
            tools: self.tools.as_deref().map_or(ToolAccess::All, ToolAccess::Only),
        }
    }
}

fn merge_personas(base: &mut Vec<OwnedPersona>, more: Vec<OwnedPersona>) {
    for p in more {
        match base.iter_mut().find(|b| b.name == p.name) {
            Some(slot) => *slot = p,
            None => base.push(p),
        }
    }
}

/// Repeated command line flags, collected by `main`.
#[derive(Default, Debug)]
pub struct Flags {
    pub trust: Vec<String>,
    pub allow: Vec<String>,
    pub deny: Vec<String>,
    pub disable: Vec<String>,
    pub mcp: Vec<ServerSpec>,
}

pub struct Settings {
    pub mode: Mode,
    pub trusted: Vec<String>,
    pub allow: Vec<String>,
    pub deny: Vec<String>,
    pub disabled: Vec<String>,
    pub persona: String,
    pub personas: Vec<OwnedPersona>,
    pub mcp_servers: Vec<ServerSpec>,
    /// `None`: scale with the model's context window.
    pub agents_md_budget: Option<usize>,
    pub model: Choice,
    pub warnings: Vec<String>,
}

fn read_optional(path: &str) -> Result<Option<String>, String> {
    match std::fs::read_to_string(path) {
        Ok(t) => Ok(Some(t)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{path}: {e}")),
    }
}

fn load_personas(dir: &str, warnings: &mut Vec<String>) -> Vec<OwnedPersona> {
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir(dir) else { return out };
    let mut files: Vec<_> = rd.filter_map(Result::ok).map(|e| e.path()).collect();
    files.sort();
    for f in files {
        if f.extension().and_then(|e| e.to_str()) != Some("md") {
            continue;
        }
        let stem = f.file_stem().and_then(|s| s.to_str()).unwrap_or("").to_string();
        match std::fs::read_to_string(&f) {
            Ok(t) => match persona::parse(&t, &stem) {
                Ok(p) => out.push(OwnedPersona::of(&p)),
                Err(e) => warnings.push(format!("persona {}: {}", f.display(), e.describe())),
            },
            Err(e) => warnings.push(format!("persona {}: {e}", f.display())),
        }
    }
    out
}

fn decoded(s: JStr<'_>) -> String {
    text(|o| s.decode_into(o))
}

fn servers_from_config(c: &config::Config<'_>) -> Vec<ServerSpec> {
    c.mcp_servers()
        .map(|s| ServerSpec {
            name: decoded(s.name),
            command: decoded(s.command),
            args: s.args().map(decoded).collect(),
            env: s.env().map(|(k, v)| (decoded(k), decoded(v))).collect(),
        })
        .collect()
}

pub fn load_settings(opts: &Options<'_>, flags: &Flags, cwd: &str) -> Result<Settings, String> {
    let root = project_root(cwd);
    let mut warnings = Vec::new();
    let mut base = Base::default();
    let (mut trusted, mut allow, mut deny, mut disabled) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let mut persona_name: Option<String> = None;
    let mut mcp_servers = Vec::new();
    if !opts.no_config {
        let global_path = format!("{}/config.json", config_dir());
        if let Some(t) = read_optional(&global_path)? {
            let c = config::parse(&t).map_err(|e| format!("{global_path}: {}", text(|o| e.put_description(o))))?;
            base = Base {
                permission: c.permission,
                model: c.model,
                agents_md_budget: c.agents_md_budget,
            };
            trusted.extend(c.trusted().map(decoded));
            allow.extend(c.allow().map(decoded));
            deny.extend(c.deny().map(decoded));
            disabled.extend(c.disable().map(decoded));
            persona_name = c.persona.map(decoded);
            mcp_servers = servers_from_config(&c);
        }
        let project_path = format!("{root}/.acme/config.json");
        if let Some(t) = read_optional(&project_path)? {
            let c = config::parse(&t).map_err(|e| format!("{project_path}: {}", text(|o| e.put_description(o))))?;
            let (out, ignored) = config::apply_project(base, &c);
            base = out;
            ignored.each(|a, b| warnings.push(format!("{a}{b}")));
            deny.extend(c.deny().map(decoded));
            disabled.extend(c.disable().map(decoded));
            if let Some(p) = c.persona {
                persona_name = Some(decoded(p));
            }
        }
    }
    let mut trusted: Vec<String> = trusted.iter().map(|t| exec::resolve("/", t)).collect();
    trusted.push(root.clone());
    trusted.push(cwd.to_string());
    trusted.extend(flags.trust.iter().map(|t| exec::resolve(cwd, t)));
    allow.extend(flags.allow.iter().cloned());
    deny.extend(flags.deny.iter().cloned());
    disabled.extend(flags.disable.iter().cloned());
    mcp_servers.extend(flags.mcp.iter().cloned());

    let mut personas: Vec<OwnedPersona> = persona::BUILTINS.iter().map(OwnedPersona::of).collect();
    merge_personas(
        &mut personas,
        load_personas(&format!("{}/personas", config_dir()), &mut warnings),
    );
    merge_personas(
        &mut personas,
        load_personas(&format!("{root}/.acme/personas"), &mut warnings),
    );
    let name = opts
        .persona
        .map(str::to_string)
        .or(persona_name)
        .unwrap_or_else(|| String::from("default"));
    if !personas.iter().any(|p| p.name == name) {
        return Err(format!("unknown persona `{name}` (see `acme personas`)"));
    }
    Ok(Settings {
        mode: opts.permission.or(base.permission).unwrap_or(Mode::Trusted),
        trusted,
        allow,
        deny,
        disabled,
        persona: name,
        personas,
        mcp_servers,
        agents_md_budget: base.agents_md_budget.and_then(|b| usize::try_from(b).ok()),
        model: opts.model.or(base.model).unwrap_or(Choice::Fixed(ModelId::OnDevice)),
        warnings,
    })
}

#[derive(Clone)]
enum Target {
    Builtin(&'static ToolDef),
    Mcp(usize, String),
}

#[derive(Clone)]
pub struct ToolEntry {
    pub name: String,
    pub description: String,
    pub parameters_json: String,
    target: Target,
}

impl ToolEntry {
    pub fn builtin_def(&self) -> Option<&'static ToolDef> {
        match self.target {
            Target::Builtin(d) => Some(d),
            Target::Mcp(..) => None,
        }
    }
}

struct PolicyState {
    mode: Mode,
    trusted: Vec<String>,
    allow: Vec<String>,
    deny: Vec<String>,
}

enum Verdict {
    Allow,
    Ask(String),
    Deny(String),
}

pub struct Agent {
    pub cwd: String,
    pub root: String,
    policy: Mutex<PolicyState>,
    remembered: Mutex<Vec<String>>,
    groups: Vec<Group>,
    disabled: Vec<String>,
    pub personas: Vec<OwnedPersona>,
    persona: Mutex<String>,
    pub mcp: Clients,
    agents_md_budget: Option<usize>,
    events: Arc<dyn Events>,
    pub cancel: Arc<AtomicBool>,
    counter: AtomicU64,
    active: Mutex<Vec<(u64, fm::Canceller)>>,
    model: Mutex<Choice>,
    /// Set when Private Cloud Compute refused us (missing entitlement).
    pcc_blocked: AtomicBool,
}

const DENIED: &str = "The user denied this tool call. Do not try it again. Tell the user what you wanted to do.";
const MIN_CONTEXT_TOKENS: usize = 4096;

impl Agent {
    /// Builds the agent and starts MCP servers. Returns warnings for servers that failed.
    pub fn new(
        settings: Settings,
        cwd: &str,
        extra_mcp: &[ServerSpec],
        events: Arc<dyn Events>,
    ) -> (Arc<Agent>, Vec<String>) {
        let mut warnings = settings.warnings;
        let disabled = settings.disabled;
        let mut groups: Vec<Group> = Group::ALL
            .into_iter()
            .filter(|g| !disabled.iter().any(|d| d == g.name()))
            .collect();
        let report = fm::models_report();
        if !models::parse_models(&report).any(|m| m.usable()) {
            groups.retain(|g| *g != Group::Subagents);
        }
        let known_server = |d: &str| settings.mcp_servers.iter().chain(extra_mcp).any(|s| s.name == d);
        for d in &disabled {
            let known = Group::parse(d).is_some() || tools::group_of(d).is_some() || d == "mcp" || d.contains('.');
            if !known && !known_server(d) {
                warnings.push(format!("--disable {d}: no such group, tool, or MCP server"));
            }
        }
        let mut mcp = Vec::new();
        if !disabled.iter().any(|d| d == "mcp") {
            for s in settings.mcp_servers.iter().chain(extra_mcp) {
                if disabled.iter().any(|d| d == &s.name) {
                    continue;
                }
                match McpClient::start(s, cwd) {
                    Ok(c) => mcp.push(Arc::new(c)),
                    Err(e) => warnings.push(e),
                }
            }
        }
        let agent = Agent {
            cwd: cwd.to_string(),
            root: project_root(cwd),
            policy: Mutex::new(PolicyState {
                mode: settings.mode,
                trusted: settings.trusted,
                allow: settings.allow,
                deny: settings.deny,
            }),
            remembered: Mutex::new(Vec::new()),
            groups,
            disabled,
            personas: settings.personas,
            persona: Mutex::new(settings.persona),
            mcp,
            agents_md_budget: settings.agents_md_budget,
            events,
            cancel: Arc::new(AtomicBool::new(false)),
            counter: AtomicU64::new(1),
            active: Mutex::new(Vec::new()),
            model: Mutex::new(settings.model),
            pcc_blocked: AtomicBool::new(false),
        };
        (Arc::new(agent), warnings)
    }

    pub fn mode(&self) -> Mode {
        self.policy.lock().map(|p| p.mode).unwrap_or(Mode::Ask)
    }

    pub fn set_mode(&self, m: Mode) {
        if let Ok(mut p) = self.policy.lock() {
            p.mode = m;
        }
    }

    pub fn persona_name(&self) -> String {
        self.persona.lock().map(|p| p.clone()).unwrap_or_default()
    }

    pub fn find_persona(&self, name: &str) -> Option<&OwnedPersona> {
        self.personas.iter().find(|p| p.name == name)
    }

    pub fn set_persona(&self, name: &str) -> Result<(), String> {
        if self.find_persona(name).is_none() {
            let names: Vec<_> = self.personas.iter().map(|p| p.name.as_str()).collect();
            return Err(format!("unknown persona `{name}`. Choose one of: {}", names.join(", ")));
        }
        if let Ok(mut p) = self.persona.lock() {
            *p = name.to_string();
        }
        Ok(())
    }

    pub fn model_choice(&self) -> Choice {
        self.model
            .lock()
            .map(|m| *m)
            .unwrap_or(Choice::Fixed(ModelId::OnDevice))
    }

    pub fn set_model(&self, c: Choice) {
        if let Ok(mut m) = self.model.lock() {
            *m = c;
        }
    }

    fn blocked(&self) -> Vec<ModelId> {
        if self.pcc_blocked.load(Ordering::SeqCst) {
            vec![ModelId::Pcc]
        } else {
            Vec::new()
        }
    }

    /// The model the next session uses, given availability and quota right now.
    pub fn pick_model(&self) -> Result<ModelId, String> {
        let report = fm::models_report();
        models::pick(self.model_choice(), &report, &self.blocked()).map_err(|e| text(|o| e.put_description(&report, o)))
    }

    /// A message for the user when the model's quota needs attention.
    pub fn quota_warning(&self, model: ModelId) -> Option<String> {
        let report = fm::models_report();
        let m = models::find(&report, model)?;
        if !m.quota.status.is_warning() {
            return None;
        }
        let mut msg = format!("{} quota: {}.", model.title(), text(|o| m.quota.put_description(o)));
        if self.model_choice() == Choice::Auto {
            msg.push_str(" acme switches to the on-device model when the limit is reached.");
        }
        Some(msg)
    }

    /// Call after a model error. Returns true when a new session would use a
    /// different model (so the caller should start one and tell the user).
    pub fn note_error(&self, e: &FmError, model: ModelId) -> bool {
        if model != ModelId::Pcc || self.model_choice() != Choice::Auto {
            return false;
        }
        match e {
            FmError::NotEntitled => {
                self.pcc_blocked.store(true, Ordering::SeqCst);
                true
            }
            FmError::Quota(_) | FmError::RateLimited(_) => true,
            _ => false,
        }
    }

    fn mcp_allowed(&self, persona: &OwnedPersona, server: &str, qualified: &str) -> bool {
        match persona.view().tools {
            ToolAccess::All => true,
            t @ ToolAccess::Only(_) => t.names().any(|n| n == qualified || n == server || n == "mcp"),
        }
    }

    /// Tools for a persona. `depth` > 0 means a subagent (it cannot delegate).
    pub fn tool_entries(&self, persona: &OwnedPersona, depth: usize, include_mcp: bool) -> Vec<ToolEntry> {
        let names: Vec<&str> = if depth == 0 {
            self.personas.iter().map(|p| p.name.as_str()).collect()
        } else {
            Vec::new()
        };
        let view = persona.view();
        let mut out: Vec<ToolEntry> = tools::BUILTIN
            .iter()
            .filter(|d| self.groups.contains(&d.group))
            .filter(|d| !self.disabled.iter().any(|x| x == d.name))
            .filter(|d| view.tools.permits(d.name))
            .filter(|d| d.name != "delegate" || !names.is_empty())
            .map(|d| {
                let full = text(|o| {
                    let mut w = json::Writer::new(o);
                    d.write(&mut w, Shape::Bridge, &mut names.iter().copied());
                    w.finish()
                });
                let parameters_json = json::parse(&full)
                    .ok()
                    .and_then(|v| v.get("parameters"))
                    .map_or_else(|| String::from(r#"{"type":"object"}"#), |p| p.raw().to_string());
                ToolEntry {
                    name: d.name.to_string(),
                    description: d.description.to_string(),
                    parameters_json,
                    target: Target::Builtin(d),
                }
            })
            .collect();
        if include_mcp {
            for (i, c) in self.mcp.iter().enumerate() {
                for t in &c.tools {
                    let q = text(|o| mcp::put_qualified(&c.name, &t.name, o));
                    let dotted = format!("{}.{}", c.name, t.name);
                    if self.disabled.iter().any(|d| d == &dotted || d == &q) {
                        continue;
                    }
                    if !self.mcp_allowed(persona, &c.name, &q) || out.iter().any(|e| e.name == q) {
                        continue;
                    }
                    out.push(ToolEntry {
                        name: q,
                        description: acme_core::text::prefix(&t.description, 300).to_string(),
                        parameters_json: t.input_schema.clone(),
                        target: Target::Mcp(i, t.name.clone()),
                    });
                }
            }
        }
        out
    }

    /// AGENTS.md text that applies to `dir`, and the files it came from.
    pub fn agents_md(&self, dir: &str, budget: usize) -> (String, Vec<String>) {
        let global = format!("{}/AGENTS.md", config_dir());
        let mut candidates = Vec::new();
        let _ = agents_md::candidates(Some(&global), &self.root, dir, |p| candidates.push(p.to_string()));
        let mut seen: Vec<String> = Vec::new();
        let mut files: Vec<(String, String)> = Vec::new();
        for c in candidates {
            let Ok(canon) = std::fs::canonicalize(&c) else { continue };
            let canon = canon.to_string_lossy().into_owned();
            if seen.contains(&canon) {
                continue;
            }
            seen.push(canon.clone());
            if let Ok(t) = exec::read_file(&canon) {
                files.push((c, t));
            }
        }
        let sources: Vec<Source<'_>> = files.iter().map(|(p, t)| Source { path: p, text: t }).collect();
        let merged = text(|o| agents_md::compose(&sources, budget, o));
        (merged, files.into_iter().map(|(p, _)| p).collect())
    }

    /// Context window of a model, in tokens. The smallest window Apple ships
    /// (4096) when the model does not report one.
    /// `ACME_CONTEXT_TOKENS` overrides it, to test small windows on a Mac with a larger one.
    pub fn context_tokens(&self, model: ModelId) -> usize {
        if let Some(t) = std::env::var("ACME_CONTEXT_TOKENS")
            .ok()
            .and_then(|v| v.parse::<usize>().ok())
        {
            return t;
        }
        let report = fm::models_report();
        models::find(&report, model)
            .and_then(|m| m.context_size)
            .and_then(|c| usize::try_from(c).ok())
            .unwrap_or(MIN_CONTEXT_TOKENS)
    }

    /// AGENTS.md budget for a model: the setting, or a share of its context window.
    pub fn agents_md_budget(&self, model: ModelId) -> usize {
        self.agents_md_budget
            .unwrap_or_else(|| prompt::bytes_for(self.context_tokens(model), prompt::AGENTS_MD_SHARE))
    }

    /// Starts a model session for `persona_name`.
    pub fn session(self: &Arc<Self>, persona_name: &str, depth: usize) -> Result<(fm::Session, Vec<String>), String> {
        let persona = self
            .find_persona(persona_name)
            .cloned()
            .ok_or_else(|| format!("unknown persona `{persona_name}`"))?;
        let model = self.pick_model()?;
        let entries = Arc::new(self.tool_entries(&persona, depth, true));
        let names: Vec<String> = entries.iter().map(|e| e.name.clone()).collect();
        let name_refs: Vec<&str> = names.iter().map(String::as_str).collect();
        let agents_md = if self.groups.contains(&Group::AgentsMd) {
            self.agents_md(&self.cwd, self.agents_md_budget(model)).0
        } else {
            String::new()
        };
        let view = persona.view();
        let instructions = text(|o| {
            prompt::put_instructions(
                &prompt::Inputs {
                    persona: &view,
                    cwd: &self.cwd,
                    agents_md: &agents_md,
                    tool_names: &name_refs,
                    parent: if depth > 0 { Some("main") } else { None },
                },
                o,
            )
        });
        let specs: Vec<ToolSpec> = entries
            .iter()
            .map(|e| ToolSpec {
                name: e.name.clone(),
                description: e.description.clone(),
                parameters_json: e.parameters_json.clone(),
            })
            .collect();
        let me = self.clone();
        let label = if depth > 0 {
            format!("[{persona_name}] ")
        } else {
            String::new()
        };
        let window = self.context_tokens(model);
        let base_bytes = instructions.len()
            + specs
                .iter()
                .map(|t| t.name.len() + t.description.len() + t.parameters_json.len())
                .sum::<usize>();
        // Bytes of tool results given to the model in this session.
        let used = Arc::new(AtomicUsize::new(0));
        // Results this session has already given the model, by hash. A small
        // model often repeats a call; sending the same text again only fills
        // the context window.
        let seen: Arc<Mutex<HashSet<u64>>> = Arc::new(Mutex::new(HashSet::new()));
        let handler: fm::ToolHandler = Arc::new(move |name: &str, args: &str| {
            let out = match me.handle(&entries, name, args, depth, &label, model) {
                Ok(s) => s,
                Err(e) => format!("error: {e}"),
            };
            let room = prompt::tool_room(window, base_bytes, used.load(Ordering::SeqCst));
            if room < prompt::MIN_TOOL_ROOM {
                return String::from(prompt::CONTEXT_FULL_NOTE);
            }
            let out = text(|o| prompt::put_tool_output(&out, room, o));
            let mut h = DefaultHasher::new();
            (name, args, &out).hash(&mut h);
            if seen.lock().is_ok_and(|mut s| !s.insert(h.finish())) {
                return format!("Same result as your earlier `{name}` call with these arguments. Use that result.");
            }
            used.fetch_add(out.len(), Ordering::SeqCst);
            out
        });
        let s = fm::Session::new(model, &instructions, &specs, handler).map_err(|e| e.to_string())?;
        Ok((s, names))
    }

    fn next_id(&self) -> String {
        format!("call_{}", self.counter.fetch_add(1, Ordering::SeqCst))
    }

    fn verdict(&self, action: &Action<'_>) -> Verdict {
        let Ok(st) = self.policy.lock() else {
            return Verdict::Deny(String::from("policy lock poisoned"));
        };
        fn refs(v: &[String]) -> Vec<&str> {
            v.iter().map(String::as_str).collect()
        }
        let (trusted, allow, deny) = (refs(&st.trusted), refs(&st.allow), refs(&st.deny));
        let p = Policy {
            mode: st.mode,
            trusted: &trusted,
            allow: &allow,
            deny: &deny,
        };
        match p.check(action) {
            Decision::Allow => Verdict::Allow,
            Decision::Ask(r) => Verdict::Ask(text(|o| r.put(o))),
            Decision::Deny(r) => Verdict::Deny(text(|o| r.put(o))),
        }
    }

    /// Checks policy, asks if needed. `Ok` means go ahead.
    fn authorize(
        &self,
        id: &str,
        title: &str,
        kind: Kind,
        action: &Action<'_>,
        keys: Vec<String>,
    ) -> Result<(), String> {
        match self.verdict(action) {
            Verdict::Allow => Ok(()),
            Verdict::Deny(r) => Err(format!("blocked by policy: {r}")),
            Verdict::Ask(reason) => {
                if !keys.is_empty() {
                    let rem = self.remembered.lock().map_err(|_| "lock poisoned")?;
                    if keys.iter().all(|k| rem.contains(k)) {
                        return Ok(());
                    }
                }
                if self.cancel.load(Ordering::SeqCst) {
                    return Err(String::from("cancelled"));
                }
                match self.events.ask(id, title, kind, &reason) {
                    Approval::Once => Ok(()),
                    Approval::Always => {
                        if let Ok(mut rem) = self.remembered.lock() {
                            for k in keys {
                                if !rem.contains(&k) {
                                    rem.push(k);
                                }
                            }
                        }
                        Ok(())
                    }
                    Approval::Reject => Err(String::from(DENIED)),
                    Approval::Cancelled => {
                        self.cancel.store(true, Ordering::SeqCst);
                        Err(String::from("cancelled"))
                    }
                }
            }
        }
    }

    pub fn handle(
        self: &Arc<Self>,
        entries: &[ToolEntry],
        name: &str,
        args_json: &str,
        depth: usize,
        label: &str,
        model: ModelId,
    ) -> Result<String, String> {
        if self.cancel.load(Ordering::SeqCst) {
            return Err(String::from("cancelled"));
        }
        let entry = entries
            .iter()
            .find(|e| e.name == name)
            .ok_or_else(|| format!("unknown tool `{name}`"))?;
        let id = self.next_id();
        let args_json = if args_json.trim().is_empty() { "{}" } else { args_json };
        match &entry.target {
            Target::Builtin(def) => {
                let args = json::parse(args_json).map_err(|_| String::from("arguments are not valid JSON"))?;
                let call = tools::parse_call(def.name, Some(args)).map_err(|e| text(|o| e.put_description(o)))?;
                let title = format!("{label}{}", text(|o| call.put_title(o)));
                self.events.tool_start(&id, name, &title, call.kind(), args_json);
                let r = self.run_builtin(&id, &title, &call, depth, model);
                self.finish(&id, r)
            }
            Target::Mcp(i, tool) => {
                let client = self.mcp.get(*i).ok_or("MCP server is gone")?;
                let title = format!("{label}{}: {tool}", client.name);
                self.events.tool_start(&id, name, &title, Kind::Other, args_json);
                let action = Action::Mcp {
                    server: &client.name,
                    tool,
                };
                let r = self
                    .authorize(
                        &id,
                        &title,
                        Kind::Other,
                        &action,
                        vec![format!("mcp:{}.{tool}", client.name)],
                    )
                    .and_then(|()| {
                        self.events.tool_running(&id);
                        client.call(tool, args_json)
                    });
                self.finish(&id, r)
            }
        }
    }

    fn finish(&self, id: &str, r: Result<String, String>) -> Result<String, String> {
        match &r {
            Ok(s) => self.events.tool_end(id, true, s),
            Err(e) => self.events.tool_end(id, false, e),
        }
        r
    }

    fn run_builtin(
        self: &Arc<Self>,
        id: &str,
        title: &str,
        call: &Call<'_>,
        depth: usize,
        model: ModelId,
    ) -> Result<String, String> {
        let kind = call.kind();
        let at = |p: &Option<JStr<'_>>| exec::resolve(&self.cwd, &p.map(decoded).unwrap_or_else(|| String::from(".")));
        let check_read =
            |p: &str| self.authorize(id, title, kind, &Action::Read { path: p }, vec![format!("read:{p}")]);
        let check_write =
            |p: &str| self.authorize(id, title, kind, &Action::Write { path: p }, vec![format!("write:{p}")]);
        let go = || self.events.tool_running(id);
        match call {
            Call::LoadAgentsMd { path } => {
                let dir = at(path);
                check_read(&dir)?;
                go();
                let (merged, files) = self.agents_md(&dir, self.agents_md_budget(model));
                if files.is_empty() {
                    Ok(String::from("No AGENTS.md files apply here."))
                } else {
                    Ok(merged)
                }
            }
            Call::ReadFile { path } => {
                let p = exec::resolve(&self.cwd, &decoded(*path));
                check_read(&p)?;
                go();
                exec::read_file(&p)
            }
            Call::ListDir { path } => {
                let p = at(path);
                check_read(&p)?;
                go();
                exec::list_dir(&p)
            }
            Call::SearchFiles { text: t, path } => {
                let p = at(path);
                check_read(&p)?;
                go();
                exec::search(&decoded(*t), &p)
            }
            Call::WriteFile { path, content } => {
                let p = exec::resolve(&self.cwd, &decoded(*path));
                check_write(&p)?;
                go();
                exec::write_file(&p, &decoded(*content))
            }
            Call::EditFile { path, old, new } => {
                let p = exec::resolve(&self.cwd, &decoded(*path));
                check_write(&p)?;
                go();
                exec::edit_file(&p, &decoded(*old), &decoded(*new)).map(|_| format!("edited {p}"))
            }
            Call::RunCommand { command } => {
                let command = decoded(*command);
                let mut keys = Vec::new();
                let summary = shell::analyze(&command, |p| keys.push(format!("run:{p}")));
                if summary.complex {
                    keys.clear();
                }
                self.authorize(
                    id,
                    title,
                    kind,
                    &Action::Run {
                        command: &command,
                        cwd: &self.cwd,
                    },
                    keys,
                )?;
                go();
                exec::run_command(&command, &self.cwd, &self.cancel, exec::COMMAND_TIMEOUT)
            }
            Call::Delegate { persona, task } => {
                if depth > 0 {
                    return Err(String::from("helpers cannot delegate"));
                }
                go();
                self.run_subagent(&decoded(*persona), &decoded(*task))
            }
        }
    }

    fn run_subagent(self: &Arc<Self>, persona_name: &str, task: &str) -> Result<String, String> {
        let (s, _) = self.session(persona_name, 1)?;
        let answer = self
            .respond(&s, task, &mut |_| {})
            .map_err(|e| format!("{persona_name} failed: {e}"))?;
        Ok(format!("{persona_name} says:\n{answer}"))
    }

    /// Runs one model request and lets `cancel_all` stop it.
    pub fn respond(
        &self,
        s: &fm::Session,
        prompt: &str,
        on_chunk: &mut (dyn FnMut(&str) + Send),
    ) -> Result<String, FmError> {
        let key = self.counter.fetch_add(1, Ordering::SeqCst);
        if let Ok(mut a) = self.active.lock() {
            a.push((key, s.canceller()));
        }
        let r = s.respond(prompt, on_chunk);
        if let Ok(mut a) = self.active.lock() {
            a.retain(|(k, _)| *k != key);
        }
        if self.cancel.load(Ordering::SeqCst) {
            return Err(FmError::Cancelled);
        }
        r
    }

    /// Runs one user turn. When Private Cloud Compute fails for quota or
    /// entitlement reasons under `auto`, it starts a new session on the next
    /// model, tells `notify`, and tries the prompt once more.
    pub fn turn(
        self: &Arc<Self>,
        session: &mut fm::Session,
        prompt: &str,
        on_chunk: &mut (dyn FnMut(&str) + Send),
        notify: &mut dyn FnMut(&str),
    ) -> Result<String, FmError> {
        match self.respond(session, prompt, on_chunk) {
            Err(e) if self.note_error(&e, session.model()) => {
                let (next, _) = self.session(&self.persona_name(), 0).map_err(FmError::Other)?;
                notify(&format!(
                    "{e}. Switching to {} for a new conversation.",
                    next.model().title()
                ));
                *session = next;
                self.respond(session, prompt, on_chunk)
            }
            r => r,
        }
    }

    /// Stops running model requests, commands, and permission prompts.
    pub fn cancel_all(&self) {
        self.cancel.store(true, Ordering::SeqCst);
        if let Ok(a) = self.active.lock() {
            for (_, c) in a.iter() {
                c.cancel();
            }
        }
    }

    /// Call before each new user turn.
    pub fn reset_cancel(&self) {
        self.cancel.store(false, Ordering::SeqCst);
    }
}
