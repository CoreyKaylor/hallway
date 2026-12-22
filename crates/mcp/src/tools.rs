//! The MCP tools and resources.

use craft_mcp_server::{Contents, Effect, Info, Server, Tools, object, string, text_result, tool};
use serde_json::{Value, json};

use crate::{Backend, Roots};

/// Longest request line read (bytes).
const MAX_LINE: usize = 16 << 20;
/// Longest journal file written (entries).
const MAX_JOURNAL_LINES: usize = 10_000;

const INSTRUCTIONS: &str = "Hallway: a fast, structured, keyboard-first chat client for Microsoft Teams. \
Everything a person can do is a command (list_commands); run one with execute_command. \
inspect returns everything on screen as JSON (sidebar, timeline, thread, composer, quick switcher, notice, unavailable features) \
and the commands available now; render returns the screen as text. press_keys types keys as a person would. \
Unavailable features are listed with a reason: report them, don't pretend they worked. \
Message text is the user's: don't repeat it outside this session.";

/// The app's tools over a [`Backend`].
pub struct AppTools<B: Backend> {
    backend: B,
    roots: Roots,
}

impl<B: Backend> AppTools<B> {
    pub fn new(backend: B, roots: Roots) -> Self {
        Self { backend, roots }
    }

    fn json(&mut self, method: &str, params: Value) -> Value {
        match self.backend.call(method, params) {
            Ok(v) => text_result(serde_json::to_string_pretty(&v).unwrap_or_default(), false),
            Err(e) => text_result(e, true),
        }
    }

    fn save_journal(&mut self, args: &Value) -> Value {
        let path = args.get("path").and_then(Value::as_str).unwrap_or("");
        let target = match self.roots.writable(path) {
            Ok(p) => p,
            Err(e) => return text_result(e, true),
        };
        let redact = args.get("redact").and_then(Value::as_bool).unwrap_or(true);
        let entries = match self.backend.call("engine.journal", json!({"redact": redact})) {
            Ok(Value::Array(a)) => a,
            Ok(_) => Vec::new(),
            Err(e) => return text_result(e, true),
        };
        let lines: Vec<String> =
            entries.iter().take(MAX_JOURNAL_LINES).map(|e| json!({"command": e.get("command"), "params": e.get("params")}).to_string()).collect();
        match std::fs::write(&target, lines.join("\n") + "\n") {
            Ok(()) => text_result(format!("wrote {} steps to {}", lines.len(), target.display()), false),
            Err(e) => text_result(format!("{}: {e}", target.display()), true),
        }
    }

    fn load_scenario(&mut self, args: &Value) -> Value {
        let name = args.get("scenario").and_then(Value::as_str).unwrap_or("");
        let resolved = if hallway_fixtures::personas::by_name(name).is_some() {
            name.to_string()
        } else {
            match self.roots.readable(name) {
                Ok(p) => p.display().to_string(),
                Err(e) => return text_result(e, true),
            }
        };
        match self.backend.load(&resolved) {
            Ok(v) => text_result(v.to_string(), false),
            Err(e) => text_result(e, true),
        }
    }
}

fn int(desc: &str) -> Value {
    json!({"type": "integer", "description": desc})
}

impl<B: Backend> Tools for AppTools<B> {
    fn instructions(&self) -> String {
        format!("{INSTRUCTIONS} Connected to {}.", self.backend.describe())
    }

    fn list(&mut self) -> Vec<Value> {
        vec![
            tool("inspect", "Inspect", "Everything on screen as JSON, and the commands available now.", object(json!({}), &[]), Effect::ReadOnly),
            tool(
                "list_commands",
                "List commands",
                "Every command: id, label, shortcut, whether it can run now and why not, parameter schema.",
                object(json!({"search": string("Part of an id or label")}), &[]),
                Effect::ReadOnly,
            ),
            tool(
                "execute_command",
                "Run a command",
                "Run any command by id (list_commands), with its parameters.",
                object(
                    json!({"command": string("Command id, as nav.quickSwitch"), "params": {"type": "object", "description": "The command's parameters"}}),
                    &["command"],
                ),
                Effect::Edits,
            ),
            tool(
                "list_shortcuts",
                "List shortcuts",
                "Every shortcut: command, label, pane, its keys and its defaults; conflicts; settings entries that couldn't be used.",
                object(json!({"search": string("Part of an id or label")}), &[]),
                Effect::ReadOnly,
            ),
            tool(
                "set_shortcut",
                "Set a shortcut",
                "Give a command these keys (\"Ctrl+J\", or \"Timeline: R\" for one pane; [] for none), or its defaults back with reset. Other commands lose a key it takes. The running app keeps it in its settings file.",
                object(
                    json!({
                        "command": string("Command id, as list_shortcuts shows"),
                        "params": {"type": "object", "description": "The parameters it is bound with, for commands listed with some"},
                        "keys": {"type": "array", "items": {"type": "string"}, "description": "The keys; leave out with reset"},
                        "reset": {"type": "boolean", "description": "Give it its default keys back"}
                    }),
                    &["command"],
                ),
                Effect::Edits,
            ),
            tool(
                "render",
                "Render screen",
                "The screen as text, as a person sees it.",
                object(json!({"width": int("Columns (default 120)"), "height": int("Rows (default 32)")}), &[]),
                Effect::ReadOnly,
            ),
            tool(
                "screenshot",
                "Screenshot",
                "The desktop window as a PNG, from its next frame (desktop app over --connect only; render gives text anywhere). Read inspect with it: the picture and the state together.",
                object(json!({}), &[]),
                Effect::ReadOnly,
            ),
            tool(
                "press_keys",
                "Press keys",
                "Press keys in order, separated by spaces: \"Ctrl+K d e s Enter\". Use \"Space\" for a space.",
                object(json!({"keys": string("Keys separated by spaces")}), &["keys"]),
                Effect::Edits,
            ),
            tool(
                "read_messages",
                "Read messages",
                "A conversation's latest messages as the timeline shows them, open or not.",
                object(json!({"conversation": string("Conversation id"), "limit": int("At most this many (default 50)")}), &["conversation"]),
                Effect::ReadOnly,
            ),
            tool(
                "send_message",
                "Send message",
                "Post a message, or a thread reply with replyTo, to a conversation (the open one by default).",
                object(
                    json!({"conversation": string("Conversation id"), "text": string("Message text"), "replyTo": string("Root message of a channel thread")}),
                    &["text"],
                ),
                Effect::Edits,
            ),
            tool(
                "send_file",
                "Share a file",
                "Share a file from inside the automation read root in a conversation (the open one by default), with optional text.",
                object(
                    json!({"path": string("File path inside the read root"), "conversation": string("Conversation id"), "text": string("Message to go with it"), "replyTo": string("Root message of a channel thread")}),
                    &["path"],
                ),
                Effect::Edits,
            ),
            tool(
                "journal",
                "Journal",
                "The commands run so far, replayable.",
                object(json!({"redact": {"type": "boolean", "description": "Hide message text and sensitive fields (default true)"}}), &[]),
                Effect::ReadOnly,
            ),
            tool(
                "save_journal",
                "Save journal",
                "Write the journal as a script (JSON lines) inside the automation write root.",
                object(
                    json!({"path": string("File path inside the write root"), "redact": {"type": "boolean", "description": "Hide message text (default true)"}}),
                    &["path"],
                ),
                Effect::Files,
            ),
            tool(
                "load_scenario",
                "Load scenario",
                "Headless only: start over on a persona (busy-org, new-user, rtl-long-names, flaky-network) or a scenario file inside the read root.",
                object(json!({"scenario": string("Persona name or file path")}), &["scenario"]),
                Effect::Replaces,
            ),
        ]
    }

    fn call(&mut self, name: &str, args: &Value) -> Value {
        let get = |k: &str| args.get(k).cloned().unwrap_or(Value::Null);
        match name {
            "inspect" => self.json("ui.inspect", json!({})),
            "list_commands" => self.json("engine.commands", json!({"search": get("search")})),
            "list_shortcuts" => self.json("keys.list", json!({"search": get("search")})),
            "set_shortcut" => {
                let target = json!({"command": get("command"), "params": get("params")});
                if get("reset").as_bool() == Some(true) {
                    self.json("keys.reset", target)
                } else {
                    self.json("keys.set", json!({"command": get("command"), "params": get("params"), "keys": get("keys")}))
                }
            }
            "execute_command" => self.json("engine.execute", json!({"command": get("command"), "params": get("params")})),
            "render" => match self.backend.call("ui.render", json!({"width": get("width"), "height": get("height")})) {
                Ok(v) => text_result(v.get("text").and_then(Value::as_str).unwrap_or("").to_string(), false),
                Err(e) => text_result(e, true),
            },
            "press_keys" => {
                let keys = args.get("keys").and_then(Value::as_str).unwrap_or("");
                let mut last = Value::Null;
                for k in keys.split_whitespace() {
                    let k = if k.eq_ignore_ascii_case("space") { " " } else { k };
                    let method = if k == " " { "ui.text" } else { "ui.key" };
                    let params = if k == " " { json!({"text": " "}) } else { json!({"key": k}) };
                    match self.backend.call(method, params) {
                        Ok(v) => last = v,
                        Err(e) => return text_result(format!("at key {k}: {e}"), true),
                    }
                }
                text_result(last.to_string(), false)
            }
            "screenshot" => match self.backend.call("ui.screenshot", json!({})) {
                Ok(v) => {
                    let data = v.get("png").and_then(Value::as_str).unwrap_or_default();
                    let size = format!("{}x{} pixels, revision {}", v["width"], v["height"], v["revision"]);
                    json!({"content": [{"type": "image", "data": data, "mimeType": "image/png"}, {"type": "text", "text": size}]})
                }
                Err(e) => text_result(e, true),
            },
            "read_messages" => self.json("data.messages", json!({"conversation": get("conversation"), "limit": get("limit")})),
            "send_message" => {
                let mut params = json!({"text": get("text")});
                for k in ["conversation", "replyTo"] {
                    if let Some(v) = args.get(k) {
                        params[k] = v.clone();
                    }
                }
                self.json("engine.execute", json!({"command": "chat.send", "params": params}))
            }
            "send_file" => {
                let path = match self.roots.readable(args.get("path").and_then(Value::as_str).unwrap_or_default()) {
                    Ok(p) => p,
                    Err(e) => return text_result(e, true),
                };
                let mut params = match hallway_automation::file_params(&path) {
                    Ok(p) => p,
                    Err(e) => return text_result(e, true),
                };
                for k in ["conversation", "text", "replyTo"] {
                    if let Some(v) = args.get(k) {
                        params[k] = v.clone();
                    }
                }
                self.json("engine.execute", json!({"command": "chat.sendFile", "params": params}))
            }
            "journal" => {
                let redact = args.get("redact").and_then(Value::as_bool).unwrap_or(true);
                self.json("engine.journal", json!({"redact": redact}))
            }
            "save_journal" => self.save_journal(args),
            "load_scenario" => self.load_scenario(args),
            _ => text_result(format!("unknown tool {name}"), true),
        }
    }

    fn resources(&self) -> Vec<Value> {
        vec![
            json!({"uri": "app://state", "name": "state", "description": "Everything on screen (ui.inspect)", "mimeType": "application/json"}),
            json!({"uri": "app://commands", "name": "commands", "description": "Every command with its parameters", "mimeType": "application/json"}),
        ]
    }

    fn read_resource(&mut self, uri: &str) -> Option<Result<Contents, String>> {
        let method = match uri {
            "app://state" => "ui.inspect",
            "app://commands" => "engine.commands",
            _ => return None,
        };
        Some(self.backend.call(method, json!({})).map(|v| Contents::json(&v)))
    }
}

/// An MCP server over `backend`, confined to `roots`.
pub fn server<B: Backend>(backend: B, roots: Roots) -> Server<AppTools<B>> {
    let info = Info { name: "hallway", title: "Hallway", version: env!("CARGO_PKG_VERSION"), max_line: MAX_LINE };
    Server::new(info, AppTools::new(backend, roots))
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::server;
    use crate::{Headless, Roots};

    fn call(s: &mut craft_mcp_server::Server<super::AppTools<Headless>>, id: u64, method: &str, params: Value) -> Value {
        let line = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}).to_string();
        serde_json::from_str(&s.handle_line(&line).unwrap()).unwrap()
    }

    fn text(v: &Value) -> String {
        v["result"]["content"][0]["text"].as_str().unwrap_or("").to_string()
    }

    #[test]
    fn an_agent_can_find_switch_and_post_headlessly() {
        let dir = std::env::temp_dir();
        let mut s = server(Headless::new("busy-org").unwrap(), Roots::new(&dir, &dir).unwrap());
        call(&mut s, 1, "initialize", json!({"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "t", "version": "0"}}));
        let tools = call(&mut s, 2, "tools/list", json!({}));
        assert!(tools["result"]["tools"].as_array().unwrap().len() >= 8);
        let r = call(&mut s, 3, "tools/call", json!({"name": "press_keys", "arguments": {"keys": "Ctrl+K i n c i d Enter"}}));
        assert_ne!(r["result"]["isError"], true, "{r}");
        let screen = call(&mut s, 4, "tools/call", json!({"name": "render", "arguments": {}}));
        assert!(text(&screen).contains("#incidents"));
        let r = call(&mut s, 5, "tools/call", json!({"name": "send_message", "arguments": {"text": "from an agent"}}));
        assert_ne!(r["result"]["isError"], true, "{r}");
        let state = call(&mut s, 6, "tools/call", json!({"name": "inspect", "arguments": {}}));
        assert!(text(&state).contains("from an agent"));
        let journal = call(&mut s, 7, "tools/call", json!({"name": "journal", "arguments": {}}));
        assert!(!text(&journal).contains("from an agent"), "MCP journal defaults to redacting message text: {journal}");
    }

    #[test]
    fn files_stay_inside_the_roots() {
        let dir = std::env::temp_dir();
        let mut s = server(Headless::new("new-user").unwrap(), Roots::new(&dir, &dir).unwrap());
        call(&mut s, 1, "initialize", json!({"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "t", "version": "0"}}));
        let r = call(&mut s, 2, "tools/call", json!({"name": "save_journal", "arguments": {"path": "../../../etc/x.jsonl"}}));
        assert_eq!(r["result"]["isError"], true, "{r}");
        let r = call(&mut s, 3, "tools/call", json!({"name": "load_scenario", "arguments": {"scenario": "/etc/passwd"}}));
        assert_eq!(r["result"]["isError"], true, "{r}");
        #[cfg(unix)]
        {
            let link = dir.join(format!("hallway-link-{}", std::process::id()));
            let _ = std::fs::remove_file(&link);
            std::os::unix::fs::symlink("/etc/hostname", &link).unwrap();
            let name = link.file_name().unwrap().to_str().unwrap().to_string();
            let r = call(&mut s, 4, "tools/call", json!({"name": "save_journal", "arguments": {"path": name}}));
            let _ = std::fs::remove_file(&link);
            assert_eq!(r["result"]["isError"], true, "{r}");
        }
    }
}
