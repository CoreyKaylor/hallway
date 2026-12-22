//! Rich status composer, presets, recents, expiry math and emoji splitting.
//!
//! Outgoing statuses go to Microsoft Graph as clean plain UTF-8 (`"{emoji} {text}"`), so people
//! on official Teams clients see natural status messages without custom syntax. Incoming statuses
//! (including ones set in official Teams) split any leading emoji for compact badge display.

use chrono::{DateTime, Datelike, Duration, NaiveTime, Utc};
use hallway_model::Presence;
use serde::{Deserialize, Serialize};

use crate::ui::Focus;

/// Maximum length Microsoft Graph accepts for a status message.
pub const MAX_STATUS_CHARS: usize = 280;
/// Maximum number of user-saved personal presets roamed with the account.
pub(crate) const MAX_CUSTOM_PRESETS: usize = 30;
/// Maximum number of recent custom statuses remembered and roamed.
pub(crate) const MAX_RECENT_STATUSES: usize = 5;

/// How long a status lasts before clearing automatically.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum StatusExpiry {
    #[default]
    Never,
    #[serde(rename = "30m")]
    Minutes30,
    #[serde(rename = "1h")]
    Hour1,
    #[serde(rename = "2h")]
    Hours2,
    #[serde(rename = "4h")]
    Hours4,
    Today,
    #[serde(rename = "week")]
    ThisWeek,
}

impl StatusExpiry {
    pub const ALL: [StatusExpiry; 7] = [
        StatusExpiry::Never,
        StatusExpiry::Minutes30,
        StatusExpiry::Hour1,
        StatusExpiry::Hours2,
        StatusExpiry::Hours4,
        StatusExpiry::Today,
        StatusExpiry::ThisWeek,
    ];

    pub fn id(self) -> &'static str {
        match self {
            StatusExpiry::Never => "never",
            StatusExpiry::Minutes30 => "30m",
            StatusExpiry::Hour1 => "1h",
            StatusExpiry::Hours2 => "2h",
            StatusExpiry::Hours4 => "4h",
            StatusExpiry::Today => "today",
            StatusExpiry::ThisWeek => "week",
        }
    }

    pub fn from_id(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "never" | "none" | "dontclear" | "don't clear" => Some(StatusExpiry::Never),
            "30m" | "30" => Some(StatusExpiry::Minutes30),
            "1h" | "60" | "60m" => Some(StatusExpiry::Hour1),
            "2h" | "120" | "120m" => Some(StatusExpiry::Hours2),
            "4h" | "240" | "240m" => Some(StatusExpiry::Hours4),
            "today" | "eod" => Some(StatusExpiry::Today),
            "week" | "thisweek" | "this week" => Some(StatusExpiry::ThisWeek),
            _ => None,
        }
    }

    /// Full human-readable label (also used for accessibility).
    pub fn label(self) -> &'static str {
        match self {
            StatusExpiry::Never => "Don't clear",
            StatusExpiry::Minutes30 => "30 minutes",
            StatusExpiry::Hour1 => "1 hour",
            StatusExpiry::Hours2 => "2 hours",
            StatusExpiry::Hours4 => "4 hours",
            StatusExpiry::Today => "Today",
            StatusExpiry::ThisWeek => "This week",
        }
    }

    /// Compact pill label.
    pub fn short_label(self) -> &'static str {
        match self {
            StatusExpiry::Never => "Don't clear",
            StatusExpiry::Minutes30 => "30m",
            StatusExpiry::Hour1 => "1h",
            StatusExpiry::Hours2 => "2h",
            StatusExpiry::Hours4 => "4h",
            StatusExpiry::Today => "Today",
            StatusExpiry::ThisWeek => "This week",
        }
    }

    /// Concrete UTC expiration time in `zone`, calculated via `chrono`.
    pub fn resolve(self, now: DateTime<Utc>, zone: crate::time::Zone) -> Option<DateTime<Utc>> {
        match self {
            StatusExpiry::Never => None,
            StatusExpiry::Minutes30 => Some(now + Duration::minutes(30)),
            StatusExpiry::Hour1 => Some(now + Duration::hours(1)),
            StatusExpiry::Hours2 => Some(now + Duration::hours(2)),
            StatusExpiry::Hours4 => Some(now + Duration::hours(4)),
            StatusExpiry::Today => {
                let local_now = zone.local(now);
                let end_time = NaiveTime::from_hms_opt(23, 59, 0)?;
                let mut date = local_now.date();
                if local_now.time() >= end_time {
                    date += Duration::days(1);
                }
                zone.resolve_local(date.and_time(end_time), Some(now))
            }
            StatusExpiry::ThisWeek => {
                let local_now = zone.local(now);
                let end_time = NaiveTime::from_hms_opt(18, 0, 0)?;
                // Monday = 0 .. Friday = 4 .. Sunday = 6.
                let day = i64::from(local_now.weekday().num_days_from_monday());
                let days_ahead = if day < 4 || (day == 4 && local_now.time() < end_time) { 4 - day } else { 4 + 7 - day };
                let date = local_now.date() + Duration::days(days_ahead);
                zone.resolve_local(date.and_time(end_time), Some(now))
            }
        }
    }

    /// Duration in minutes for pairing `setUserPreferredPresence` (at most 7 days).
    pub fn minutes(self, now: DateTime<Utc>, zone: crate::time::Zone) -> Option<u32> {
        let until = self.resolve(now, zone)?;
        let mins = (until - now).num_minutes().clamp(1, 7 * 24 * 60);
        u32::try_from(mins).ok()
    }
}

/// One status preset (built-in, user-saved custom, or recent).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StatusPreset {
    pub id: String,
    #[serde(default)]
    pub emoji: String,
    pub text: String,
    #[serde(default)]
    pub expiry: StatusExpiry,
    /// Optional Teams availability to pair when applying this preset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub presence: Option<Presence>,
    #[serde(default)]
    pub custom: bool,
}

/// Built-in starter presets: expressive, practical, and paired with sensible Teams availability.
pub(crate) fn default_presets() -> Vec<StatusPreset> {
    vec![
        StatusPreset {
            id: "builtin-focus".into(),
            emoji: "🎧".into(),
            text: "Deep focus".into(),
            expiry: StatusExpiry::Hours2,
            presence: Some(Presence::DoNotDisturb),
            custom: false,
        },
        StatusPreset {
            id: "builtin-meeting".into(),
            emoji: "📅".into(),
            text: "In a meeting".into(),
            expiry: StatusExpiry::Hour1,
            presence: Some(Presence::Busy),
            custom: false,
        },
        StatusPreset {
            id: "builtin-coffee".into(),
            emoji: "☕".into(),
            text: "Coffee break".into(),
            expiry: StatusExpiry::Minutes30,
            presence: Some(Presence::BeRightBack),
            custom: false,
        },
        StatusPreset {
            id: "builtin-lunch".into(),
            emoji: "🍲".into(),
            text: "Out for lunch".into(),
            expiry: StatusExpiry::Hour1,
            presence: Some(Presence::Away),
            custom: false,
        },
        StatusPreset {
            id: "builtin-remote".into(),
            emoji: "🏡".into(),
            text: "Working remotely".into(),
            expiry: StatusExpiry::Today,
            presence: None,
            custom: false,
        },
        StatusPreset {
            id: "builtin-vacation".into(),
            emoji: "🌴".into(),
            text: "Vacationing".into(),
            expiry: StatusExpiry::Never,
            presence: Some(Presence::Offline),
            custom: false,
        },
    ]
}

/// The open Status modal state.
#[derive(Clone, Debug)]
pub(crate) struct StatusEditor {
    pub(crate) emoji: Option<String>,
    pub(crate) text: String,
    pub(crate) expiry: StatusExpiry,
    /// `None`: keep current availability; `Some(Presence::Unknown)`: reset to automatic;
    /// `Some(p)`: set availability to `p`.
    pub(crate) presence: Option<Presence>,
    /// Selected index in the combined presets + recents list.
    pub(crate) selected: usize,
    pub(crate) back: Focus,
}

impl StatusEditor {
    /// Clean plain UTF-8 message for Microsoft Graph (`"{emoji} {text}"`), or `None` if empty.
    pub(crate) fn format_message(&self) -> Option<String> {
        compose_message(self.emoji.as_deref(), &self.text)
    }
}

/// Combine an optional emoji and text into the native plain-UTF-8 string Microsoft Teams displays.
pub(crate) fn compose_message(emoji: Option<&str>, text: &str) -> Option<String> {
    let e = emoji.map(str::trim).filter(|s| !s.is_empty());
    let t = text.trim();
    match (e, t.is_empty()) {
        (Some(e), true) => Some(e.to_string()),
        (Some(e), false) => Some(format!("{e} {t}")),
        (None, true) => None,
        (None, false) => Some(t.to_string()),
    }
}

/// Split a status message into `(leading_emoji, remaining_text)`.
pub(crate) fn split(raw: &str) -> (Option<String>, String) {
    match crate::emoji::leading_emoji(raw) {
        Some((e, rest)) => (Some(e), rest.to_string()),
        None => (None, raw.trim().to_string()),
    }
}

/// Format an active status expiration time for display: `"until 3:30 PM"`, `"until tomorrow 9:00 AM"`,
/// `"until Fri 6:00 PM"`, or `"until Nov 30"`. Returns `None` if already expired.
pub(crate) fn format_until(until: DateTime<Utc>, now: DateTime<Utc>, local: &crate::time::Local) -> Option<String> {
    if until <= now {
        return None;
    }
    let d = local.date(until);
    let today = local.date(now);
    let days = (d - today).num_days();
    let label = match days {
        0 => format!("until {}", local.clock(until)),
        1 => format!("until tomorrow {}", local.clock(until)),
        2..=6 => format!("until {} {}", d.format("%a"), local.clock(until)),
        _ => {
            let fmt = if local.dates == crate::time::Dates::MonthDay { "%b %-d" } else { "%-d %b" };
            format!("until {}", d.format(fmt))
        }
    };
    Some(label)
}

/// Parse an availability string parameter into `Option<Presence>`:
/// - `"keep"` / `""` -> `Ok(None)` (keep current availability)
/// - `"automatic"` / `"auto"` -> `Ok(Some(Presence::Unknown))`
/// - `"available"`, `"busy"`, `"doNotDisturb"`/`"dnd"`, `"beRightBack"`/`"brb"`, `"away"`, `"offline"`/`"appearOffline"`
pub(crate) fn parse_availability(word: &str) -> Result<Option<Presence>, String> {
    match word.trim() {
        "" | "keep" => Ok(None),
        "available" => Ok(Some(Presence::Available)),
        "busy" => Ok(Some(Presence::Busy)),
        "doNotDisturb" | "dnd" => Ok(Some(Presence::DoNotDisturb)),
        "beRightBack" | "brb" => Ok(Some(Presence::BeRightBack)),
        "away" => Ok(Some(Presence::Away)),
        "offline" | "appearOffline" => Ok(Some(Presence::Offline)),
        "automatic" | "auto" => Ok(Some(Presence::Unknown)),
        other => Err(format!("unknown availability `{other}`: available, busy, doNotDisturb, beRightBack, away, offline, automatic or keep")),
    }
}

/// Canonical command string id for a presence choice (`None` = `"keep"`, `Unknown` = `"automatic"`).
pub(crate) fn availability_id(p: Option<Presence>) -> &'static str {
    match p {
        None => "keep",
        Some(Presence::Unknown) => "automatic",
        Some(Presence::Available) => "available",
        Some(Presence::Busy) => "busy",
        Some(Presence::DoNotDisturb) => "doNotDisturb",
        Some(Presence::BeRightBack) => "beRightBack",
        Some(Presence::Away) => "away",
        Some(Presence::Offline) => "offline",
    }
}

#[cfg(test)]
mod tests {
    use chrono::{TimeZone, Utc};

    use super::{StatusExpiry, compose_message, format_until, split};
    use crate::time::{Dates, Hours, Local, Zone};

    #[test]
    fn splits_and_composes_status_emoji_cleanly() {
        assert_eq!(split("🎧 Deep focus"), (Some("🎧".into()), "Deep focus".into()));
        assert_eq!(split("🌴"), (Some("🌴".into()), String::new()));
        assert_eq!(split("In a meeting"), (None, "In a meeting".into()));
        assert_eq!(compose_message(Some("☕"), "Coffee break").as_deref(), Some("☕ Coffee break"));
        assert_eq!(compose_message(Some("☕"), "").as_deref(), Some("☕"));
        assert_eq!(compose_message(None, "Heads down").as_deref(), Some("Heads down"));
        assert_eq!(compose_message(None, "   "), None);
    }

    #[test]
    fn expiry_presets_resolve_in_local_time() {
        // Wednesday 2026-11-25 14:00 UTC -> 09:00 in -05:00.
        let now = Utc.with_ymd_and_hms(2026, 11, 25, 14, 0, 0).unwrap();
        let zone = Zone::from_offset_minutes(-300);
        assert_eq!(StatusExpiry::Never.resolve(now, zone), None);
        assert_eq!(StatusExpiry::Minutes30.resolve(now, zone), Some(Utc.with_ymd_and_hms(2026, 11, 25, 14, 30, 0).unwrap()));
        // Today ends at 23:59 local = 04:59 UTC next day.
        assert_eq!(StatusExpiry::Today.resolve(now, zone), Some(Utc.with_ymd_and_hms(2026, 11, 26, 4, 59, 0).unwrap()));
        // This week ends Friday 2026-11-27 18:00 local = 23:00 UTC.
        assert_eq!(StatusExpiry::ThisWeek.resolve(now, zone), Some(Utc.with_ymd_and_hms(2026, 11, 27, 23, 0, 0).unwrap()));
        let local = Local { zone, hours: Hours::H12, dates: Dates::MonthDay };
        let until_today = Utc.with_ymd_and_hms(2026, 11, 25, 20, 30, 0).unwrap();
        assert_eq!(format_until(until_today, now, &local).as_deref(), Some("until 3:30 PM"));
        assert_eq!(format_until(now, now, &local), None);
    }
}
