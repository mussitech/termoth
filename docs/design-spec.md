# Termoth UI Design Specification

This document is the canonical visual and interaction specification for Termoth. Its numerical tokens and color values are mirrored in code inside `crates/termoth-theme`.

## 1. Visual Principles

- **Four tonal planes:** Depth is communicated through four distinct dark surfaces (`noite` -> `carvao` -> `grafite` -> crisp `linha` hairlines and `papel` focus text) rather than heavy drop shadows or muddied gradients.
- **Subtle top-rim specular:** Elevated controls, pills, popovers, and modal sheets carry a restrained `inset 0 1px 0` top-edge specular highlight to separate planes cleanly without glare.
- **Opaque overlays with shadow gutter:** Menus, command palettes, popovers, and approval sheets use 100% opaque `grafite` (`#26282a`) surfaces framed by a `1px` `linha` border and an ambient shadow gutter. **Never use glassmorphism or backdrop blur** on overlays; opaque fills guarantee contrast over dense colored terminal output and avoid compositor blur cost.
- **Zero Cumulative Layout Shift (CLS):** Hover-revealed row actions always reserve their fixed width in the layout and transition strictly via `opacity: 0` -> `opacity: 1`. All live numeric readouts (durations, byte counts, line/column indices, exit codes) use `tabular-nums`.
- **Keyboard-first ergonomics:** Every workflow is navigable without a pointer, with clear visible focus rings (`asa` / `luz`) and consistent shortcut notation.

## 2. Official Dark Palette (12 Tokens)

| Token | Hex | Role |
| --- | --- | --- |
| `noite` | `#121315` | Deepest terminal canvas and root backdrop |
| `carvao` | `#1c1d1f` | Primary window chrome: titlebar, sidebar, status footer |
| `grafite` | `#26282a` | Elevated opaque surfaces: menus, popovers, active pills, command palette |
| `linha` | `#3a3d3e` | `1px` structural hairlines, split dividers, idle cursor on chrome bars, subtle borders |
| `apagado` | `#8b918a` | Muted secondary metadata, timestamps, inactive icons and hints |
| `texto` | `#c9cec5` | Primary UI copy and default terminal foreground |
| `papel` | `#f2f5ef` | High-emphasis headings, active tab labels, focused foreground |
| `dobra` | `#4a7a40` | Deep organic green for subtle active fills and pressed accent bases |
| `asa` | `#73af62` | Primary brand accent, focus highlights, active rail indicators |
| `luz` | `#8fcf7d` | Bright green for `Working` state, active execution, and success |
| `cursor` | `#d9b36a` | Warm gold for `NeedsYou` state, input attention, and prompt emphasis |
| `erro` | `#e0736b` | Muted coral red for `Stuck` state, errors, and destructive warnings |

## 3. Cursor & Pane Attention States

Every terminal pane and sidebar session indicator reports one of four mutually exclusive attention states:

| State | Token | Hex | Blinking | Meaning |
| --- | --- | --- | --- | --- |
| `Working` | `luz` | `#8fcf7d` | Steady (no blink) | Active process or agent currently executing |
| `NeedsYou` | `cursor` | `#d9b36a` | Blinks (steady under reduced motion) | Interactive prompt, pending approval, or user input required |
| `Idle` | `linha`; sidebar: `papel` at 14% over the surface | `#3a3d3e` on chrome bars | Steady (no blink) | Shell resting at prompt with no pending action |
| `Stuck` | `erro` | `#e0736b` | Steady (no blink) | Failed command, blocked process, or error needing recovery |

## 4. Typography

- **UI Sans:** **Figtree** (SIL OFL 1.1) — window tabs, sidebar items, menus, buttons, dialogs, and prose.
- **Terminal & Technical Mono:** **JetBrains Mono** (SIL OFL 1.1) — terminal grid, keycap shortcuts, command previews, SHA-256 hashes, paths, and numeric telemetry.

| Style | Family | Size | Line Height | Weight | Tabular Nums |
| --- | --- | --- | --- | --- | --- |
| `caption` | Figtree | `11px` | `15px` | 500 | No |
| `footer` | Figtree | `12px` | `16px` | 400 | Yes |
| `ui_body` | Figtree | `13px` | `18px` | 400 | No |
| `ui_label` | Figtree | `13px` | `18px` | 500 | No |
| `dialog_title` | Figtree | `16px` | `22px` | 600 | No |
| `terminal_default` | JetBrains Mono | `14px` | `20px` | 400 | Yes |
| `mono_shortcut` | JetBrains Mono | `11px` | `14px` | 500 | Yes |
| `mono_metric` | JetBrains Mono | `12px` | `16px` | 500 | Yes |

`terminal_default` is the default of the terminal grid. The person can pick its family and size (section 16); the app's own text never follows. The line height keeps the `20 / 14` ratio, rounded to a whole pixel, and the cell width is the font's advance. Every cell is drawn at its column, as the terminal engine counts it: a line of text is shaped once, and where a glyph does not land on its column (a fallback font, a bold or italic face with another advance, a wide character) it is moved there together with the text after it. A move never starts inside a cell. A line with right-to-left text is left as shaped, in reading order. A daemon that does not say where the cells are has each run of one style shaped whole.

## 5. Chrome Geometry & Radii

| Region / Property | Value | Notes |
| --- | --- | --- |
| Window Command Header | `40px` height | Single-row header combining macOS fullscreen-aware traffic-light gutter, sidebar toggle (+ hidden-sidebar session breadcrumb), centered recessed Command/Search pill (`⌘K`), and minimalist right tool dock; session tabs live exclusively in the Sidebar. In the breadcrumb the tab title truncates before the workspace name |
| Collapsible sidebar | `244px` default width, resizable | Exclusive home for borderless workspace accordion sections (`30px` single-row header with a fixed `+` and hover `× ⋮`) and `46px` session tab rows with `22px` circular badges and fixed-width actions |
| Status footer | `26px` height (`24–26px` band) | Active pane state, cwd/branch (hidden on compact `<= 760px` viewports), live CPU/RAM pill, `cols×rows`, consistent `·` separators, universal `tabular-nums` |
| Split divider (visual) | `1px` | Rendered in `linha` (`#3a3d3e`) |
| Split divider (hitbox) | `8px` | Transparent centered drag handle over the `1px` line |
| Panel borders | sidebar `200–480px` (default `244px`), Agent View roster `220–560px` (default `268px`) | The right border of each drags with the split divider's handle and hover line; double-click restores the default. A narrow window limits the shown width so the sidebar leaves `390px` and the roster leaves `480px` to its right; the chosen width returns when the window grows |
| OSC 133 command block rail | `2px` left rail | Flat vertical accent rail marking prompt/command/output blocks; no boxed cards |
| Compact radius | `4px` | Keycaps, status badges, inline chips |
| Control radius | `8px` | Buttons, tabs, inputs, pill dock controls |
| Overlay radius | `14px` | Context menus, command palette, popovers, approval sheets |

### Agent View peer list

Three groups in this order, each headed with its count; an empty group is not shown. Rows in a group are most recently used first.

1. **Needs attention:** open sessions that owe a reply to a question, which the person can go to. Waiting for another agent's reply does not put a session here, and a closed session that owes one stays in Offline.
2. **Running:** the other open sessions.
3. **Offline:** closed sessions, those with something pending first. Starts collapsed, opens with one click and stays as left while the app runs; collapsed, the header also counts the pending ones.

A row is one line: status dot, name, role tag, badge, status word and short age (`5m`, `2d`). The name has priority for the width: the tag is hidden when the name starts with it or when it does not fit, and so is the unread count. The name keeps about `12` characters: in a narrow roster the age gives way first, then the badge text turns compact (`↩1` to reply, `?1` asked), then the status word. Only the badge of a Needs attention row is gold; the others are muted. When every session asked is offline, the badge gives way to a muted line under the name, `3 asked, no one online to answer`. The row tooltip holds all of it, and up to `6` of the questions the session asked: when, whether it is closed, to whom and the first line, the rest counted. The tooltip is at most `320px` wide; a question's header takes one line, where only the name is cut, and every other entry wraps to at most two lines, the rest elided. Above `10` sessions a filter field appears; it also searches the offline group.

**Going to a session.** With a daemon that places sessions, every row has a second line. A session in a pane of this window reads `Go to <title> ↵`, where `<title>` is the pane's own title, never text from the peer; a long title is cut and the `↵` stays. The row has the pointer cursor and hover of a clickable row; a click, or the arrows and `Enter`, opens that workspace, tab and pane in the terminal view. It only focuses: nothing is typed or sent. The arrows scroll the list so that the selected row shows whole; if it was scrolled out of view since, `Enter` first scrolls it back and the next one goes. A closed session that can be resumed reads `Resume in a new tab ↵` and is clickable the same way: a click or `Enter` opens a tab that runs `mthop resume` and stays as a shell afterwards, and the row reads `Opening…` until the daemon answers; the arrows alone never resume. The tab goes to the workspace that was active at the click, or, with none, to the session's folder. It takes the focus only if the person is still where they asked: same view, workspace and terminal, no key, click or wheel move since (a double-click counts once), nothing open over it. Otherwise it opens behind, nothing is cleared, closed or focused, and the footer reads `Session resumed in a new tab · Go to it` (`Go to resumed tab` on compact viewports; never cut) until it is clicked or the tab is seen. A workspace without a terminal stays selected; if it is the one the tab went to, it shows the tab but gives it no keys until the person clicks, uses a shortcut (`Cmd` or `Ctrl` with a key) or goes to it; a terminal found after a reconnect does the same. A shortcut gives that terminal the keyboard before it acts, so it is not lost and what is typed next arrives there. The later clicks of a sequence that went to a pane do not reach its terminal. One resume runs at a time: meanwhile the other closed rows are muted, without `↵`, and not clickable. A session that already has a pane from a resume is gone to instead. A slow answer is said and still waited for, and after a lost connection the terminals are listed again, so an opened pane gets its tab. The other rows read `In a pane not open here`, `Outside Termoth`, `Closed`, or `Closed · <why it cannot be resumed>`, muted, and are not clickable. A resume the daemon refuses (the session changed, its folder is missing, it is already opening) or fails says why in the section header, like a closed pane, or in the footer when Agent View is not on screen. The footer keeps what a resume answered, a failed restart, the latest other daemon error and `Not connected to the daemon` side by side, in that order, so that none replaces another. A notice cut in the header, or an error cut in the footer, shows whole in its tooltip; footer errors are dismissed only by their `×`, also across a lost connection. Only what stops being true leaves by itself: `Not connected to the daemon` once connected, `Still resuming` once answered, and a failed restart when it is retried. The old-daemon notice keeps `Restart…` whole and holds its full text in its tooltip; on compact viewports with the resumed-tab link and an error, only `Restart…` of the notice, the connection dot and no terminal size are shown. A press on a row or its `Forget…` counts only where it could have been made in the same place for `350ms`, as the click guard of Pending Asks. A row does what it showed when the mouse went down on it or when the arrows got to it: if that changed since, the click or `Enter` does nothing, and the next one acts on what the row shows. If the pane closed meanwhile, the view stays, refreshes the list and says `That pane has closed` in the section header, beside its title, until a few seconds after the new list is in; no row moves. `Esc` clears the arrow-key selection only while its row is on screen, and focusing the composer clears it too. The `Enter` that goes to a pane (here, in the Pending Asks hub or in the Hook Inspector) is not passed on to the terminal while it auto-repeats: `Enter` presses are dropped until `0.8s` passes without one, or another key or a mouse press comes. An older daemon gets one-line rows and no click.

**Forgetting closed sessions.** A closed row has `Forget…`; the open offline group has a button for the closed rows on screen only: none hidden by the filter or by the collapsed group. It counts the ones the saved age takes and names the age, `Forget 12 closed over 7d…`; with `Any time` it reads `Forget N closed…`, and when the age takes none it reads `Forget closed…` and still opens, so that the age can be changed. Neither takes the session being opened: its `Forget…` is disabled. Both are offered only for a name the daemon accepts (ASCII letters, digits, `.`, `_` and `-`, starting with a letter or digit, up to `64`, not a reserved word) and shown exactly as the bus has it. Both open the app's destructive confirmation (focus on Cancel; a held or repeated `Enter` never confirms, and the `Enter` that answers it does not reach what is behind), which says, before the names, how many undelivered messages sent to them are deleted and that an agent waiting for an answer from one is told that none will come; that the sessions leave the list, that the rest of their history is kept under each name followed by `(forgotten)` and that conversation files are not touched. Names are boxed on their own lines, apart from the app's sentences, those with undelivered messages first and each with its count; every one is listed, in the text that scrolls. What is sent is exactly what the confirmation counts and shows, out of the sessions it was opened with, even if the list refreshed meanwhile. One request runs at a time: the buttons are disabled (a press on one does nothing, not even on the row under it), and it waits `90s`. Progress and success are said inside the `MTHOP PEERS` header, between the title and the count, so that the header keeps its height and no row moves: `Forgetting <name>…`, then a small check with `Forgotten <name>` or `Forgotten 12 sessions`, muted, at the header's size, with no `×`. A long one is cut with `…`; the tooltip holds it whole, and up to `10` names, the rest counted. The success fades in and out (not with Reduced Motion) and leaves by itself after `5s`; it waits while the pointer is over the peer list. A notice about a click that did not go through takes that place first. Anything else stays until its `×`, under the header, as inline error text without field border or background, aligned with the session names, with the `×` (`20x20`) in the rows' right column; it says what happened and why in up to three lines (`Not forgotten, still open: <name>`; with a mixed result, `Forgotten 2, not forgotten 1: still open`), and its tooltip lists names by reason. Only what the daemon reports as forgotten is called so: where it cannot tell, the line reads `not confirmed as forgotten`, and a lost connection or a timeout says the result is unknown. The list refreshes after every answer. Neither action is offered by an older daemon or on Windows. Nothing is ever forgotten by itself.

**Forgetting by age.** The group's confirmation has a segmented choice, `Not used for more than:` `1 day`, `7 days`, `30 days`, `Any time`, between the title and the text. The names, the undelivered count, the sentences and the button (`Forget 12`) follow it at once. When it takes no session, the text says so and the button is disabled. Age is the time from the session's last use, as the bus declares it, to the moment the confirmation opened: a session exactly at the limit is not taken, and one with no known last use, or used after the clock, is taken only by `Any time`. A row's own `Forget…` has no choice. The choice is saved with the window's layout (`forget_age` in `workspace-ui.json`, `7 days` until chosen, and for a value it does not know) and is also in Settings → General as `Forget Closed Sessions`. The card has one height, so nothing moves as the choice changes. `Tab` goes from `Cancel` to the action, to the choice and back, and `Shift+Tab` the other way; with the choice focused, `←` `→` change it and `Enter` does nothing. A change made while the action is focused moves the focus to `Cancel`. A press on the choice follows the pointer rule below.

**Confirmations and the pointer.** In the destructive confirmations (this one and the daemon restart), the pointer does not answer, on a button or outside the card, with a second or later click of a sequence, nor within `350ms` of opening. In both, `Enter` acts on the focused button (on a focused choice, on nothing), a held one does nothing, and the one that answers does not reach what is behind.

The title and the buttons stay inside the window; only the text between them scrolls, with the wheel or `↑` `↓` `PgUp` `PgDn` `Home` `End`, which leave the focus where it is. While some is off screen, a line over the buttons reads `More below, scroll to read · PgDn` (gold), or `More above · PgUp` at the end. No tooltip from behind shows while one is open.

### Pending Asks

Groups, never mixed: **Approvals**, then **Decisions**, then **Between agents**. A question between agents reads `X asks Y`, then its age and whether `Y` is open or closed, then up to three lines of the text, with no risk label. The shortcut line names only the keys that act on the selected item. Header buttons count what the person can act on; questions between agents are counted apart.

### What is read before deciding

- **Risk reason:** a hook approval shows `Risk reason: …` on its own line, outside any preview, up to three lines (two in the decision bar); the expanded payload still ends with it. A cut text reads `Risk reason: not shown, the text was cut`.
- **One line:** the title and the collapsed preview of a hook approval mark each line break with `↵`; a `↵` typed in the text is written `‹U+21B5›`. The title is not redacted again after the lines are joined. Both are cut after `256` characters with `…`. In the title a run of blanks of any kind is one space, and on a card it takes at most two lines.
- **Decision bar:** the buttons of an expanded approval leave the card for a bar that does not scroll, under the list (Pending Asks) or above the composer (Agent View), with the risk badge, the title, the reason and the buttons. In Pending Asks the deny reason field takes the place of the badge and title line, so that opening it moves nothing.
- **Click guard:** a press on Approve, Deny or Send Deny counts only when that button, for that ask, could have been pressed in the same place for `350ms`, whatever moved it; the time starts again once an overlay stops covering it or a list stops clipping it. A second or later click of a sequence counts only when every earlier press of the sequence was refused on that same button. A second or later click also selects no card and does nothing on Inspect and "Deny with reason…". This guard does not hold keys, which act on the selected ask; keys and clicks are still held for `350ms` after the order of blocking asks changes, after an approval surface opens, and when the exact command resizes its block.
- **Out of view:** a line above the buttons, whose height never changes in the bar, says `Command is longer than the preview · PgUp PgDn to read all of it`, `Command is scrolled out of view · PgUp PgDn to read it` (also when none of a longer command is on screen), that the exact command is still loading, or that it is not available. A cut command reads `Command is INCOMPLETE · the rest of it is not shown` instead of any of these. A collapsed preview has a line only when it has something to say: the same words when its text is cut, else `Command is longer than this preview · Inspect shows it exactly` when it does not fit. Approve stays enabled.

### Exact command of an approval

An expanded approval card (Pending Asks and Agent View) shows, above the redacted payload, a block with the command as it will run. It grows with the command from `132px` to the window height less `300px`, at most `280px`, then scrolls. In a list shorter than `132px` it shrinks to the list, loading and failed states included. Inspecting an ask selects it; moving the selection closes it. When the command arrives and resizes the block, Approve and Deny ignore clicks and keys for `350ms`.

- Lines above the command, which stay put while it scrolls inside the block but can leave the screen when the list around it scrolls: a warning that it is not redacted, then how many lines it has (the count is what a narrow block cuts); then its status. `N lines outside the visible area · PgDn` while the list around the block cuts off rows (`· PgUp` instead when `PgDn` would move nothing: the rows are cut only above, or none is on screen and none is cut below); else `N more lines below, scroll to read · PgDn` while rows are left to scroll to (both gold, on a gold tint, with a gold border); else `End of command · PgUp to go back` at the end of a scrolled command, or `All lines shown`. An incomplete command adds the bytes and arguments missing (gold). Loading, not available (gold) and request failed (`erro`) take `132px`. The redacted payload and its notices stay below.
- A command with more lines than the block shows repeats its status, same text and style, under its rows on the bottom edge of the block, `End of command` included, so it is still read next to Approve. A command that fits whole does not.
- Monospace, ligatures off, wrapped, scrolling inside the block, with `PgUp`/`PgDn` from the keyboard, which page the block and then the list around it, one step per frame; `PgUp` at the top of the command brings the top of the block back into view. A field name starts at the left edge over a rule; command text starts right of a ruled gutter, which numbers an argument list. Strings are tinted so their spaces show.
- A real line break ends in a dim `↵`. An empty argument reads `(empty)` in dim text. Control, invisible, bidirectional and right-to-left characters read `‹U+XXXX›` on an `erro` tint, as do combining marks beyond two on one character or with none to sit on. Long stretches are counted: `‹space ×400›` (8 or more), `‹blank line ×N›` (3 or more), `‹U+0009 ×N›` (4 or more).
- No tooltip, menu or copy reaches the text. The app holds it only while the card is open.

### Terminal links

An OSC 8 hyperlink and an `http://`, `https://` or `mailto:` address printed as text are links (files: see the next section), the latter also across soft-wrapped rows. An OSC 8 link on the cell wins over its text. A printed address ends before closing punctuation, an unopened bracket or a quote, and a comma before another scheme parts two of them. It may follow a letter of any script but an ASCII letter or digit. Rows that a program breaks itself are not joined. What opens is what the card shows, so a printed address is not a link when it goes on past the rows on screen, ends in `…`, or holds or touches a character whose columns are not certain (emoji, combining marks, joiners). Emoji that are each two columns wide leave no doubt.

- **Hover:** the whole link is underlined (`1px`, `asa`; `apagado` for one Termoth does not open). The cursor is a hand only while the modifier is held: `⌘` on macOS, `Ctrl` elsewhere. Only the pointed link is looked for: when the pointer moves, when the modifier goes down, and again on output while a link is hovered.
- **Tooltip:** after `350ms`, or at once while the modifier is held, above the link, or below it when it only fits there. It is an opaque `grafite` card like the other tooltips, `320px` wide, with no animation. Terminal output is not trusted, so the card reads in this order:
  1. What opening does, in mono at body size: `Opens host` (with the port when it is not the default) or `Writes to user@domain`. It is the host the address parser reads, in ASCII (punycode for other scripts; an IPv6 address in its short form, however it is written), always whole.
  2. For a host outside ASCII, `Written as host` with the host as written, quiet like the address, at most 2 lines. For mail, the other headers on one line (`Also sets: subject, body`).
  3. The full address, quiet, at most 6 lines, cut with `…`. Outside ASCII only letters and numbers of the host, or of a certain width, are drawn; the rest reads `‹U+XXXX›`, as do control, invisible and right-to-left characters.
  4. `⌘ click to open` on macOS, `Ctrl click to open` elsewhere; `to show` in place of `to open` for a path that is only revealed.
  Every line is broken by Termoth and drawn at a set height, so no character can make the card taller. A line that goes on is indented by two columns, so that the rest of a host never reads as a line of its own. The card never covers its link: without room on either side for all of it, it shows less of the address, and without room for the rest there is no card and nothing opens.
- **Refused:** an OSC 8 address other than `http`, `https` or `mailto`, a `file:` one that is not a link by the rules below, or a malformed one, shows only the address and `Termoth does not open this kind of link`. So does one whose written host is not the host the parser reads (`0x7f000001`, fullwidth letters; a longer spelling of the same IPv6 address is the same host) or has no letter or digit (`...`, `***`; IPv6 aside), a host or mail domain over 253 bytes or a label over 63 (in ASCII form), a port over 5 digits, what opening does over 12 lines, more than one mail recipient (`,`, `;`, `%40`, `%2C`, `%3B`), an encoded `%` or blank before the `@` (`%25`, `%20`), a header other than `subject` and `body`, or an encoded line break outside the body. Printed, such an address is not a link.
- **Leaving:** it goes when the pointer leaves the link or the window, on scroll, on output that moves the link, on typing or a shortcut, and when something covers it. Nothing shows while the pointer is outside the window. After typing, the modifier brings the card back under a resting pointer.
- **Opening:** modifier click opens once, on release, only if the card of that link is on screen at the press and the release is on the same link. When output rewrote what is under the pointer, the card must have been on screen for `300ms`. A double click never opens it twice. A plain click, drag, double click and triple click select as before. What is opened is the address as the parser writes it, never the printed text.

### Links to local files

A `file://` address (no host or `localhost`), an OSC 8 one too, and a printed path are links in the same way, with the same underline, card, delay and modifier: an absolute path, one from `~/`, or one relative to the pane's folder, each with an optional `:line` or `:line:col`, which is underlined but not passed on. A bare word needs a `/`, a `.` or a line number. In `Update(src/main.rs)` and `--out=a.log` only the path counts. A printed path with a blank in it is not recognised.

- **Only what exists:** the disk is looked at off the UI thread, for the text under the pointer, after it rested `60ms`; at most 4 looks run at once, and one path takes at most 64 steps. Scrolling and output start none. When it cannot be told yet (the processes are unknown, all looks are taken, or the list of processes that says no is `1s` old or more), the next move of the pointer asks again.
- **Card:** what the click does and the file's name (`Open main.rs`, `Open folder src`, `Show in Finder: run.command`; `Show in Explorer:` on Windows, `Show in file manager:` on Linux), then the real path after every symbolic link. A name that does not fit whole is no link. Characters are written out as for an address.
- **Opened:** only text, source, images, PDF and HTML, by a list of types, in the default app; and folders, in the file manager. Everything else is only revealed there: programs, files with the execute bit, scripts a system may run on a double click (shell and Python everywhere; JavaScript, Ruby, Perl, PHP, Lua, Haskell, Elixir and Erlang on Windows), shortcuts, unknown types, and folders with an extension or, on macOS, a `Contents`, which may be a package. The real file decides, not the name of a link to it. Also only revealed: on macOS a file or folder whose attributes may choose what opens (`com.apple.LaunchServices.OpenWith`, `com.apple.ResourceFork`, or `com.apple.FinderInfo` with more than a tag's colour) or cannot be read; on Linux, where the content may choose the app, an image or PDF that does not start with the signature of its own type (a JPEG named `.png` too), any other type whose first `4096` bytes are not plain text, and a file that cannot be read. Plain text is valid UTF-8 (the last character may be cut by the end of the read) with no control character but tab, LF, CR, FF and ESC. Not taken as text either: a start of `MZ`, `PK` or, under a name that is not a script, `#!` (except `#![`, which opens a Rust attribute); a desktop entry (`[Desktop Entry]` or `[KDE Desktop Entry]`), also after a byte order mark, blank lines and comments; and `<jnlp`.
- **Decided twice:** the click looks again, and opens only if the answer is what the card said and comes within `2s`. No shell takes part, and the path is always absolute.
- **Another machine:** no path is a link in a pane whose process tree holds `ssh`, a container or virtual machine tool, a serial or socket tool, or a multiplexer such as `tmux`, which hides what runs in it, nor while its processes are unknown or too many to look at. Both the name a process started with and its name now count. The whole tree counts, not only the foreground job: an agent whose helper runs `docker` has no file links until that ends.
- **Network folders:** a path is a link on any local volume, and refused before any look at it on a network, automounted or unknown one, also when a symbolic link leads there or the volume is mounted inside a local one. The system's table says which is which, not the pane's folder, which output can set: on macOS the mounts without the local flag or made by the automounter, on Linux every mount whose kind is not on a list of local ones, on Windows every drive that is not fixed, removable, optical or a RAM disk. Also refused by name: `//host`, UNC paths, `/net`, `/Network`, `/afs`, `/.vol`, `/.nofollow`, `/.resolve` and, on macOS, `/home`. Names are compared ignoring case, also behind `/System/Volumes/Data`; on macOS a first folder outside ASCII is refused. If the table cannot be read, Linux has no path links, and macOS and Windows keep to the home folder's volume or drive (on macOS, that volume and what is outside `/Volumes`).
- **Limits:** a network folder that the system reports as local is not recognised (a FUSE or virtual drive mounted as local, an overlay over a network folder). A network home folder has no path links. On macOS, beside a network volume, a path with a name outside ASCII in the same place is refused. On Linux a file system of a kind not on the list has no links, and only the first bytes are judged: a text in another encoding (UTF-16, Latin-1) is only revealed. A "no" from a list of processes younger than `1s` is kept until the pointer leaves the path.

### Scrolling the history

The wheel, the trackpad (momentum included) and `Shift+PageUp` / `PageDown` / `Home` / `End` (on macOS also `⌘↑` `⌘↓` `⌘Home` `⌘End`) move the normal screen over its history; on the alternate screen the wheel sends arrow keys (see below), and plain keys always reach the program. Input returns to the bottom, also when it was typed in a full-screen program opened while scrolled back.

- **Scroll bar:** `4px` (`6px` held), in the right padding, never over text. It shows while scrolling or under the pointer, drags and jumps on a press, and fades after `900ms`. There is none without history or with a daemon too old to scroll.
- **Jump to bottom:** an opaque `grafite` control at the bottom right while scrolled back; it reads `New output · Jump to bottom` once output arrives below.
- **Selection:** it stays on its text, and copies what was highlighted. It is dropped when that text can no longer be told apart. A drag past the top or bottom edge scrolls on.
- **Command rails:** green (`asa`) for a command that ended with `0`, `erro` for any other exit code, neutral (`linha`) while it runs or when its result is not known, which is never drawn as a success. A code stays on its own command while scrolled back, after a resize and when the oldest history is discarded; the last `256` prompts keep theirs. With a daemon too old to say which command a code belongs to, every rail is neutral.
- **Find:** searches the visible rows only. In a narrow terminal the query field shrinks, so that the count, the arrows and close always fit.

### Mouse in programs

A program that asks for the mouse gets its presses, releases, drags, motion and wheel, in the format it chose. Nothing else changes: without that request the selection, the links, the scroll bar and the wheel work as above.

- **The person's first:** with `Shift` held the mouse selects and scrolls the history; modifier click on a link still opens it. The scroll bar, headers, menus and dialogs never pass a click on, and neither does a view scrolled back in the history.
- **First click:** on a pane or window without focus it only brings the focus, whichever button it is; its drag and its release do not reach the program either. With the find bar open the active pane still takes clicks and motion. The wheel needs no focus; motion without a button is reported from the focused pane only.
- **Press and release:** once a press reached the program its release follows, also when the pointer leaves the pane, the window loses focus or the client goes away. The one exception is a program that stopped asking in between: it, or the shell after it, would read the release as typed text.
- **Back at the prompt:** when the shell marks its prompt after a command ended and tracking is still on, as after a crash, Termoth turns it off. The shell would read every motion as typed text.
- **Motion:** only the latest position waits, one report per cell (per pixel if the program asked for pixels), never in front of typed keys.
- **Wheel on the alternate screen:** arrow keys, one per row, while the program does not ask for the mouse and leaves mode `1007` on, as it is by default.
- **Pending approval:** a press or a release that reaches the program withdraws it, as a typed key does, and the agent asks by itself; a program may act on either. So do the arrow keys the wheel sends. It is withdrawn before the program gets the input, so a request that comes as its result stays. Motion, the wheel reported as such, and a click kept by Termoth leave it waiting.
- **Pointer:** an arrow while the program owns the mouse, the text beam otherwise, the hand on a link that opens.
- With a daemon too old to take the mouse, it stays the person's.

## 6. Motion & Reduced Motion

- **Easing curve:** `cubic-bezier(0.2, 0.8, 0.2, 1)` across all transitions except the sidebar accordion (crisp deceleration, zero overshoot).
- **Duration scale:**
  - `140ms` — micro-interactions (hover background, opacity action reveal, active pill state).
  - `180ms` — surface transitions (popover/menu open and close, focus ring settle).
  - `220ms` — structural layout transitions (sidebar collapse/expand, split drawer motion).
- **Sidebar accordion:** workspace sections open and close over `160ms` with `ease_out_quint`, retargeting from the current height on rapid toggles. It snaps while any drag is active so drop targets stay put. Sidebar `×`, `⋮`, `+`, unpin, the empty-row add and right-click are ignored if a section is moving at the press or at the release.
- **Mandatory reduced-motion support:** When the OS requests reduced motion, all transition durations resolve to `0ms` and the `NeedsYou` cursor switches from blinking to a steady high-contrast gold (`cursor` `#d9b36a`) indicator.

## 7. Strict Anti-Patterns

1. **No glassmorphism or backdrop blur** in menus, popovers, tooltips, or approval dialogs.
2. **No layout-shifting hover controls** (never mount/unmount buttons or change element widths on hover).
3. **No boxed cards around terminal output** — semantic shell blocks use only the flat `2px` left rail.
4. **No stacked double toolbars or duplicate header tabs** — session tabs live exclusively in the Sidebar, while controls stay inside the single `40px` Window Command Header and `26px` footer.
5. **No decorative neon glows, rainbow gradients, loud green pane frames, or idle animations** competing with terminal text — active split panes are distinguished via calm surface elevation, crisp `1px` neutral hairlines, and top-rim specular.

## 8. Workspace Sections (`WorkspaceColor`)

Sidebar workspace groups are borderless editorial sections: no card box, no box-in-box, no blur. A section with a chosen color is one opaque block, header and tabs, filled with its `swatch` at 12% over `carvao`; `default` stays directly on `carvao`.

- **Header (`30px`, one row):** collapse chevron, `8px` color dot (in a `6px` layout slot), name, inline tab count, the waiting count, then `+` fixed at the right (`×` and `⋮` appear on hover in an opaque pill over the end of the title; the name has that room at rest and gives it up, ending in an ellipsis, only while the pill is there, and nothing else moves). Below a `244px` sidebar a header with a waiting count shows only `⋮` on hover, so the name stays readable; **Close Workspace** is in the menu. A single click anywhere on the row, name included, toggles the section at once; on a workspace with no tabs it also selects the workspace. Right-click opens the workspace menu, whose first item, **Switch to Workspace**, selects it (disabled for the active one).
- **Closing:** `×` and **Close Workspace** dim the section at once and read the terminals' processes again. A shell alone is idle unless its marks show a command of its own running (not one back at its line editor, as after `exec`); a child process is a running program, except under a shell marked idle. When every terminal is idle it closes at once. Otherwise (an agent or another program runs, an approval is pending, or it cannot be known, as when the read takes more than `500ms`) it opens the destructive confirmation of the daemon restart, with its focus, keys and pointer rules: `Close workspace?`, the workspace name, what ends (`3 tabs, 1 agent running, 1 approval waiting`), all from the same moment, `Cancel` and `Close workspace`; `Esc` and a press outside cancel. It enters over `140ms` (none with reduced motion) and ends with its workspace. On confirm the terminals are read again: anything new since it opened, also learning that one that could not be known runs an agent or a program, asks again, with focus back on `Cancel`.
- **Name:** double-click renames inline. The first click toggles the section and the second reverses it from the current height, so the section moves briefly and ends as it started.
- **Multi-click:** rows can move under a still pointer, so a second or later click acts only when it lands on the exact target of the first press (a header outside its name, a name, a row, a button or the empty canvas); otherwise nothing happens. `×` and unpin never act on a second click. Repeated clicks on the same `+` or header keep acting, except that a `+` click is ignored while a section is still animating. A double-click that began on a name renames that workspace wherever the second click lands, completing on release; pressing again and dragging drags instead, after restoring the section to how it was before the first click.
- **Collapsed attention:** an `8px` ring (`erro` for `Stuck`, else `cursor` for `NeedsYou`) when any hidden tab needs attention. It stays visible during inline rename. The ring for `NeedsYou` gives way to the waiting count.
- **Waiting for the person:** a pane waits when a hook approval is pending on it (`Needs approval`) or its program reports itself blocked or failed through OSC 7501 (`Needs you`, as the two are not told apart). A finished turn is not waiting, and the screen's text is never read. A tab waits if any of its panes does.
  - **Row:** the second line reads the label in `cursor`, in place of the branch, then how long it has waited (`now`, `2m`, `1h`) only when the start is known: the daemon's time of the approval, or the moment the app saw the program start waiting. The row takes a `1px` `cursor` outline on all sides and a `9%` tint; on the visible tab the outline is at `70%` with no tint. Secondary text on the row takes the active row's lifted ink. The `⌘1..9` slot moves to the title line, so the label has the row's width and is never cut; the age is what truncates. The mark fades in over `180ms` (none with reduced motion) and never blinks. Nothing changes height or order.
  - **Header:** a `! N` chip counts the waiting tabs, also on a collapsed section; a click goes to the next one of that workspace.
  - **Scrolled out:** a `↑ ! N` chip in the `WORKSPACES` header and a `↓ ! N` chip in a `20px` strip under the list (kept while empty) count the waiting tabs whose row, or collapsed header, is out of view on that side; a click goes to the nearest one. Below a `244px` sidebar the header's `+ Workspace` button is only `+`, with the `New Workspace` tooltip, so the chip has its own room, and that `+` sits in the column of the sections' `+`.
  - **Jumping:** by shortcut, palette, count or chip, the pane's row scrolls into view (a scroll by the person ends this), a collapsed workspace opens and, when the target is another pane, the find bar closes.
  - **Hidden sidebar:** its toggle in the window header carries a `6px` `cursor` dot.
  - **Go to Next Waiting Tab** (`⌘⇧U`, `Ctrl+Alt+Shift+U`, and the command palette): cycles through the waiting panes of every workspace, oldest known first, focusing the pane. Holding it does not repeat. The `Enter` guard of a jump applies only from the palette.
- **Body (expanded only):** an `18px` git subline aligned to the header (icon under the color dot, branch on the name's x; left-packed and never past the right edge of the `+`; plus a second `18px` "Worktree volume unmounted" line for a broken worktree), then the tab list behind a `3px` rail in the workspace color (full strength; `default` at 55%) drawn as the section's left edge, following its rounded bottom-left corner.
- **Rows:** the active tab is the strongest surface (`swatch` at 23% over `carvao`, `papel` at 8% for `default`) with a top-rim highlight and no border; hover sits between it and the section (17% / 4%). Rows keep the same `3px` from the rail and from the section's right and bottom edges. Secondary text is lifted from `apagado` toward `texto` on tinted and active surfaces to keep at least 4.5:1.
- **Dragging:** the source section or tab becomes a ghost slot outlined in `luz`; floating previews use the same borderless rows and drop shadow.

Each workspace picks one of 8 curated muted colors harmonized with `noite` (`#121315`) and `carvao` (`#1c1d1f`), through the swatch picker in an opaque `grafite` popover. Names are trimmed, max 128 chars. `swatch` drives the sidebar identity and `card_bg` tints the menu picker; `card_border` and `tab_active_bg` are theme tokens the app no longer paints:

| Variant | `card_bg` | `card_border` | `tab_active_bg` | `swatch` |
| --- | --- | --- | --- | --- |
| `default` | `#1c1d1f` | `#2b2e30` | `#26282a` | `#8b918a` |
| `moss` | `#232920` | `#384733` | `#2d3629` | `#73af62` |
| `burgundy` | `#2d1d1e` | `#4d2e30` | `#3b2527` | `#c96b64` |
| `cobalt` | `#1d232e` | `#303d52` | `#262f3e` | `#6c93c9` |
| `ochre` | `#2a261c` | `#473f2c` | `#383224` | `#d9b36a` |
| `teal` | `#1a2726` | `#2c4543` | `#233433` | `#5ba8a0` |
| `plum` | `#261f2c` | `#41334d` | `#32293b` | `#a67ec9` |
| `graphite` | `#222426` | `#373a3d` | `#2d3033` | `#c9cec5` |

## 9. Circular Tool & Agent Session Badges

Each sidebar tab displays a circular session identity badge (`SessionBadgeKind`) rendered with bundled `Symbols Nerd Font Mono` and `JetBrains Mono` glyphs, paired with a bottom-right attention status dot overlay (`Working` / `NeedsYou` / `Idle` / `Stuck`) ringed by the row surface for crisp contrast. Sidebar badges are `22px` with a soft fill lifted from the row surface and no outline; where that fill would merge with the row it is lifted once more, and a glyph under 3:1 on it is lifted too:

- **Detection priority:** The process name decides. A pane is named after the agent process (`claude`, `agy` / `antigravity`, `codex`, also with a platform suffix such as `codex-aarch64-apple-darwin`) nearest its shell, the one started last among equals, whatever that agent spawns, and an agent or `mthop` process wins over the title. An agent suspended at the prompt is still in the pane's process tree, so the pane keeps its icon. With no agent process, a shell in the foreground is always `Shell`. Otherwise the terminal title is a weak hint, matched on whole words (`notes-claude` is not Claude): agents (`Claude` > `Antigravity` > `Codex` > `mthop`) before dev tools (`Rust`, `Node`, `Python`, `Docker`, `Git`, `Editor`, `SSH`), falling back to `Shell`. Matching is linear-time and bounded to 512 bytes per input.
- **Smart session titles:** Display priority is trimmed `custom_title` -> trimmed `osc_title` (collapsing raw `user@host:path` prompts to their trailing directory basename or `~`) -> `cwd` basename (Unix `/` and Windows `\`) -> fallback label.

## 10. Split Pane Header Bar (`26px`)

When a tab contains multiple tiled panes (`pane_count >= 2`) or an active zoomed pane (`zoomed_pane.is_some()`), each visible pane displays a compact `26px` header strip (`carvao` `#1c1d1f`, `1px` bottom `linha` hairline):

- **Hidden on single unzoomed panes** to keep single-terminal sessions free of stacked chrome, unless the terminal runs an agent or offers a session back (§17).
- Displays the pane attention indicator, custom/smart pane label, drag-to-swap handle, zoom toggle (`zoomed_pane`), and close control inside fixed-width slots (zero CLS).

### Agent header

A terminal running Claude, Codex or Antigravity has its header bar say who is there and what it is doing, also on a lone pane (without grip and split controls). It is the header above, with the same height and never a second bar; the resume offer of §17 takes its place while shown.

- **Content:** the round tool badge of §9 (`18px`), the session name (its `mthop` name, else the title of the split pane or of the lone pane's tab, cleaned and cut like a title), the tool's name quieter, and the state at the right.
- **States:** `Needs approval` (the sidebar's gold chip; a click opens that ask in Pending Asks), `Waiting for you` (gold), `Working` with the time since it began (`12s`, `3m 05s`, `1h 04m`), `Idle`. Every state, with or without the time, ends at the same right edge; the time is aligned to it and does not move as it counts. All clocks change together on one tick, at each whole second of the wall clock, and nothing redraws when none is on screen. The tool's name, like the other quiet text, is `apagado` at full strength.
- **Never guessed:** `Needs approval` comes from a pending approval, and `Waiting for you` from a pending ask or the agent reporting itself blocked or failed (OSC 7501). `Working` and `Idle` come only from the agent's own report over the same protocol, which current Claude Code, Codex and Antigravity send with nothing to set up. The pane status, a shell mark, the title and the screen text never count, so an agent that reports nothing shows name and tool alone. A report from one task inside the agent (a record with an id) is not its turn.
- **Whose report:** a report counts only for the agent process in the terminal. One said before that process started, or a turn that began before it, is not shown (the start is read to the millisecond, or on Linux to its clock tick, so an agent that starts in the same second as the last report of the one before it inherits nothing), so nothing stays behind from an agent that ended or from text printed earlier. A report from another foreground job drops what was said before it (not on Windows, which has no foreground job); where two agents share a job, as without job control, the second shows no state until the first's turn has ended. A report that comes before the first process sample is kept, and shown once the sample says the agent started before it.
- **Turn time:** the daemon keeps when the turn began and when the latest report came, as wall-clock moments, and sends those; the app compares them with the process start as they are. The time counts from the turn's start across tool calls and questions, and a client that attaches or reconnects reads it instead of taking it for a change. Time the machine sleeps counts: a turn still running after an hour's sleep shows the hour. With the clock set back behind the turn's start the time reads `0s`, never less, until the clock passes it; a clock set forward adds the jump. A finished turn still reads `Working` for `1.5s`, so a pause does not flicker or restart the time. The app reads the reports every `2s`, one read at a time; a daemon too old to answer leaves `Working`, `Idle` and the agent's own wait unsaid.
- **Rows:** the bar comes when a process sample finds the agent and leaves when one finds none, so the terminal is resized once each way; a sample that says nothing keeps it, and no state change moves it.
- **Narrow panes:** the tool's name gives way first, then the time, then the end of the name. Under `252px` a split pane drops its controls (still in the pane menu), and under `149px` its drag grip (the bar still drags); neither depends on the state, so no state change moves the icon or the name. Where the full wording does not fit, `Needs approval` reads `Approval` and `Waiting for you` reads `Waiting`; in the narrowest panes a wait reads `!`. The state and the start of the name always stay; the tooltip has the whole line.
- **Motion:** a new state fades in over `180ms`; none with reduced motion. Nothing blinks and the bar's height never animates.

## 11. Footer CPU/RAM Telemetry Pill & Detail Modal

The `26px` status footer hosts a right-aligned `tabular-nums` CPU/RAM telemetry pill (`mono_metric`, `12px`). Activating the pill opens a strictly opaque `grafite` (`#26282a`) detail modal (`14px` overlay radius, `1px` `linha` border, top-rim specular, ambient shadow gutter — zero backdrop blur) showing per-session CPU and resident memory usage.

## 12. Drag-and-Drop Reorder & Tab Pinning Rules

- **Workspace sections:** Reorderable across sidebar positions with clamped index bounds (`reorder_project`); closing a workspace collects and terminates all panes across its tabs (`close_project`).
- **Tabs (intra- and cross-workspace):** Tabs drag within a workspace or across workspace sections (`reorder_tab`). Moving the final tab out of a source workspace keeps the customized workspace section alive; moving the active tab shifts workspace focus to the destination workspace and tab.
- **Pinned-first invariant:** Pinned tabs remain strictly contiguous at indices `0..pinned_count` within their workspace (`toggle_pin_tab`). Pinning moves a tab to the end of the pinned range; unpinning moves it to the start of the unpinned range; drag drops clamp pinned tabs to `0..=pinned_count` and unpinned tabs to `pinned_count..=len`.
- **Split panes:** Dragging one split pane header onto another atomically swaps leaf positions (`swap_panes`), clearing zoom if an affected pane was zoomed. Creating or closing splits clears stale zoom state automatically.

## 13. Brand Icon & Cross-Platform OS Identity

Termoth ships a unified vector brand mark (`assets/icons/termoth-icon.svg`) and cross-platform desktop metadata:

- **Icon geometry (`1024×1024` master):** An `824×824` centered continuous-curvature squircle (`~10%` outer margin matching macOS Dock proportions) filled with a deep obsidian-to-charcoal vertical tonal surface (`#202225` -> `#121315` `noite`), a `linha` (`#3a3d3e`) inner hairline border, and a restrained `papel` (`#f2f5ef`) top-rim specular highlight. Centered inside the plate sits a sculpted folded-wing terminal chevron (`>`) in `papel` (`#f2f5ef`) and shaded `texto` (`#c9cec5`), paired with Termoth's signature `luz` (`#8fcf7d` -> `asa` `#73af62`) living cursor vertical block pill.
- **Verified icon deliverables:** `assets/icons/termoth-icon.svg`, `assets/icons/termoth-{1024,512,256,128,64,32,16}.png`, `assets/icons/Termoth.icns` (macOS iconset), and `assets/icons/termoth.ico` (PNG-encoded `16..256` Windows ICO), all checksummed in `assets/icons/SHA256SUMS` (`cargo xtask verify-icons`).
- **macOS `.app` bundle layout (`cargo xtask bundle-macos`):**
  - `Contents/MacOS/Termoth` — GUI desktop binary (`termoth-app`, `CFBundleExecutable = Termoth`, `0o755`).
  - `Contents/MacOS/termothd` — sibling persistent daemon binary (`0o755`, co-located next to `Termoth` for sibling discovery).
  - `Contents/Resources/bin/termoth` — control CLI binary (`0o755`, separated from `Contents/MacOS/` so case-insensitive filesystems never collide with `Termoth`).
  - `Contents/Resources/Termoth.icns`, `Contents/Info.plist`, and `Contents/PkgInfo` (`0o644`).
- **OS identifiers & display names:**

| Platform | Metadata File | Bundle / App ID | Display Name | Executable / Icon |
| --- | --- | --- | --- | --- |
| macOS | `assets/macos/Info.plist` | `tech.mussi.termoth` | `Termoth` | `Contents/MacOS/Termoth` (`Termoth.icns`, bundled via `cargo xtask bundle-macos`; native `Termoth` menu bar) |
| Linux | `assets/linux/tech.mussi.termoth.desktop` | `tech.mussi.termoth` (`StartupWMClass` / `WindowOptions.app_id`) | `Termoth` | `termoth-app` (`Icon=tech.mussi.termoth`) |
| Windows | `assets/windows/termoth.rc` | `Termoth` (`ProductName`) | `Termoth` | `termoth-app.exe` (`IDI_ICON1` -> `termoth.ico`) |

---

## 14. Hook Inspector

The history of the agents' hook events, in its own panel rather than inside Settings.

- **Opening:** command palette, `⌘⇧H` (`Ctrl+Alt+Shift+H` on Windows and Linux), or `Open Hook Inspector` in Settings → Hooks, which keeps its short summary. Opening closes any other overlay; `Esc` closes the panel and focus goes to the surface under it.
- **Surface:** opaque `grafite`, hairline border, overlay shadow, at most `1120px` wide, fixed height. No blur or gradient. A `140ms` entry, skipped with reduced motion.
- **Columns:** time (UTC), agent, event, tool, pane, risk, decision, wait. In narrow windows risk, tool, pane and wait drop in that order. The row detail opens inline, no taller than the list, and scrolls.
- **Data:** the daemon says the tool, the risk level and whether the stored text is the command or the agent's description. A description is labelled as one and never shown as the command. What the daemon does not say (events from before a daemon restart, or an older daemon) is `—` or `not known`, never guessed. An event without text shows `Command not kept`. Control and invisible characters in agent text are removed before it is stored, with no mark where they were, and are never interpreted; for an approval, Termoth's hook starts the text with a notice that says `hidden characters`. The hook keeps the line breaks of a command and sends a description or a path as one line; a detail without line breaks that is not known to be a command says `Descriptions and paths are one line.` An older hook sends a command as one line too, which an event does not tell apart.
- **Decision wording:** it is what Termoth recorded, not proof that the agent received it.
- **Loading:** it opens on the latest events already held and says that the full history is loading. After that only new events are read.
- **Filters:** text, agent, event, decision and `Approvals only`. They work on the loaded rows (the newest 5,000 approvals and 5,000 other events); the footer says when older events are left out, and whether approvals are among them.
- **Sorting:** newest, oldest or longest wait.
- **Keys:** typing filters; `Tab` / `Shift+Tab` move between the filters and the list; `Enter`, `Space` or the side arrows change the focused filter; `↑` `↓` `PageUp` `PageDown` `Home` `End` select; `Enter` opens the detail; with it open, `Shift` plus those same keys scrolls it; `⌘Enter` / `Ctrl+Enter` goes to the selected row's pane. Keys never act on a row the filters hide.
- **Go to pane:** disabled when the pane is gone, and for events not known to be from the current daemon run, because pane numbers restart with the daemon. The row and the detail say whether the run is an earlier one or unknown; with an older daemon it is always unknown.
- **Stability:** rows are virtualised; the selection follows its event; new or pruned rows move the list only when it is at the top with nothing selected or open, and otherwise the first visible row stays.
- **States:** loading, loading the rest, load failed, empty, no match, disconnected, older daemon, cut history.

---

## 15. Update notice

- **Pill:** in the window header, left of the bell, only while there is something to say: a rounded pill on a soft `asa` fill and border with a `luz` glyph. The dock is anchored at the right and compact headers keep the pill's slot empty, so nothing else moves when it comes. It grows in over `220ms`, at once with Reduced Motion. It shows its label when the room beside the search pill holds it, else the glyph alone (always on compact headers), and nothing under `26px`; the tooltip says the rest.
- **Restart to update:** the app on disk, at the path this process started from, is a newer build than the running one (`CFBundleShortVersionString`, then the `TermothBuildTime` that `cargo xtask bundle-macos` writes). Read from `Info.plist` off the UI thread when the window takes focus and every `5` minutes; nothing there is run. A bundle counts only when two reads `3s` apart see the same build and the same executable size and time, and it belongs to root or the current user. About says `Restart to update` too. macOS bundles only. This case wins over the release one.
- **Confirmation:** `Restart to update?`, focus on Cancel. When this process hosts the daemon, reconnected or not, it says that every terminal closes, and the action is red; connected to a separate daemon it says that terminals stay and the daemon keeps its version until restarted; not connected, it says that it cannot tell. It closes when the connection changes. On confirm the bundle must still be the newer one seen, else the notice clears and the footer says why. A helper waits for the app to end and opens the bundle; the app quits the usual way.
- **Update `<version>`:** GitHub has a newer release. A click opens its page, built from the parsed version. The app downloads and installs nothing.
- **Check:** an anonymous `GET` of `api.github.com/repos/mussitech/termoth/releases/latest` through the system's `curl`, with no token or identifier, `User-Agent: Termoth`, no redirect, `10s` and `1 MiB` at most. First `15s` after launch, then every `6` hours, without retries and silent on failure. `curl` gets no environment but the proxy variables. The switch is its own owner-only file, written on toggle and read before every scheduled request: no file means on, an unreadable one sends nothing, and a failed save is said at the switch. Turning it off stops the request in flight. `404` means no release; drafts and pre-releases are ignored; a tag that is not `vX.Y.Z` or `X.Y.Z` is not shown. With the switch off nothing is sent unless `Check now` is pressed.

## 16. Settings & About

- **Surface:** opaque sheet at most `600px` wide with one height for every tab (the window height less `88px`, at most `520px`), so nothing moves on a tab switch. Each tab scrolls inside, from the top. An edge with more behind it fades into the sheet over `28px`; there is no line of text, and the fade takes no room and is there from the first frame of a tab.
- **Tabs:** `General`, `Hooks`, `Shortcuts`, `About`.
- **Rows:** `General`, `Shortcuts` and `About` group rows on a `carvao` card under a caption; `Hooks` keeps its own layout. A row is a title, an optional note under it, and one value or control on the right.
- **Reduced Motion:** saved with the layout once the person chooses.
- **General:** `TERMINAL` (text size and font), then `SETTINGS` (what can be changed, including `Check for updates`, on by default), then `STATUS` (read only: daemon connection, shell integration, agent environment, typography), then `QUICK ACTIONS`.
- **Text Size:** `−`, the value, `+` and `Default`; whole pixels from `10` to `28`, `14` by default. `⌘+` `⌘-` `⌘0` (`Ctrl` on Windows and Linux) do the same anywhere, this sheet included, and are in the Shortcuts tab and the command palette.
- **Font:** the monospaced families installed on the machine, `JetBrains Mono` first and marked `Default`, each name drawn in its own font. The list is five rows tall from the start and scrolls inside; the first visit to `General` fills it, once per run and off the UI thread, one family at a time, with `Looking for monospaced fonts…` until then (a font installed later appears after a restart), and fades in over `140ms` (at once with Reduced Motion). A family is monospaced when `M`, `i`, `W`, `.` and `0` advance the same. A saved family that is not installed stays saved, the terminals use `JetBrains Mono` and the note says so, in the warning color.
- **Keyboard:** `Tab` and `Shift+Tab` go between Text Size and Font, shown by an `asa` ring. On Text Size, `←` `→` (or `-` `+`) change it and `0` resets it; on Font, `↑` `↓` `Home` `End` move the highlight at once and the font is applied `500ms` after the last one, or on `Enter`.
- **Saved:** with the layout, once the person chooses. A value that is missing or wrong counts as the default.
- **Applying:** every open terminal changes at once and its program is resized once per step; a hidden tab is resized when shown. A change of rows or columns clears the selection, as a window resize does.
- **About:** icon, name and one line on what Termoth is; `THIS BUILD` (version with the short commit, the daemon's version, `Copy details`); `CREDITS`; `LINKS`.
- **Build:** the commit is set when the app is compiled. A build outside a git checkout shows the version alone. A commit does not say whether the tree had uncommitted changes.
- **Daemon version:** only version numbers are compared. A difference is said in words, in the accent color.
- **Copy details:** version, commit, daemon version, operating system and architecture, nothing else.
- **Credits:** read from `THIRD_PARTY_NOTICES.md` at compile time; there is no second list. An entry's `Also includes` line is shown under its name.
- **Links:** only pages of the public repository, opened in the browser.
- **Update state:** under `Version`, one of `Not checked yet`, `Checking`, `Up to date`, `Update <version>` (accent), `Could not check`, `Off` or `Restart to update` (which wins, as the pill does), with a `Check now` link beside it that works with the switch off too.
- **Opening:** `About Termoth` in the macOS application menu and in the command palette; both open this tab.

## 17. Resume after a restart

When the daemon is gone (Termoth opened again, the daemon crashed or was restarted), the tabs come back by themselves: same workspaces, order, titles, pins, folders, split directions and ratios, the selected tab and workspace, each terminal with a fresh shell. No dialog.

- The selected tab opens first, then the other selected ones, then the rest, one shell at a time. A tab appears once all its terminals have started. A tab whose shell does not start stays saved and is tried again on the next connection; the others go on. Reopening stops 8 terminals short of the daemon's limit and goes on when there is room.
- The layout file always holds every tab: open, waiting, starting or failed. A waiting tab is saved with the terminals already opened for it and with a random tag for each one still to open. After a stop at any moment, those terminals go to their tab.
- A live terminal joins a waiting tab only by record: the file names it, or its tag, for that tab, or this window just asked for it. Folder and order never decide. Any other live terminal (started from the command line, for one) gets its own tab, and is never closed unless the person closes that tab. One terminal joins one tab, and none that already has a tab is taken.
- The tags are written once, before the first shell is asked for, and the shells wait for that write at most half a second, never the window. The daemon keeps each tag with its terminal (protocol 1.16, in memory only), so a shell is known even if the app died before its answer came. A tag has one live terminal at most: asked for again while that one lives or is starting, the daemon answers with it and starts nothing, whatever size, folder or program the request names (they are only checked). It gets no second tab: if it already has one, the waiting tab stops asking for it. A tab already shown does not come back from a file that still lists it as waiting. An older daemon keeps no tags: with it, such a shell comes back as one extra visible tab, and the waiting tab gets another shell. Nothing is closed or lost.
- Before a split appears, the daemon's list must show all its terminals alive. One that ended is opened again once; if that happens twice, the tab waits for the next connection, and each of its terminals still alive gets its own tab.
- A terminal the daemon no longer lists after a reconnect has ended. An end whose exit code is not known reads `Ended`, with no code.
- A terminal that ended just before it could be shown gets a fresh shell in its place, once, and still offers its session. If that shell ends the same way, the place is shown as ended and the footer says so.
- A workspace with tabs still to appear stays when its last open tab is closed. Closing the workspace itself drops them.
- The saved selected tab is selected when it appears, unless the person chose another tab or, in the workspace on screen, pressed anything since.
- A folder that is gone or not on this machine is replaced by the workspace's folder. An ssh terminal comes back as a local shell and never reconnects.
- One window opens the saved tabs, never two. Another window keeps them waiting and takes over when the first is done or gone, after reading the file again. Until then it neither opens them nor writes the file, and keeps its own changes to save afterwards; if it is closed first, it saves them only when it can take the turn at that moment. A terminal closed in it does not come back from the file. A terminal the file does not know gets its tab there at the second look, about 2 seconds later, because the first window may have just opened it.
- A layout file that could not be read, or that another window wrote later, is written over only by a change the person makes.
- Disk: titles, pins, order, selection, the split tree and each terminal's local folder (left out when redaction would change it), and per terminal with a session its name, tool, last use (to within 2 minutes) and whether it waits to be offered or was resumed here. No commands, environment or screen text.

A terminal that was running an mthop session also offers to bring it back. It is a state of the pane header of §2, with the same height, padding, glyph size and type, never a floating layer. A lone pane shows the header only while it has something to offer, without the split controls.

- Content: tool glyph, "`name` was running here", `Resume`, and `×` to stop offering. With two or more to bring back, the first also has `Resume all`, which starts them one after another.
- In a narrow header these give way, in order: the split controls, "was running here", `Resume all`, then the end of the name. `Resume` and `×` always stay, and so does the start of the name (`48px`): a refusal, an error or "used since" gives way before it. The tooltip has the whole line.
- A session whose tool is another, or last used over 10 minutes after it was last seen here, reads "`name`: used since". So does one whose saved tool or last use is not known, or whose tool mthop does not say. It has `Resume`, and `Resume all` leaves it out.
- The header comes with its tab when the sessions are already known. The resumed session keeps the terminal's size: the agent header takes the offer's place.
- No session starts without a click. The same actions are in the command palette.
- `Resume` puts the session in the place of the empty shell. A shell that was used stays, and the session opens in a new tab. The tab is titled after the session while it runs, unless the person renamed it. The focus goes to it only if the person did nothing since.
- While resuming the button reads `Resuming…` and does nothing. A refusal is written after the name and the button stays. A session that cannot be resumed, or that mthop no longer knows, is said in one line with no `Resume`.
- A session open in another Termoth terminal reads "`name` is open in another terminal", with `Go to it`, which only moves the focus.
- The offer leaves once the session stays open outside Termoth for 15 seconds or is dismissed. It does not appear over a terminal already typed in, and there is none while mthop is missing or the daemon is too old to say where sessions run.
- Which session a terminal runs is read from the daemon every `10s`, every `60s` while the window is not on screen, and when it comes back. The daemon reads the bus file and process ancestry; no program is started.
- Closing a session on purpose is told from a shutdown by time: it is forgotten only after a connected daemon has shown the terminal alive without it for 15 seconds.
