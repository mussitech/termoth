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
| `linha` | `#3a3d3e` | `1px` structural hairlines, split dividers, idle cursor, subtle borders |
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
| `Idle` | `linha` | `#3a3d3e` | Steady (no blink) | Shell resting at prompt with no pending action |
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

## 5. Chrome Geometry & Radii

| Region / Property | Value | Notes |
| --- | --- | --- |
| Integrated titlebar | `42px` height | Single-row layout combining window controls, tab strip, and right action dock |
| Right pill dock | `32px` height | Compact pill group inside the right side of the `42px` titlebar |
| Collapsible sidebar | `244px` width | Session/pane list with state indicators and fixed-width opacity-revealed actions |
| Status footer | `26px` height (`24–26px` band) | Active pane state, cwd/branch, redaction status, key hints |
| Split divider (visual) | `1px` | Rendered in `linha` (`#3a3d3e`) |
| Split divider (hitbox) | `8px` | Transparent centered drag handle over the `1px` line |
| OSC 133 command block rail | `2px` left rail | Flat vertical accent rail marking prompt/command/output blocks; no boxed cards |
| Compact radius | `4px` | Keycaps, status badges, inline chips |
| Control radius | `8px` | Buttons, tabs, inputs, pill dock controls |
| Overlay radius | `14px` | Context menus, command palette, popovers, approval sheets |

## 6. Motion & Reduced Motion

- **Easing curve:** `cubic-bezier(0.2, 0.8, 0.2, 1)` across all transitions (crisp deceleration, zero overshoot).
- **Duration scale:**
  - `140ms` — micro-interactions (hover background, opacity action reveal, active pill state).
  - `180ms` — surface transitions (popover/menu open and close, focus ring settle).
  - `220ms` — structural layout transitions (sidebar collapse/expand, split drawer motion).
- **Mandatory reduced-motion support:** When the OS requests reduced motion, all transition durations resolve to `0ms` and the `NeedsYou` cursor switches from blinking to a steady high-contrast gold (`cursor` `#d9b36a`) indicator.

## 7. Strict Anti-Patterns

1. **No glassmorphism or backdrop blur** in menus, popovers, tooltips, or approval dialogs.
2. **No layout-shifting hover controls** (never mount/unmount buttons or change element widths on hover).
3. **No boxed cards around terminal output** — semantic shell blocks use only the flat `2px` left rail.
4. **No stacked double toolbars** above the terminal canvas — controls stay inside the single `42px` titlebar and `26px` footer.
5. **No decorative neon glows, rainbow gradients, or idle animations** competing with terminal text.
