//! Slash commands typed in a message box: `/status`, `/away`, `/search`, `/remind` and the rest.
//! Each runs a registered command (so agents can do the same directly); none is sent as text.
//! `//` at the start sends a message that begins with `/`.

use chrono::{DateTime, Duration, Utc};
use serde_json::{Value, json};

use crate::{CommandError, Session};

/// Every slash command: name, how to use it, what it does.
pub(crate) const SLASH: [(&str, &str, &str); 20] = [
    ("status", "/status [emoji/text] [for 30m|2h|until 5pm|today|clear]", "Set your status, open the status editor, or clear it"),
    ("away", "/away [for 1h]", "Show as away"),
    ("brb", "/brb [for 30m]", "Show as be right back"),
    ("busy", "/busy [for 1h]", "Show as busy"),
    ("dnd", "/dnd [for 1h]", "Do not disturb"),
    ("offline", "/offline [for 1h]", "Appear offline"),
    ("active", "/active", "Show as available, as the service decides"),
    ("search", "/search query", "Search messages (from:@name in:#channel before: has:file)"),
    ("open", "/open name", "Open a conversation"),
    ("rename", "/rename [name|reset]", "Rename the current channel locally, or reset to its Teams name"),
    ("remind", "/remind me [to] what in 20m|at 15:30|tomorrow", "A reminder in your tasks"),
    ("upload", "/upload path", "Share a file from this computer"),
    ("call", "/call [@person | video | subject]", "Ring people in Teams, or start & join a channel meeting"),
    ("meet", "/meet [subject]", "Post a Teams meeting card here (click Join when ready)"),
    ("settings", "/settings [account|appearance|notifications|time|privacy]", "Open Settings"),
    ("logout", "/logout", "Open Account settings to sign out"),
    ("shrug", "/shrug [text]", "Send text with ¯\\_(ツ)_/¯"),
    ("me", "/me text", "Send an action, in italics"),
    ("help", "/help", "List these commands"),
    ("clear", "/clear", "Empty the message box"),
];

/// What the message box shows under a draft that starts with `/`.
pub(crate) fn hint(draft: &str) -> Option<String> {
    let rest = draft.strip_prefix('/').filter(|r| !r.starts_with('/'))?;
    let (name, _) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
    let typed_whole = rest.contains(char::is_whitespace);
    let matching: Vec<&(&str, &str, &str)> = SLASH.iter().filter(|(n, ..)| if typed_whole { *n == name } else { n.starts_with(name) }).collect();
    match matching.as_slice() {
        [] => Some(format!("No command /{name}. /help lists them; start with // to send text that begins with /.")),
        [(_, usage, about)] => Some(format!("{usage} · {about}")),
        many => Some(many.iter().map(|(n, ..)| format!("/{n}")).collect::<Vec<_>>().join("  ")),
    }
}

/// What a draft turned out to be.
pub(crate) enum Outcome {
    /// Not a command: send this text.
    Send(String),
    /// A command ran; the draft can go.
    Ran(Value),
}

/// Run `text` if it is a slash command; otherwise say what to send. Commands run directly (not
/// through `Session::execute`), so the journal holds the draft once and replays it once.
pub(crate) fn run(s: &mut Session, text: &str) -> Result<Outcome, CommandError> {
    let trimmed = text.trim();
    if let Some(literal) = trimmed.strip_prefix("//") {
        return Ok(Outcome::Send(format!("/{literal}")));
    }
    let Some(rest) = trimmed.strip_prefix('/') else { return Ok(Outcome::Send(text.to_string())) };
    let (name, args) = rest.split_once(char::is_whitespace).map_or((rest, ""), |(n, a)| (n, a.trim()));
    let exec = |s: &mut Session, id: &str, p: Value| {
        let spec = crate::commands::command(id).ok_or_else(|| CommandError(format!("no command {id}")))?;
        crate::commands::check_enabled(spec, s).map_err(|reason| CommandError(format!("/{name}: {reason}")))?;
        (spec.run)(s, &p).map(Outcome::Ran)
    };
    match name {
        "status" => {
            if args.is_empty() {
                return exec(s, "status.open", json!({}));
            }
            if args.eq_ignore_ascii_case("clear") {
                return exec(s, "status.clear", json!({}));
            }
            let now = s.clock.now();
            let zone = crate::view::local(&s.state().ui).zone;
            let (text, params) = parse_status_args(args, now, zone);
            if text.is_empty() { exec(s, "status.open", json!({})) } else { exec(s, "status.set", params) }
        }
        "away" | "brb" | "busy" | "dnd" | "offline" | "active" => {
            let availability = match name {
                "away" => "away",
                "brb" => "beRightBack",
                "busy" => "busy",
                "dnd" => "doNotDisturb",
                "offline" => "offline",
                _ => "automatic",
            };
            let (_, minutes) = split_for(args);
            exec(s, "presence.set", json!({"availability": availability, "minutes": minutes}))
        }
        "search" => exec(s, "search.open", json!({"query": args})),
        "call" => {
            let params = parse_call_args(s, args)?;
            exec(s, "call.start", params)
        }
        "meet" => exec(s, "meeting.create", json!({"subject": args})),
        "open" => {
            let best = crate::switcher::rank(s.state(), args)
                .into_iter()
                .next()
                .ok_or_else(|| CommandError(format!("no conversation matches \"{args}\"")))?;
            exec(s, "nav.select", json!({"conversation": best}))
        }
        "rename" => {
            if args.is_empty() {
                exec(s, "channel.renameOpen", json!({}))
            } else if args.eq_ignore_ascii_case("reset") {
                exec(s, "channel.rename", json!({"name": ""}))
            } else {
                exec(s, "channel.rename", json!({"name": args}))
            }
        }
        "details" => exec(s, "channel.details", json!({})),
        "remind" => {
            let now = s.clock.now();
            let (what, at) = reminder(args, now, crate::view::local(&s.state().ui).zone)?;
            exec(s, "reminder.create", json!({"text": what, "at": at.to_rfc3339()}))
        }
        "upload" => {
            if args.is_empty() {
                return Err(CommandError("/upload needs a path: /upload ~/notes.txt".into()));
            }
            s.state_mut().ui.file_requests.push(args.to_string());
            Ok(Outcome::Ran(json!({"path": args})))
        }
        "settings" => {
            if args.is_empty() {
                exec(s, "settings.open", json!({}))
            } else {
                exec(s, "settings.open", json!({"tab": args}))
            }
        }
        "logout" => {
            let _ = exec(s, "settings.open", json!({"tab": "account"}))?;
            exec(s, "account.signOut", json!({"confirm": false}))
        }
        "shrug" => Ok(Outcome::Send(format!("{args} ¯\\_(ツ)_/¯").trim_start().to_string())),
        "me" if !args.is_empty() => Ok(Outcome::Send(format!("_{args}_"))),
        "help" => {
            let list: Vec<String> = SLASH.iter().map(|(_, usage, about)| format!("{usage}: {about}")).collect();
            exec(s, "notice.show", json!({"text": list.join(" · ")}))
        }
        "clear" => Ok(Outcome::Ran(Value::Null)),
        _ => Err(CommandError(format!("no command /{name}; /help lists them, and // sends text that begins with /"))),
    }
}

/// Parse `/call [@person...] [video] [subject]`.
fn parse_call_args(s: &Session, args: &str) -> Result<Value, CommandError> {
    let trimmed = args.trim();
    if trimmed.is_empty() {
        return Ok(json!({}));
    }
    let mut video: Option<bool> = None;
    let mut mentions: Vec<String> = Vec::new();
    let mut rest_words: Vec<&str> = Vec::new();
    for tok in trimmed.split_whitespace() {
        if tok.eq_ignore_ascii_case("video") || tok.eq_ignore_ascii_case("--video") {
            video = Some(true);
        } else if tok.eq_ignore_ascii_case("audio") || tok.eq_ignore_ascii_case("--audio") {
            video = Some(false);
        } else if let Some(name) = tok.strip_prefix('@').filter(|n| !n.is_empty()) {
            mentions.push(name.trim_end_matches([',', ':']).to_string());
        } else {
            rest_words.push(tok);
        }
    }
    let mut obj = serde_json::Map::new();
    if let Some(v) = video {
        obj.insert("video".into(), json!(v));
    }
    if !mentions.is_empty() {
        let mut people = Vec::new();
        for query in mentions {
            let q = query.to_lowercase();
            let found = s
                .state()
                .data
                .people
                .values()
                .filter(|p| !s.state().data.is_me(&p.id))
                .find(|p| p.display_name.to_lowercase() == q)
                .or_else(|| {
                    s.state().data.people.values().filter(|p| !s.state().data.is_me(&p.id)).find(|p| p.display_name.to_lowercase().starts_with(&q))
                })
                .or_else(|| {
                    s.state().data.people.values().filter(|p| !s.state().data.is_me(&p.id)).find(|p| p.display_name.to_lowercase().contains(&q))
                })
                .ok_or_else(|| CommandError(format!("no person matches \"@{query}\"")))?;
            if !people.iter().any(|id| id == found.id.as_str()) {
                people.push(found.id.to_string());
            }
        }
        obj.insert("people".into(), json!(people));
    } else if !rest_words.is_empty() {
        obj.insert("subject".into(), json!(rest_words.join(" ")));
    }
    Ok(Value::Object(obj))
}

/// Parse `/status <text> [for 2h | until 3:30pm | until tomorrow | today | this week]`.
fn parse_status_args(args: &str, now: DateTime<Utc>, zone: crate::time::Zone) -> (String, Value) {
    let trimmed = args.trim();
    if let Some((text, span)) = trimmed.rsplit_once(" for ").or_else(|| trimmed.strip_prefix("for ").map(|s| ("", s)))
        && let Some(m) = minutes(span.trim())
    {
        let text = text.trim().to_string();
        return (text.clone(), json!({"text": text, "minutes": m}));
    }
    if let Some((text, when)) = trimmed.rsplit_once(" until ") {
        let w = when.trim();
        let at_time = |t: &str, day_plus: i64| -> Option<DateTime<Utc>> {
            let time = crate::time::parse_time_of_day(t)?;
            let date = zone.date(now) + Duration::days(day_plus);
            zone.resolve_local(date.and_time(time), Some(now))
        };
        let resolved = if let Some(t) = w.strip_prefix("tomorrow at ") {
            at_time(t.trim(), 1)
        } else if w.eq_ignore_ascii_case("tomorrow") {
            at_time("09:00", 1)
        } else if let Some(today) = at_time(w, 0) {
            if today > now { Some(today) } else { at_time(w, 1) }
        } else {
            None
        };
        if let Some(until) = resolved {
            let text = text.trim().to_string();
            return (text.clone(), json!({"text": text, "until": until.to_rfc3339()}));
        }
    }
    if let Some(text) = trimmed.strip_suffix(" today").filter(|t| !t.trim().is_empty()) {
        let text = text.trim().to_string();
        return (text.clone(), json!({"text": text, "expiry": "today"}));
    }
    if let Some(text) = trimmed.strip_suffix(" this week").filter(|t| !t.trim().is_empty()) {
        let text = text.trim().to_string();
        return (text.clone(), json!({"text": text, "expiry": "week"}));
    }
    (trimmed.to_string(), json!({"text": trimmed}))
}

/// `text … for 2h` → (`text …`, minutes).
fn split_for(args: &str) -> (String, Option<i64>) {
    if let Some((text, span)) = args.rsplit_once(" for ").or_else(|| args.strip_prefix("for ").map(|s| ("", s)))
        && let Some(m) = minutes(span.trim())
    {
        return (text.trim().to_string(), Some(m));
    }
    (args.trim().to_string(), None)
}

/// `30m`, `2h`, `1d`, `45 minutes`, `3 hours`, `2 days` as minutes.
fn minutes(s: &str) -> Option<i64> {
    let s = s.trim().to_lowercase();
    let digits: String = s.chars().take_while(char::is_ascii_digit).collect();
    let n: i64 = digits.parse().ok()?;
    let unit = s[digits.len()..].trim();
    let per = match unit {
        "m" | "min" | "mins" | "minute" | "minutes" => 1,
        "h" | "hr" | "hrs" | "hour" | "hours" => 60,
        "d" | "day" | "days" => 60 * 24,
        _ => return None,
    };
    n.checked_mul(per).filter(|m| *m > 0)
}

/// `me [to] <what> in 20m` / `at 15:30` / `tomorrow [at 9:00]` → (what, when, in UTC).
pub(crate) fn reminder(args: &str, now: DateTime<Utc>, zone: crate::time::Zone) -> Result<(String, DateTime<Utc>), CommandError> {
    let usage = || CommandError("/remind me to … in 20m, at 15:30 (or 3:30pm), or tomorrow".into());
    let rest = args.strip_prefix("me ").ok_or_else(usage)?.trim();
    let rest = rest.strip_prefix("to ").unwrap_or(rest);
    let at_time = |t: &str, day_plus: i64| -> Option<DateTime<Utc>> {
        let time = crate::time::parse_time_of_day(t)?;
        let date = zone.date(now) + Duration::days(day_plus);
        zone.resolve_local(date.and_time(time), Some(now))
    };
    if let Some((what, span)) = rest.rsplit_once(" in ")
        && let Some(m) = minutes(span)
    {
        return Ok((what.trim().to_string(), now + Duration::minutes(m)));
    }
    if let Some((what, t)) = rest.rsplit_once(" tomorrow at ") {
        return at_time(t.trim(), 1).map(|w| (what.trim().to_string(), w)).ok_or_else(usage);
    }
    if let Some(what) = rest.strip_suffix(" tomorrow") {
        return at_time("09:00", 1).map(|w| (what.trim().to_string(), w)).ok_or_else(usage);
    }
    if let Some((what, t)) = rest.rsplit_once(" at ") {
        let today = at_time(t.trim(), 0).ok_or_else(usage)?;
        let when = if today > now { today } else { at_time(t.trim(), 1).ok_or_else(usage)? };
        return Ok((what.trim().to_string(), when));
    }
    Err(usage())
}

#[cfg(test)]
mod tests {
    use chrono::{TimeZone, Timelike, Utc};

    use super::{hint, minutes, reminder, split_for};

    #[test]
    fn durations_and_reminder_times_read_like_people_write_them() {
        assert_eq!(minutes("90m"), Some(90));
        assert_eq!(minutes("2 hours"), Some(120));
        assert_eq!(minutes("1d"), Some(1440));
        assert_eq!(minutes("soon"), None);
        assert_eq!(split_for("🌴 Out for 2d"), ("🌴 Out".to_string(), Some(2880)));
        assert_eq!(split_for("Waiting for the kiln"), ("Waiting for the kiln".to_string(), None));
        let now = Utc.with_ymd_and_hms(2026, 11, 25, 14, 0, 0).single().unwrap();
        let utc = crate::time::Zone::from_offset_minutes(0);
        let (what, at) = reminder("me to call Ada in 20m", now, utc).unwrap();
        assert_eq!((what.as_str(), at.minute()), ("call Ada", 20));
        let (_, at) = reminder("me check glaze at 09:30", now, crate::time::Zone::from_offset_minutes(60)).unwrap();
        assert!(at > now, "a time already past today means tomorrow");
        assert_eq!(at.hour(), 8, "09:30 an hour east of UTC");
        assert!(reminder("someone else in 5m", now, utc).is_err());
        let (_, pm) = reminder("me to leave at 3:30pm", now, utc).unwrap();
        assert_eq!((pm.hour(), pm.minute()), (15, 30));
    }

    #[test]
    fn the_box_says_what_a_slash_command_will_do() {
        assert!(hint("/st").is_some_and(|h| h.contains("/status")));
        assert!(hint("/status Out").is_some_and(|h| h.contains("Set your status")));
        assert!(hint("/nope x").is_some_and(|h| h.contains("No command")));
        assert!(hint("//literal").is_none() && hint("plain").is_none());
    }
}
