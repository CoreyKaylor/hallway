//! Showing notifications where the app runs. The engine decides what notifies and what it
//! says (`hallway_engine::notify`); a [`Notifier`] only shows it:
//!
//! - [`desktop`]: the Linux desktop's notification service over D-Bus
//!   (`org.freedesktop.Notifications`), with clicks reported back.
//! - [`browser`]: the browser's Notification API (the web build), with clicks reported back.
//! - [`terminal`]: escape sequences terminals turn into notifications (OSC 99, 777, 9), or the
//!   bell; these work over SSH too.
//!
//! macOS and Windows tie notifications to an installed app, which there isn't yet: [`native`]
//! says so rather than pretending.
//!
//! This lives here rather than in craft-libs on purpose (a departure from AGENTS.md rule 9 the
//! project made; see docs/notifications.md).
#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

#[cfg(target_arch = "wasm32")]
pub mod browser;
#[cfg(all(unix, not(target_os = "macos"), not(target_arch = "wasm32")))]
pub mod desktop;
pub mod terminal;

/// Unread state shown on the desktop app icon (window icon, Linux launcher badge, macOS Dock badge).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum IconBadge {
    /// No unread activity: plain app icon.
    #[default]
    None,
    /// Unread messages in non-muted channels or group chats, with no direct messages or @mentions.
    Dot,
    /// Unread direct messages and/or @mentions: shows this count (capped visually at `99+`).
    Count(usize),
}

impl IconBadge {
    /// Build an [`IconBadge`] from the engine's `badge` count (DMs + @mentions) and `has_unread` flag.
    #[must_use]
    pub fn from_counts(badge: usize, has_unread: bool) -> Self {
        if badge > 0 {
            Self::Count(badge)
        } else if has_unread {
            Self::Dot
        } else {
            Self::None
        }
    }

    /// Short text label for badges that carry a count (`"1"`..`"99"`, `"99+"`), or `None` for dot/none.
    #[must_use]
    pub fn count_label(self) -> Option<String> {
        match self {
            Self::Count(n) if n > 99 => Some("99+".to_string()),
            Self::Count(n) if n > 0 => Some(n.to_string()),
            _ => None,
        }
    }
}

/// One notification. A later one with the same `key` (the conversation) replaces it where the
/// platform can.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Note {
    pub key: String,
    pub title: String,
    pub body: String,
    pub sound: bool,
    /// Optional primary action button label (e.g. `"Join"` on call alerts).
    pub action_label: Option<String>,
    /// Optional URL to open directly when the user invokes the action button.
    pub action_url: Option<String>,
}

/// What the person clicked on a notification.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Click {
    /// Open this conversation (`Note::key`).
    Conversation(String),
    /// Open this call/meeting URL directly from the notification's action button.
    OpenUrl(String),
}

/// Somewhere notifications show.
pub trait Notifier {
    /// What shows them, for the person: "desktop notifications", "terminal (kitty)".
    fn name(&self) -> String;

    /// Show `note`.
    ///
    /// # Errors
    /// Why it couldn't be shown (the service went away, permission was withdrawn).
    fn show(&mut self, note: &Note) -> Result<(), String>;

    /// The person pressed a key or clicked in the app (the browser asks for permission only then).
    fn on_input(&mut self) {}

    /// Keys of the notifications the person clicked since the last call, oldest first.
    fn clicked(&mut self) -> Vec<String> {
        Vec::new()
    }

    /// Rich clicks (including direct action buttons like `"Join"`), oldest first.
    /// Default implementation wraps [`Notifier::clicked`] as conversation opens.
    fn clicked_actions(&mut self) -> Vec<Click> {
        self.clicked().into_iter().map(Click::Conversation).collect()
    }
}

/// The platform's own notifications: the desktop's notification service on Linux.
///
/// # Errors
/// Why there are none here: no notification service (no desktop session), or macOS and Windows,
/// which show notifications only for an installed app.
#[cfg(not(target_arch = "wasm32"))]
pub fn native() -> Result<Box<dyn Notifier>, String> {
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        desktop::Desktop::connect().map(|d| Box::new(d) as Box<dyn Notifier>)
    }
    #[cfg(not(all(unix, not(target_os = "macos"))))]
    {
        Err("desktop notifications on macOS and Windows need the installed app, which isn't available yet".into())
    }
}

/// Text safe to put inside an escape sequence or a notification: control characters (which
/// could end the sequence or start another) become spaces.
pub fn printable(text: &str) -> String {
    text.chars().map(|c| if c.is_control() { ' ' } else { c }).collect()
}

#[cfg(test)]
mod tests {
    use super::IconBadge;

    #[test]
    fn icon_badge_distinguishes_counts_dots_and_overflow() {
        assert_eq!(IconBadge::from_counts(0, false), IconBadge::None);
        assert_eq!(IconBadge::from_counts(0, true), IconBadge::Dot);
        assert_eq!(IconBadge::from_counts(3, true), IconBadge::Count(3));
        assert_eq!(IconBadge::from_counts(3, false), IconBadge::Count(3));

        assert_eq!(IconBadge::None.count_label(), None);
        assert_eq!(IconBadge::Dot.count_label(), None);
        assert_eq!(IconBadge::Count(0).count_label(), None);
        assert_eq!(IconBadge::Count(1).count_label().as_deref(), Some("1"));
        assert_eq!(IconBadge::Count(99).count_label().as_deref(), Some("99"));
        assert_eq!(IconBadge::Count(100).count_label().as_deref(), Some("99+"));
    }
}
