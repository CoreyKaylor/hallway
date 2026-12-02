# Design decisions

Each entry gives the date, the decision, and why. Later reviews apply these, so taste accumulates.

## 2026-11-24: first review loop (harness)

These came out of reviewing the first text renders of every persona.

1. **Selection and unread have non-colour marks.** `›` marks the open conversation; `•` marks an
   unread one; mentions show a count; messages that mention me get a `▎` gutter; the selected
   message gets `▌`. *Why:* bold and reverse video vanished in text renders. Agents and screen
   readers could not tell them apart, and colour or weight alone breaks rule 21.
2. **Channels are grouped in one sidebar section per team**, without repeating the team name.
   *Why:* flattening 120 channels into one list gave runs like "general · Data", "general ·
   Design". Teams' own structure is the clearer grouping. The quick switcher still shows the team
   next to each channel, because there it disambiguates.
3. **Direct and group chats are ordered by recent activity; channels alphabetically within a
   team.** *Why:* chats are where conversations happen now; channels are browsed by name.
4. **One rule when the "New" line falls on a day boundary** ("Today · New"). *Why:* two stacked
   rules read as noise.
5. **No rule under the conversation header.** *Why:* it stacked with the first day divider.
6. **A thread summary puts the time before the names** ("↳ 8 replies · last 02:52 · Elin, Cleo"),
   so a narrow column cuts names, not the time.
7. **Empty sections say so** ("No direct messages yet."), and an empty thread says "No replies yet".
8. **"Reply in thread" in a chat quotes the message.** Teams chats have no threads, so the reply
   is a normal chat message that quotes the original, which colleagues on the official clients see
   correctly.
9. **Opening a conversation marks it read and places the "New" line** where unread began. Esc
   marks the open conversation read, and Shift+Esc marks everything read.
10. **Times follow the person's settings**: zone, 24- or 12-hour clock, month-day or day-month dates (`time.set`, `[time]` in the settings file). "Auto" takes the system's zone and its locale's region (12-hour and month-first only where that region mostly reads them); with no region, 24-hour and month first. Day names and months stay English until translations arrive through craft-i18n.
11. **Under 70 columns the sidebar shows only while focused,** and an open thread takes the main
    area.

## 2026-11-24: first desktop review (egui)

From the first offscreen PNGs of every persona, light and dark.

12. **Lists are left-aligned, full-width rows** (sidebar, quick switcher), filled on hover and
    selection. *Why:* egui centres button text, which made the sidebar read as a column of
    buttons rather than a list.
13. **The desktop paints its own marks** (presence dots, section triangles, the caret, the quote
    indent) instead of borrowing the terminal's characters. *Why:* the bundled fonts lack them, and
    the strict test harness caught the tofu. Presence keeps a non-colour difference: a filled dot,
    a crossed ring, an empty ring.
14. **Mentions are marked by name, not by guess.** The view now lists the names a message mentions
    (`mentions`), and the body marks `@Full Name` exactly. *Why:* a capitalised-word guess
    swallowed the next word ("@Sam Rivera Can").
15. **A failed send shows only why it failed**, not "Sending…" as well.
16. **Unavailable features are one muted line at the foot of the sidebar,** with the reasons on
    hover and in `ui.inspect`. *Why:* seven full sentences pushed the conversations aside.
17. **Titles and placeholders truncate** with an ellipsis in narrow windows rather than widening the
    page.
18. **Scripts the bundled fonts lack show as boxes for now** (Arabic and Hebrew in the RTL
    persona). Using the system's fonts (craft-ui's `system_fonts`) is on the roadmap; font files
    themselves come from storytold/craft-fonts, never this repository.

## 2026-11-25: phase 3 (pictures, formatting)

19. **Pictures sit under the text, at most 360 × 280 points** on the desktop and 48 × 14 cells in
    the terminal, never scaled up. A loading picture keeps its box, so nothing jumps.
20. **Avatars sit beside the author's name,** not in a column of their own: the timeline keeps its
    width, and the presence mark stays beside a direct chat's photo, so presence never rests on the
    photo alone.
21. **Bold is a hairline underline on the desktop** while the bundled fonts have no bold face;
    links are not underlined (they show their address), so the two don't mix. In the terminal bold
    is bold.
22. **One parser for the markup** (`hallway_model::markup`): the terminal, the desktop and
    the Graph converter agree on what `*x*`, `_x_`, `~x~`, `\`x\``, fences, quotes and lists mean.

## 2026-12-01: desktop picture viewer and grouped search review

From light and dark offscreen PNGs of `picture-viewer`, `quick-switcher`, and `chat-history-search`,
with accessibility-tree checks.

23. **The quick switcher scrolls inside the viewport.** Queries matching 20+ results across groups
    pushed the modal edge-to-edge vertically; wrapping results in a bounded `ScrollArea` that
    follows keyboard selection keeps both light and dark modals comfortably framed, and clicking
    the backdrop dismisses both the switcher and conversation browser.
24. **Group tabs read as pills, separated from the keyboard hint.** Bordered pills (`People 2`,
    `Channels 17`, `Meetings 2`) with an accent border and selection fill on the active group set
    them clearly apart from the muted `· Tab jumps` hint.
25. **The picture viewer reserves header/footer chrome and caps upscaling.** Subtracting modal
    chrome from the image bounds keeps title, picture, and actions inside the viewport, capping
    upscale at 2.5× keeps small pictures sharp, the title truncates as a `Role::Heading`, and a
    right-aligned shortcut hint (`O opens · Esc closes` / `Esc closes`) sits beside the buttons.

## 2026-12-02: Inter Variable typeface and real bold weights

26. **Inter Variable (`InterVariable.ttf`, v4.1, OFL-1.1) supplies regular (400), semibold (600),
    and bold (700) weights across desktop, web, and tests** (superseding decision 21's hairline
    underline fallback). `craft-ui`'s variable-font `wght` support instantiates semibold (UI
    headings, author names, unread sidebar items, primary buttons) and bold (inline `*bold*`,
    composer bold, Markdown headings) from one embedded face, while keeping `Hack` ahead of
    `Noto Color Emoji` so UI symbols stay crisp monochrome and desktop system fonts cover other
    scripts.
