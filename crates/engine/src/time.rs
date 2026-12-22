//! Times as the person reads them, in their time zone, clock and date order. All calendar work
//! goes through chrono and chrono-tz (AGENTS.md rule 12).

use std::str::FromStr;

use chrono::{DateTime, Datelike, FixedOffset, NaiveDate, NaiveDateTime, Offset, TimeZone, Utc};
use serde::{Deserialize, Serialize};

/// A time zone: an IANA zone (`Europe/Berlin`), which follows daylight saving, or a fixed
/// offset where no zone is known.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Zone {
    Named(chrono_tz::Tz),
    Fixed(FixedOffset),
}

impl Default for Zone {
    fn default() -> Self {
        Zone::Fixed(Utc.fix())
    }
}

impl Zone {
    /// An IANA name (`Europe/Berlin`, `UTC`) or a strict offset (`+02:00`, `-0530`).
    pub fn parse(text: &str) -> Option<Zone> {
        let text = text.trim();
        if let Ok(tz) = chrono_tz::Tz::from_str(text) {
            return Some(Zone::Named(tz));
        }
        let (sign, rest) = match text.as_bytes().first().copied() {
            Some(b'+') => (1i32, &text[1..]),
            Some(b'-') => (-1i32, &text[1..]),
            _ => return None,
        };
        let (hh, mm) = match rest.as_bytes() {
            [h1, h2, b':', m1, m2] if [h1, h2, m1, m2].iter().all(|b| b.is_ascii_digit()) => (&rest[..2], &rest[3..5]),
            [h1, h2, m1, m2] if [h1, h2, m1, m2].iter().all(|b| b.is_ascii_digit()) => (&rest[..2], &rest[2..4]),
            _ => return None,
        };
        let hours: i32 = hh.parse().ok()?;
        let minutes: i32 = mm.parse().ok()?;
        if minutes >= 60 || hours * 60 + minutes > 14 * 60 {
            return None;
        }
        let secs = sign * (hours * 60 + minutes) * 60;
        FixedOffset::east_opt(secs).map(Zone::Fixed)
    }

    /// A zone from minutes east of UTC.
    pub fn from_offset_minutes(minutes: i32) -> Zone {
        FixedOffset::east_opt(minutes.clamp(-14 * 60, 14 * 60).saturating_mul(60)).map_or_else(Zone::default, Zone::Fixed)
    }

    /// The name: `Europe/Berlin`, or `+02:00`.
    pub fn name(&self) -> String {
        match self {
            Zone::Named(tz) => tz.name().to_string(),
            Zone::Fixed(o) => o.to_string(),
        }
    }

    /// Wall-clock time here at `t`.
    pub fn local(&self, t: DateTime<Utc>) -> NaiveDateTime {
        match self {
            Zone::Named(tz) => t.with_timezone(tz).naive_local(),
            Zone::Fixed(o) => t.with_timezone(o).naive_local(),
        }
    }

    pub fn date(&self, t: DateTime<Utc>) -> NaiveDate {
        self.local(t).date()
    }

    /// The instant a wall-clock time here names. In a daylight-saving gap there is none; in the
    /// repeated hour, the earlier.
    pub fn to_utc(&self, local: NaiveDateTime) -> Option<DateTime<Utc>> {
        match self {
            Zone::Named(tz) => tz.from_local_datetime(&local).earliest().map(|t| t.with_timezone(&Utc)),
            Zone::Fixed(o) => o.from_local_datetime(&local).earliest().map(|t| t.with_timezone(&Utc)),
        }
    }

    /// Resolve a wall-clock time to UTC, stepping forward past a spring-forward DST gap to the
    /// first valid local minute if needed. In a fall-back overlap, prefers the first instant still
    /// strictly after `after` (when `after` is given), else the earlier pass.
    pub fn resolve_local(&self, local: NaiveDateTime, after: Option<DateTime<Utc>>) -> Option<DateTime<Utc>> {
        let pick = |res: chrono::LocalResult<DateTime<Utc>>| -> Option<DateTime<Utc>> {
            match res {
                chrono::LocalResult::Single(t) => Some(t),
                chrono::LocalResult::Ambiguous(early, late) => {
                    if let Some(a) = after
                        && early <= a
                        && late > a
                    {
                        Some(late)
                    } else {
                        Some(early)
                    }
                }
                chrono::LocalResult::None => None,
            }
        };
        let eval = |dt: NaiveDateTime| -> Option<DateTime<Utc>> {
            match self {
                Zone::Named(tz) => pick(tz.from_local_datetime(&dt).map(|t| t.with_timezone(&Utc))),
                Zone::Fixed(o) => pick(o.from_local_datetime(&dt).map(|t| t.with_timezone(&Utc))),
            }
        };
        if let Some(t) = eval(local) {
            return Some(t);
        }
        // Spring-forward gap: step forward in 1-minute increments up to 3 hours to land at the
        // first valid local instant after the transition.
        for mins in 1..=180 {
            if let Some(shifted) = local.checked_add_signed(chrono::Duration::minutes(mins))
                && let Some(t) = eval(shifted)
            {
                return Some(t);
            }
        }
        None
    }
}

/// 24-hour (`15:04`) or 12-hour (`3:04 PM`) times.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Hours {
    #[default]
    #[serde(rename = "24h")]
    H24,
    #[serde(rename = "12h")]
    H12,
}

/// `November 3` or `3 November`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Dates {
    #[default]
    MonthDay,
    DayMonth,
}

/// How times read: the zone, the clock and the date order.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Local {
    pub zone: Zone,
    pub hours: Hours,
    pub dates: Dates,
}

/// What the person chose; `None` follows the system ("auto").
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TimeChoices {
    /// An IANA name or an offset (`Zone::parse`).
    pub zone: Option<String>,
    pub hours: Option<Hours>,
    pub dates: Option<Dates>,
}

impl TimeChoices {
    /// The choices over what the system gives.
    pub fn resolve(&self, system: &Local) -> Local {
        Local {
            zone: self.zone.as_deref().and_then(Zone::parse).unwrap_or(system.zone),
            hours: self.hours.unwrap_or(system.hours),
            dates: self.dates.unwrap_or(system.dates),
        }
    }
}

/// Regions whose people mostly read a 12-hour clock, and those that write the month first. What
/// "auto" means for a locale; the person can choose either way.
const TWELVE_HOUR: &[&str] = &["US", "CA", "AU", "NZ", "PH", "IN", "PK", "BD", "EG", "SA", "JO", "MY"];
const MONTH_FIRST: &[&str] = &["US", "PH", "FM", "MH", "PW"];

impl Local {
    /// The clock and date order a locale's region uses (`en-US`, `en_GB.UTF-8`, `de`), in `zone`.
    /// A locale without a region keeps the defaults (24-hour, month first).
    pub fn for_locale(locale: &str, zone: Zone) -> Local {
        let tag = locale.split(['.', '@']).next().unwrap_or_default();
        let region = tag.split(['-', '_']).skip(1).find(|p| p.len() == 2 && p.chars().all(|c| c.is_ascii_alphabetic())).map(str::to_ascii_uppercase);
        let Some(region) = region else { return Local { zone, ..Local::default() } };
        Local {
            zone,
            hours: if TWELVE_HOUR.contains(&region.as_str()) { Hours::H12 } else { Hours::H24 },
            dates: if MONTH_FIRST.contains(&region.as_str()) { Dates::MonthDay } else { Dates::DayMonth },
        }
    }

    /// The time a message was sent: `15:04` or `3:04 PM`.
    pub(crate) fn clock(&self, t: DateTime<Utc>) -> String {
        let l = self.zone.local(t);
        match self.hours {
            Hours::H24 => l.format("%H:%M").to_string(),
            Hours::H12 => l.format("%-I:%M %p").to_string(),
        }
    }

    /// Full date and time for tooltips: `Saturday, November 28, 2026 at 3:04 PM` or
    /// `Saturday, 28 November 2026 at 15:04`.
    pub(crate) fn full(&self, t: DateTime<Utc>) -> String {
        let l = self.zone.local(t);
        let date = match self.dates {
            Dates::MonthDay => l.format("%A, %B %-d, %Y").to_string(),
            Dates::DayMonth => l.format("%A, %-d %B %Y").to_string(),
        };
        format!("{date} at {}", self.clock(t))
    }

    pub(crate) fn date(&self, t: DateTime<Utc>) -> NaiveDate {
        self.zone.date(t)
    }

    /// The divider above a day's messages: "Today", "Yesterday", "Monday, November 23",
    /// "November 3", "November 3, 2025" (or "Monday 23 November", "3 November 2025").
    pub(crate) fn day(&self, d: NaiveDate, today: NaiveDate) -> String {
        let days = (today - d).num_days();
        let f = |month_day: &str, day_month: &str| d.format(if self.dates == Dates::MonthDay { month_day } else { day_month }).to_string();
        match days {
            0 => "Today".into(),
            1 => "Yesterday".into(),
            -1 => "Tomorrow".into(),
            2..=6 => f("%A, %B %-d", "%A %-d %B"),
            _ if d.year() == today.year() => f("%B %-d", "%-d %B"),
            _ => f("%B %-d, %Y", "%-d %B %Y"),
        }
    }

    /// When a thread last had a reply or a meeting is scheduled: the time today, "Yesterday",
    /// "Tomorrow", or "Nov 3" / "3 Nov".
    pub(crate) fn short(&self, t: DateTime<Utc>, now: DateTime<Utc>) -> String {
        let (d, today) = (self.date(t), self.date(now));
        match (today - d).num_days() {
            0 => self.clock(t),
            1 => "Yesterday".into(),
            -1 => "Tomorrow".into(),
            _ => d.format(if self.dates == Dates::MonthDay { "%b %-d" } else { "%-d %b" }).to_string(),
        }
    }
}

/// A time of day as people type it: `15:30`, `9:00`, `3:30pm`, `3pm`, `3:30 PM`.
pub(crate) fn parse_time_of_day(text: &str) -> Option<chrono::NaiveTime> {
    let t = text.trim().to_ascii_lowercase().replace(' ', "");
    for f in ["%H:%M", "%I:%M%p", "%I%p"] {
        if let Ok(time) = chrono::NaiveTime::parse_from_str(&t, f) {
            return Some(time);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use chrono::{NaiveDate, TimeZone, Utc};

    use super::{Dates, Hours, Local, Zone};

    #[test]
    fn days_read_naturally() {
        let today = NaiveDate::from_ymd_opt(2026, 11, 24).unwrap();
        let back = |n| today - chrono::Duration::days(n);
        let l = Local::default();
        assert_eq!(l.day(today, today), "Today");
        assert_eq!(l.day(back(1), today), "Yesterday");
        assert!(l.day(back(3), today).starts_with("Saturday"));
        assert!(!l.day(back(40), today).contains("2026"));
        assert!(l.day(back(400), today).contains("2025"));
        let now = Utc.with_ymd_and_hms(2026, 11, 24, 15, 0, 0).unwrap();
        assert_eq!(l.short(now + chrono::Duration::days(1), now), "Tomorrow");
        assert_eq!(l.short(now - chrono::Duration::days(1), now), "Yesterday");
    }

    #[test]
    fn a_named_zone_follows_daylight_saving_where_an_offset_cannot() {
        let berlin = Zone::parse("Europe/Berlin").unwrap();
        let summer = Utc.with_ymd_and_hms(2026, 7, 1, 12, 0, 0).unwrap();
        let winter = Utc.with_ymd_and_hms(2026, 1, 1, 12, 0, 0).unwrap();
        let l = Local { zone: berlin, ..Local::default() };
        assert_ne!(l.clock(summer), l.clock(winter), "the same UTC hour reads an hour apart");
        let fixed = Local { zone: Zone::parse("+01:00").unwrap(), ..Local::default() };
        assert_eq!(fixed.clock(summer), fixed.clock(winter));
    }

    #[test]
    fn a_locales_region_picks_the_clock_and_date_order() {
        let us = Local::for_locale("en_US.UTF-8", Zone::default());
        let gb = Local::for_locale("en-GB", Zone::default());
        assert_eq!((us.hours, us.dates), (Hours::H12, Dates::MonthDay));
        assert_eq!((gb.hours, gb.dates), (Hours::H24, Dates::DayMonth));
        let t = Utc.with_ymd_and_hms(2026, 11, 3, 15, 4, 0).unwrap();
        assert!(us.clock(t).ends_with("PM") && !gb.clock(t).contains('M'));
        let d = NaiveDate::from_ymd_opt(2026, 11, 3).unwrap();
        let today = NaiveDate::from_ymd_opt(2026, 12, 20).unwrap();
        assert!(gb.day(d, today).starts_with('3') && us.day(d, today).starts_with("November"));
    }

    #[test]
    fn zone_parse_rejects_malformed_offsets_and_dst_transitions_resolve_cleanly() {
        for bad in ["+01:60", "+0199", "+15:00", "+01abc00", "++01:00", "+1:00", "-24:00", "+14:30"] {
            assert!(Zone::parse(bad).is_none(), "{bad} must be rejected");
        }
        for good in ["+02:00", "-0530", "+00:00", "+14:00", "-1400"] {
            assert!(Zone::parse(good).is_some(), "{good} should parse");
        }

        let ny = Zone::parse("America/New_York").unwrap();
        // Spring-forward gap: 2026-03-08 02:30 local does not exist -> steps forward to 03:00 EDT (07:00Z).
        let gap = NaiveDate::from_ymd_opt(2026, 3, 8).unwrap().and_hms_opt(2, 30, 0).unwrap();
        let resolved_gap = ny.resolve_local(gap, None).expect("gap resolves to first valid instant");
        assert_eq!(ny.local(resolved_gap).time(), chrono::NaiveTime::from_hms_opt(3, 0, 0).unwrap());

        // Fall-back overlap: 2026-11-01 01:30 happens twice (05:30Z EDT and 06:30Z EST).
        // When `after` is 05:45Z (already past first 01:30), resolve_local picks the upcoming 06:30Z pass.
        let overlap = NaiveDate::from_ymd_opt(2026, 11, 1).unwrap().and_hms_opt(1, 30, 0).unwrap();
        let after = Utc.with_ymd_and_hms(2026, 11, 1, 5, 45, 0).unwrap();
        let resolved_overlap = ny.resolve_local(overlap, Some(after)).expect("overlap resolves");
        assert_eq!(resolved_overlap, Utc.with_ymd_and_hms(2026, 11, 1, 6, 30, 0).unwrap());

        let today = NaiveDate::from_ymd_opt(2026, 11, 24).unwrap();
        assert_eq!(Local::default().day(today + chrono::Duration::days(1), today), "Tomorrow");
    }
}
