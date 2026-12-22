//! The automation interface (`docs/control-protocol.md`): the methods every host answers the
//! same way, whether it is the headless host behind `hallway-cli` and MCP, or the running
//! app behind its control channel. A front-end adds only what needs its own screen
//! (`ui.render`, `ui.key`, `ui.text`).
#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

pub mod keys;
pub mod shots;

use hallway_engine::Session;
use hallway_fixtures::{FixtureProvider, Scenario};
use hallway_model::FixedClock;
use hallway_provider::Provider;
use serde_json::{Value, json};

/// Largest file shared from a path, in bytes (the engine refuses larger ones too).
const MAX_FILE: u64 = 100 << 20;

/// `chat.sendFile` parameters for the file at `path`: its name and its bytes in base64. Callers
/// decide which paths are allowed (the MCP server only reads inside its read root).
///
/// # Errors
/// When the file can't be read, isn't a file, or is too large.
pub fn file_params(path: &std::path::Path) -> Result<Value, String> {
    use base64::Engine as _;
    let meta = std::fs::metadata(path).map_err(|e| format!("{}: {e}", path.display()))?;
    if !meta.is_file() {
        return Err(format!("{} is not a file", path.display()));
    }
    if meta.len() > MAX_FILE {
        return Err(format!("{} is larger than {} MB", path.display(), MAX_FILE >> 20));
    }
    let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).ok_or_else(|| format!("{} names no file", path.display()))?;
    Ok(json!({"name": name, "data": base64::engine::general_purpose::STANDARD.encode(bytes)}))
}

/// `~/x` as a path in the home folder.
fn expand_home(path: &str) -> std::path::PathBuf {
    match (path.strip_prefix("~/"), std::env::var_os("HOME")) {
        (Some(rest), Some(home)) => std::path::Path::new(&home).join(rest),
        _ => std::path::PathBuf::from(path),
    }
}

/// A session and the provider it settles against.
pub struct Host {
    pub session: Session,
    pub provider: Box<dyn Provider + Send>,
    /// What the host calls the account it runs ("busy-org", "graph").
    pub document: String,
    /// Whether `/upload path` may read the computer's files: the apps, on the person's behalf.
    /// Off for agents' hosts, which share files only through `send_file` inside their roots.
    pub local_files: bool,
    /// Shortcuts: the catalog with the person's overrides (`keys.*` methods change them).
    pub keymap: craft_keymap::Keymap,
    /// Set when `keys.set` or `keys.reset` changed the overrides, for the app to save them.
    pub keys_changed: bool,
}

impl Host {
    /// A host on `provider` with the default shortcuts, not yet settled. `document` names the
    /// account (`"graph"`, a persona).
    pub fn new(session: Session, provider: Box<dyn Provider + Send>, document: impl Into<String>) -> Self {
        Self {
            session,
            provider,
            document: document.into(),
            local_files: false,
            keymap: keys::keymap(craft_keymap::Overrides::default()),
            keys_changed: false,
        }
    }

    /// A host on a fixture persona or scenario file, settled.
    ///
    /// # Errors
    /// When the scenario cannot be loaded.
    pub fn fixture(scenario: &str) -> Result<Self, String> {
        let s = Scenario::load(scenario).map_err(|e| e.to_string())?;
        Ok(Self::from_scenario(s))
    }

    pub fn from_scenario(s: Scenario) -> Self {
        let document = s.name.clone();
        let session = Session::new(FixedClock(s.now));
        let mut host = Self::new(session, Box::new(FixtureProvider::new(s)), document);
        host.settle();
        host
    }

    pub fn settle(&mut self) -> usize {
        let mut applied = self.session.settle(self.provider.as_mut());
        let requests = self.session.take_file_requests();
        if requests.is_empty() {
            return applied;
        }
        for path in requests {
            let outcome = if self.local_files {
                let path = expand_home(&path);
                file_params(&path).and_then(|p| self.session.execute("chat.sendFile", &p).map_err(|e| e.0))
            } else {
                Err("sharing a file by path works in the apps; agents use send_file".into())
            };
            if let Err(e) = outcome {
                let _ = self.session.execute("notice.show", &json!({"text": e}));
            }
        }
        applied += self.session.settle(self.provider.as_mut());
        applied
    }

    /// Run a command and settle.
    ///
    /// # Errors
    /// The command's error.
    /// Whether the provider is still answering: poll often while it is, rest otherwise.
    pub fn working(&self) -> bool {
        self.provider.working() || self.session.queued() > 0
    }

    pub fn execute(&mut self, command: &str, params: &Value) -> Result<Value, String> {
        let result = self.session.execute(command, params).map_err(|e| e.0);
        self.settle();
        result
    }
}

/// One method of the automation interface.
pub struct Method {
    pub name: &'static str,
    pub params: &'static str,
    pub doc: &'static str,
    /// Only looks.
    pub read_only: bool,
}

/// The methods [`dispatch`] answers.
pub const METHODS: &[Method] = &[
    Method {
        name: "engine.execute",
        params: "{command, params?}",
        doc: "Run any command (engine.commands lists them), then settle.",
        read_only: false,
    },
    Method {
        name: "engine.commands",
        params: "{search?}",
        doc: "Every command: id, label, shortcut, effect, enabled and why not, parameter schema.",
        read_only: true,
    },
    Method {
        name: "keys.list",
        params: "{search?}",
        doc: "Every shortcut: command, parameters, label, pane, its keys and its default keys; then conflicts and settings entries that couldn't be used.",
        read_only: true,
    },
    Method {
        name: "keys.set",
        params: "{command, params?, keys}",
        doc: "Give a command these keys (\"Ctrl+J\", \"Timeline: R\"; [] for none). Other commands lose a key it takes, and the answer says which. The app saves it in its settings file.",
        read_only: false,
    },
    Method {
        name: "keys.reset",
        params: "{command?, params?}",
        doc: "Give a command its default keys back, or every command when none is named.",
        read_only: false,
    },
    Method {
        name: "engine.journal",
        params: "{redact?}",
        doc: "The commands run so far, replayable with `hallway-cli run --script`.",
        read_only: true,
    },
    Method {
        name: "ui.inspect",
        params: "{}",
        doc: "Revision, focus, the whole view (everything on screen) and the commands available now.",
        read_only: true,
    },
    Method {
        name: "ui.memory",
        params: "{}",
        doc: "What pictures take in memory: how many are kept and their bytes. The desktop app adds its textures (each one's name, size and bytes) and their total.",
        read_only: true,
    },
    Method {
        name: "data.messages",
        params: "{conversation, limit?}",
        doc: "A conversation's messages as the timeline shows them, open or not.",
        read_only: true,
    },
    Method {
        name: "document.revision",
        params: "{}",
        doc: "The account's name and the revision, which moves whenever the view may have changed.",
        read_only: true,
    },
    Method {
        name: "ui.key",
        params: "{key}",
        doc: "Press a key as the person would (\"Ctrl+K\", \"Alt+Shift+Down\", \"Enter\", \"a\"): runs what the keymap maps it to in the current focus.",
        read_only: false,
    },
    Method { name: "ui.text", params: "{text}", doc: "Type text, one character at a time, into whatever has focus.", read_only: false },
    Method { name: "provider.info", params: "{}", doc: "The provider's id, name, protocol version and capabilities.", read_only: true },
    Method { name: "methods.list", params: "{}", doc: "These methods.", read_only: true },
];

/// The method's entry, if it is one of [`METHODS`].
pub fn method(name: &str) -> Option<&'static Method> {
    METHODS.iter().find(|m| m.name == name)
}

/// Answer one automation method.
///
/// # Errors
/// An unknown method, bad parameters, or the command's own error.
pub fn dispatch(host: &mut Host, method: &str, params: &Value) -> Result<Value, String> {
    // Control-channel / automation callers never read arbitrary paths from the host filesystem via
    // `/upload` (agents must use `send_file` within their read root), even when connected to a
    // running desktop/TUI app whose interactive `host.local_files` is true.
    let prev_local_files = host.local_files;
    host.local_files = false;
    let outcome = dispatch_inner(host, method, params);
    if !host.session.take_file_requests().is_empty() {
        let _ = host.session.execute("notice.show", &json!({"text": "sharing a file by path works in the apps; agents use send_file"}));
    }
    host.local_files = prev_local_files;
    outcome
}

fn dispatch_inner(host: &mut Host, method: &str, params: &Value) -> Result<Value, String> {
    match method {
        "engine.execute" => {
            let command = params.get("command").and_then(Value::as_str).ok_or("missing `command` (a command id; see engine.commands)")?;
            let p = params.get("params").cloned().unwrap_or(Value::Null);
            let result = host.execute(command, &p)?;
            Ok(json!({"result": result, "revision": host.session.revision()}))
        }
        "engine.commands" => {
            let search = params.get("search").and_then(Value::as_str).map(str::to_lowercase);
            let list: Vec<_> = host
                .session
                .commands()
                .into_iter()
                .filter(|c| search.as_ref().is_none_or(|s| c.id.to_lowercase().contains(s) || c.label.to_lowercase().contains(s)))
                .collect();
            let mut list = serde_json::to_value(list).map_err(|e| e.to_string())?;
            with_keys(&host.keymap, &mut list);
            Ok(list)
        }
        "keys.list" => Ok(keys_list(&host.keymap, params.get("search").and_then(Value::as_str))),
        "keys.set" => {
            let command = command_param(params)?;
            let texts = params.get("keys").and_then(Value::as_array).ok_or("missing `keys` (a list such as [\"Ctrl+J\"])")?;
            let mut bindings = Vec::new();
            for t in texts {
                let t = t.as_str().ok_or("each key is text, such as \"Ctrl+J\"")?;
                bindings.push(craft_keymap::Binding::parse(t).map_err(|e| format!("`{t}`: {e}"))?);
            }
            let assigned = host.keymap.set_bindings(&command, bindings, craft_keymap::Policy::Steal).map_err(|e| assign_error(&e))?;
            host.keys_changed = true;
            let taken: Vec<Value> = assigned.taken_from.iter().map(|h| json!({"command": h.command.key(), "key": h.binding.to_string()})).collect();
            Ok(json!({"command": command.key(), "keys": keys::keys_for_ref(&host.keymap, &command), "takenFrom": taken}))
        }
        "keys.reset" => {
            if params.get("command").is_some() {
                let command = command_param(params)?;
                if !host.keymap.reset(&command) {
                    return Err(format!("no shortcut command `{}` (keys.list lists them)", command.key()));
                }
            } else {
                host.keymap.reset_all();
            }
            host.keys_changed = true;
            Ok(keys_list(&host.keymap, None))
        }
        "engine.journal" => {
            let redact = params.get("redact").and_then(Value::as_bool).unwrap_or(false);
            serde_json::to_value(host.session.journal(redact)).map_err(|e| e.to_string())
        }
        "ui.inspect" => {
            let mut v = host.session.inspect();
            if let Some(list) = v.get_mut("commands") {
                with_keys(&host.keymap, list);
            }
            Ok(v)
        }
        "data.messages" => {
            let conv = params.get("conversation").and_then(Value::as_str).ok_or("missing `conversation`")?;
            let limit = params.get("limit").and_then(Value::as_u64).map_or(50, |l| usize::try_from(l).unwrap_or(usize::MAX));
            if !host.session.ensure_loaded(conv) {
                host.settle();
                // A provider on the network answers after this settle: say so rather than
                // answer with an empty list that reads as an empty conversation.
                if !host.session.ensure_loaded(conv) && host.session.messages(conv, 0).is_some() {
                    return Err(format!("`{conv}`'s messages are still loading; ask again in a moment"));
                }
            }
            let rows = host.session.messages(conv, limit).ok_or_else(|| format!("no conversation `{conv}`"))?;
            serde_json::to_value(rows).map_err(|e| e.to_string())
        }
        "document.revision" => Ok(json!({"document": host.document, "revision": host.session.revision()})),
        "ui.key" => {
            let name = params.get("key").and_then(Value::as_str).ok_or("missing `key` (as \"Ctrl+K\", \"Enter\", \"a\")")?;
            let key = keys::parse_key(name).ok_or_else(|| format!("unknown key `{name}`"))?;
            let quit = keys::press(host, key)?;
            Ok(json!({"focus": host.session.focus(), "revision": host.session.revision(), "quit": quit}))
        }
        "ui.text" => {
            let text = params.get("text").and_then(Value::as_str).ok_or("missing `text`")?;
            for c in text.chars() {
                keys::press(host, keys::KeyEvent::char(c))?;
            }
            Ok(json!({"focus": host.session.focus(), "revision": host.session.revision()}))
        }
        "provider.info" => serde_json::to_value(host.provider.info()).map_err(|e| e.to_string()),
        "ui.memory" => {
            let (count, bytes) = host.session.picture_memory();
            Ok(json!({"pictures": {"count": count, "bytes": bytes}}))
        }
        "ui.screenshot" => {
            Err("screenshots need the desktop app's window: run `hallway --control` and connect to it; ui.render gives the screen as text here"
                .into())
        }
        "methods.list" => Ok(json!(METHODS.iter().map(|m| json!({"method": m.name, "params": m.params, "doc": m.doc})).collect::<Vec<_>>())),
        _ => Err(format!("unknown method `{method}`; methods.list lists them")),
    }
}

/// Run a script: one command per line, as `id`, `id {json}`, `id={json}`, or a journal entry
/// `{"command": …, "params": …}`. Blank lines and `#` comments are skipped. Stops at the
/// first failure.
///
/// # Errors
/// The failing line, numbered from 1, and why.
pub fn run_script(host: &mut Host, script: &str) -> Result<Vec<Value>, String> {
    let mut out = Vec::new();
    for (n, line) in script.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (command, params) = parse_step(line).map_err(|e| format!("line {}: {e}", n + 1))?;
        let r = host.execute(&command, &params).map_err(|e| format!("line {} ({command}): {e}", n + 1))?;
        out.push(r);
    }
    Ok(out)
}

/// One script step: `id`, `id {json}`, `id={json}` or `{"command": …, "params": …}`.
///
/// # Errors
/// When the line is none of those.
pub fn parse_step(line: &str) -> Result<(String, Value), String> {
    let line = line.trim();
    if line.starts_with('{') {
        let v: Value = serde_json::from_str(line).map_err(|e| format!("not JSON: {e}"))?;
        let command = v.get("command").and_then(Value::as_str).ok_or("a JSON step needs `command`")?.to_string();
        return Ok((command, v.get("params").cloned().unwrap_or(Value::Null)));
    }
    let split = line.find(|c: char| c == '=' || c.is_whitespace());
    match split {
        None => Ok((line.to_string(), Value::Null)),
        Some(i) => {
            let rest = line[i + 1..].trim();
            let params = if rest.is_empty() { Value::Null } else { serde_json::from_str(rest).map_err(|e| format!("params are not JSON: {e}"))? };
            Ok((line[..i].to_string(), params))
        }
    }
}

/// The command a `keys.*` call names: `command`, with `params` for a command bound with
/// parameters (`timeline.move` with `{"delta": 1}`).
fn command_param(params: &Value) -> Result<craft_keymap::CommandRef, String> {
    let id = params.get("command").and_then(Value::as_str).ok_or("missing `command` (keys.list lists them)")?;
    let p = params.get("params").cloned().unwrap_or(Value::Null);
    Ok(craft_keymap::CommandRef::with_params(id, if p.as_object().is_some_and(serde_json::Map::is_empty) { Value::Null } else { p }))
}

fn assign_error(e: &craft_keymap::AssignError) -> String {
    match e {
        craft_keymap::AssignError::UnknownCommand => "no shortcut command by that name (keys.list lists them)".into(),
        craft_keymap::AssignError::UnknownScope(s) => {
            format!("no pane `{s}`: use Sidebar, Timeline, Composer, Thread, Switcher, Search or Message box")
        }
        other => format!("{other:?}"),
    }
}

/// Each command in `list` (from `engine.commands` or `ui.inspect`) with the keys that run it.
fn with_keys(keymap: &craft_keymap::Keymap, list: &mut Value) {
    for c in list.as_array_mut().into_iter().flatten() {
        if let Some(id) = c.get("id").and_then(Value::as_str) {
            let keys = keys::keys_for(keymap, id);
            c["keys"] = json!(keys);
        }
    }
}

fn keys_list(keymap: &craft_keymap::Keymap, search: Option<&str>) -> Value {
    let search = search.map(str::to_lowercase);
    let shortcuts: Vec<Value> = keymap
        .catalog()
        .iter()
        .filter(|b| search.as_ref().is_none_or(|s| b.command.id.to_lowercase().contains(s) || b.label.to_lowercase().contains(s)))
        .map(|b| {
            json!({
                "command": b.command.id,
                "params": b.command.params,
                "label": b.label,
                "pane": if b.scope.is_app() { Value::Null } else { json!(b.scope.to_string()) },
                "keys": keys::keys_for_ref(keymap, &b.command),
                "defaults": keymap.default_bindings(&b.command).iter().map(|k| k.text(&b.scope)).collect::<Vec<_>>(),
            })
        })
        .collect();
    let conflicts: Vec<Value> = keymap.conflicts().iter().map(|c| json!({"key": c.chord.to_string(), "a": c.a.0.key(), "b": c.b.0.key()})).collect();
    let problems: Vec<String> = keymap.problems().iter().map(|p| format!("{p:?}")).collect();
    json!({"shortcuts": shortcuts, "conflicts": conflicts, "problems": problems})
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{Host, dispatch, parse_step, run_script};

    #[test]
    fn steps_parse_in_every_form() {
        assert_eq!(parse_step("nav.next").unwrap().0, "nav.next");
        assert_eq!(parse_step("chat.send {\"text\":\"hi\"}").unwrap().1["text"], "hi");
        assert_eq!(parse_step("chat.send={\"text\":\"hi\"}").unwrap().1["text"], "hi");
        assert_eq!(parse_step("{\"command\":\"nav.next\"}").unwrap().0, "nav.next");
        assert!(parse_step("chat.send {nope").is_err());
    }

    #[test]
    fn a_script_stops_at_the_first_failure_and_names_its_line() {
        let mut host = Host::fixture("new-user").unwrap();
        let err = run_script(&mut host, "# comment\nnav.next\nnav.nope\nnav.next").unwrap_err();
        assert!(err.starts_with("line 3"));
    }

    #[test]
    fn execute_reports_the_revision_it_moved_to() {
        let mut host = Host::fixture("new-user").unwrap();
        let before = host.session.revision();
        let r = dispatch(&mut host, "engine.execute", &json!({"command": "nav.quickSwitch"})).unwrap();
        assert!(r["revision"].as_u64().unwrap() > before);
        assert!(dispatch(&mut host, "nope", &json!({})).is_err());
    }
}
