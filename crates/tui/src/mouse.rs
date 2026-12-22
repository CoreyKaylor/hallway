//! The mouse, as on the desktop: the wheel scrolls what is under the pointer without changing
//! what is selected, and a click does what clicking the same thing does there. Drawing records
//! where things went ([`Hits`]); [`mouse`] runs the command a click lands on, through the same
//! commands the keyboard and agents use.

use std::cell::RefCell;

use hallway_automation::Host;
use ratatui::layout::Rect;
use serde_json::{Value, json};

/// Lines the wheel moves per notch.
const WHEEL: usize = 3;

/// What a spot on screen does when clicked or scrolled.
#[derive(Clone, Debug, PartialEq)]
pub enum Target {
    /// Run a command.
    Run { command: String, params: Value },
    /// A pane the wheel scrolls.
    Scrolls(Pane),
    /// Covered by something drawn over it (a list over the screen): nothing happens.
    Nothing,
    /// Run a command on a right-click (open a picture's file where it is kept).
    Context { command: String, params: Value },
    /// Jump the timeline viewport back to its newest messages.
    JumpBottom,
}

/// The scrolling panes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pane {
    Sidebar,
    Timeline,
    Thread,
    /// A list over the screen (the browser, the quick switcher, search): the wheel moves its
    /// cursor with this command, as the list shows a window around the cursor.
    List(&'static str),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Hit {
    pub area: Rect,
    pub target: Target,
}

/// A visible hyperlink span drawn in the terminal, emitted via OSC 8 after each frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hyperlink {
    pub x: u16,
    pub y: u16,
    pub width: u16,
    pub url: String,
}

/// How far each pane is scrolled. The sidebar counts lines from its top; the timeline and thread
/// count lines up from their newest. The wheel sets them; when the selection moves (keyboard,
/// agents) a pane brings it into view again, as the desktop does.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Scroll {
    /// `None` before the first frame.
    pub sidebar: Option<usize>,
    pub timeline: usize,
    pub thread: usize,
    /// New messages that arrived while scrolled up away from the bottom of the timeline.
    pub unseen_below: usize,
    /// Which panes bring their selection into view in the next frame.
    pub follow: Follow,
    /// What was selected in the last frame: the sidebar's conversation, the open conversation,
    /// its selected message, the thread and its selected message.
    last: Option<[Option<String>; 5]>,
    /// Last frame's open conversation's newest message id and total rendered line count, so
    /// incoming messages keep the viewport anchored when scrolled up.
    last_timeline: Option<(String, String, usize)>,
    /// Pointer cell position (`(x, y)`) when the mouse moved over the terminal.
    pub hover: Option<(u16, u16)>,
    /// Message currently under the pointer (for showing hover action buttons without selecting).
    pub hovered_message: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Follow {
    pub sidebar: bool,
    pub timeline: bool,
    pub thread: bool,
}

impl Default for Follow {
    fn default() -> Self {
        Self { sidebar: true, timeline: true, thread: true }
    }
}

impl Scroll {
    /// Take the scroll as last drawn, and note which panes' selection moved since (they bring
    /// it into view next). Another conversation or thread starts at its newest.
    pub fn drawn(&mut self, view: &hallway_engine::View, room: &Room) {
        use hallway_engine::TimelineRow;
        let selected = |rows: &[TimelineRow]| {
            rows.iter().find_map(|r| match r {
                TimelineRow::Message(m) if m.selected => Some(m.id.to_string()),
                _ => None,
            })
        };
        let now = [
            view.sidebar.sections.iter().flat_map(|s| &s.rows).find(|r| r.selected).map(|r| r.conversation.to_string()),
            view.timeline.as_ref().map(|t| t.conversation.to_string()),
            view.timeline.as_ref().and_then(|t| selected(&t.rows)),
            view.thread.as_ref().map(|t| t.root.id.to_string()),
            view.thread.as_ref().and_then(|t| selected(&t.replies)),
        ];
        self.sidebar = Some(room.sidebar.0);
        self.timeline = room.timeline.0;
        self.thread = room.thread.0;
        let newest = view.timeline.as_ref().and_then(|t| {
            t.rows
                .iter()
                .rev()
                .find_map(|r| if let TimelineRow::Message(m) = r { Some(m.id.to_string()) } else { None })
                .map(|id| (t.conversation.to_string(), id))
        });
        if let Some((conv, newest_id)) = newest {
            let prev = self.last_timeline.replace((conv.clone(), newest_id.clone(), room.timeline_total));
            if let Some((prev_conv, prev_id, prev_total)) = prev
                && prev_conv == conv
                && prev_id != newest_id
                && self.timeline > 0
            {
                let added_lines = room.timeline_total.saturating_sub(prev_total);
                self.timeline = (self.timeline + added_lines).min(room.timeline.1);
                let added_msgs = view.timeline.as_ref().map_or(1, |t| {
                    t.rows
                        .iter()
                        .rev()
                        .filter_map(|r| if let TimelineRow::Message(m) = r { Some(m.id.as_str()) } else { None })
                        .take_while(|id| *id != prev_id)
                        .count()
                        .max(1)
                });
                self.unseen_below += added_msgs;
            }
        } else {
            self.last_timeline = None;
            self.unseen_below = 0;
        }
        if self.timeline == 0 {
            self.unseen_below = 0;
        }
        let Some(last) = self.last.replace(now.clone()) else { return };
        if last[1] != now[1] {
            self.timeline = 0;
            self.unseen_below = 0;
        }
        if last[3] != now[3] {
            self.thread = 0;
        }
        self.follow = Follow { sidebar: last[0] != now[0], timeline: last[1..3] != now[1..3], thread: last[3..5] != now[3..5] };
    }

    /// Update the hovered pointer cell and hovered message from the last drawn frame.
    /// Returns `true` when the hover state visibly changed and a redraw is warranted.
    pub fn set_hover(&mut self, drawn: &Hits, pos: Option<(u16, u16)>) -> bool {
        let prev_region = self.hover.and_then(|(x, y)| drawn.hover_region(x, y));
        let next_region = pos.and_then(|(x, y)| drawn.hover_region(x, y));
        let next_msg = pos.and_then(|(x, y)| drawn.message_at(x, y));
        let changed = prev_region != next_region || self.hovered_message != next_msg;
        self.hover = pos;
        self.hovered_message = next_msg;
        changed
    }
}

/// How far each pane can scroll, as last drawn: (where it is, the most it can go), in lines.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Room {
    pub sidebar: (usize, usize),
    pub timeline: (usize, usize),
    pub timeline_total: usize,
    pub thread: (usize, usize),
}

/// What drawing records for the mouse, and the scroll it draws at.
#[derive(Debug, Default)]
pub struct Hits {
    pub scroll: Scroll,
    pub hits: RefCell<Vec<Hit>>,
    pub room: RefCell<Room>,
    /// Visible hyperlink cells recorded during drawing, for OSC 8 output.
    pub hyperlinks: RefCell<Vec<Hyperlink>>,
    /// Visible message bounding boxes `(rect, message_id)` for pointer hover actions.
    pub message_rows: RefCell<Vec<(Rect, String)>>,
}

impl Hits {
    pub fn new(scroll: Scroll) -> Self {
        Self { scroll, ..Self::default() }
    }

    pub(crate) fn run(&self, area: Rect, command: &str, params: Value) {
        if area.width > 0 && area.height > 0 {
            if command == "link.open"
                && area.height == 1
                && let Some(url) = params.get("url").and_then(Value::as_str)
                && (url.starts_with("https://") || url.starts_with("http://"))
                && !url.chars().any(char::is_control)
            {
                self.hyperlinks.borrow_mut().push(Hyperlink { x: area.x, y: area.y, width: area.width, url: url.to_string() });
            }
            self.hits.borrow_mut().push(Hit { area, target: Target::Run { command: command.into(), params } });
        }
    }

    /// A right-click on `area` runs `command`.
    pub(crate) fn context(&self, area: Rect, command: &str, params: Value) {
        if area.width > 0 && area.height > 0 {
            self.hits.borrow_mut().push(Hit { area, target: Target::Context { command: command.into(), params } });
        }
    }

    /// Record a message's rendered screen rows for hover action buttons.
    pub(crate) fn message_row(&self, area: Rect, id: String) {
        if area.width > 0 && area.height > 0 {
            self.message_rows.borrow_mut().push((area, id));
        }
    }

    /// What is under `area` (drawn over it) takes no clicks.
    pub(crate) fn cover(&self, area: Rect) {
        self.hits.borrow_mut().push(Hit { area, target: Target::Nothing });
        let overlaps = |r: &Rect| {
            r.x < area.x.saturating_add(area.width)
                && area.x < r.x.saturating_add(r.width)
                && r.y < area.y.saturating_add(area.height)
                && area.y < r.y.saturating_add(r.height)
        };
        self.hyperlinks.borrow_mut().retain(|h| !overlaps(&Rect { x: h.x, y: h.y, width: h.width, height: 1 }));
        self.message_rows.borrow_mut().retain(|(r, _)| !overlaps(r));
    }

    pub(crate) fn scrolls(&self, area: Rect, pane: Pane) {
        self.hits.borrow_mut().push(Hit { area, target: Target::Scrolls(pane) });
    }

    pub(crate) fn jump_bottom(&self, area: Rect) {
        if area.width > 0 && area.height > 0 {
            self.hits.borrow_mut().push(Hit { area, target: Target::JumpBottom });
        }
    }

    fn hover_region(&self, x: u16, y: u16) -> Option<Rect> {
        let inside = |r: &Rect| x >= r.x && x < r.x.saturating_add(r.width) && y >= r.y && y < r.y.saturating_add(r.height);
        self.hits
            .borrow()
            .iter()
            .rev()
            .filter(|h| inside(&h.area))
            .find(|h| matches!(h.target, Target::Run { .. } | Target::JumpBottom | Target::Nothing))
            .and_then(|h| (!matches!(h.target, Target::Nothing)).then_some(h.area))
    }

    fn message_at(&self, x: u16, y: u16) -> Option<String> {
        let inside = |r: &Rect| x >= r.x && x < r.x.saturating_add(r.width) && y >= r.y && y < r.y.saturating_add(r.height);
        if matches!(self.at(x, y, Gesture::Click), Some(Target::Nothing)) {
            return None;
        }
        self.message_rows.borrow().iter().rev().find(|(r, _)| inside(r)).map(|(_, id)| id.clone())
    }

    /// What `gesture` meets at a cell: the last thing drawn there that takes it (what is drawn
    /// over the rest comes last, and covers it).
    pub fn at(&self, x: u16, y: u16, gesture: Gesture) -> Option<Target> {
        let inside = |r: &Rect| x >= r.x && x < r.x.saturating_add(r.width) && y >= r.y && y < r.y.saturating_add(r.height);
        let takes = |t: &Target| match gesture {
            Gesture::Click => matches!(t, Target::Run { .. } | Target::JumpBottom | Target::Nothing),
            Gesture::RightClick => matches!(t, Target::Context { .. } | Target::Run { .. } | Target::Nothing),
            Gesture::WheelUp | Gesture::WheelDown => matches!(t, Target::Scrolls(_)),
        };
        self.hits.borrow().iter().rev().filter(|h| inside(&h.area)).find(|h| takes(&h.target)).map(|h| h.target.clone())
    }
}

/// What the mouse did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Gesture {
    Click,
    /// The secondary button: what the desktop's context click does.
    RightClick,
    WheelUp,
    WheelDown,
}

/// Act on a gesture at a cell, given what the last frame drew there. A click runs its command;
/// the wheel scrolls the pane under the pointer (reaching the top of the messages loads older
/// ones, as on the desktop) or moves the cursor of a list over the screen.
///
/// # Errors
/// The command's refusal, for the notice line.
pub fn mouse(host: &mut Host, drawn: &Hits, scroll: &mut Scroll, gesture: Gesture, x: u16, y: u16) -> Result<(), String> {
    match gesture {
        Gesture::Click => {
            // Over a list on top, a click outside its rows does nothing (as a modal window).
            match drawn.at(x, y, gesture) {
                Some(Target::Run { command, params }) => host.execute(&command, &params).map(|_| ()),
                Some(Target::JumpBottom) => {
                    scroll.timeline = 0;
                    scroll.unseen_below = 0;
                    Ok(())
                }
                _ => Ok(()),
            }
        }
        Gesture::RightClick => match drawn.at(x, y, gesture) {
            Some(Target::Context { command, params }) => host.execute(&command, &params).map(|_| ()),
            _ => Ok(()),
        },
        Gesture::WheelUp | Gesture::WheelDown => {
            let up = gesture == Gesture::WheelUp;
            let Some(Target::Scrolls(pane)) = drawn.at(x, y, gesture) else { return Ok(()) };
            let room = *drawn.room.borrow();
            let step = |(now, most): (usize, usize)| if up { (now + WHEEL).min(most) } else { now.saturating_sub(WHEEL) };
            match pane {
                Pane::Sidebar => {
                    let (top, most) = room.sidebar;
                    scroll.sidebar = Some(if up { top.saturating_sub(WHEEL) } else { (top + WHEEL).min(most) });
                    scroll.follow.sidebar = false;
                }
                Pane::Timeline => {
                    let next = step(room.timeline);
                    scroll.timeline = next;
                    scroll.follow.timeline = false;
                    let at_top = up && next >= room.timeline.1;
                    let view = host.session.view_arc();
                    if at_top && view.timeline.as_ref().is_some_and(|t| t.more && !t.loading_older) {
                        host.execute("timeline.loadOlder", &json!({}))?;
                    }
                }
                Pane::Thread => {
                    scroll.thread = step(room.thread);
                    scroll.follow.thread = false;
                }
                Pane::List(command) => {
                    host.execute(command, &json!({"delta": if up { -1 } else { 1 }}))?;
                }
            }
            Ok(())
        }
    }
}
