# Design and style guide

How Jarvis looks and is laid out, for whoever writes its shell, its toolkit or a program for
it. How it behaves (keeping work, undo, files, the assistant acting, access, notifications) is
in the [behaviour guide](behaviour.md).
One interface runs on a desktop monitor, on a phone such as the PinePhone, and on anything
between: nothing here is written for one kind of device.

Each rule says where it stands: **today** (the code does it), **partly**, or **gap** (the rule
is decided, the code is not there). The gaps are listed in order at the [end](#gaps).

The tokens named here live in `apps/lib/gfx/src/palette.rs`. A number that appears in a
program's code and not in that file is a mistake in the program or a missing token.

## Where the rules come from

The baseline is what Material 3, Apple's Human Interface Guidelines, the GNOME HIG, Fluent 2,
the KDE HIG and the elementary HIG agree on. Where they disagree, Jarvis has chosen:

| Question | Jarvis | Who else does |
|---|---|---|
| Depth | Tonal surfaces | Material |
| Theme | Light and dark, one fixed accent | (most let the user pick an accent) |
| Density | Two, chosen by the input in use | Apple, Material, Fluent |
| Capitalisation | Sentence case | Fluent, Material |
| Dialog buttons | Affirmative last, Cancel before it | Apple, GNOME, elementary |
| Breakpoints | 600 and 840 units wide | Material |
| Motion | Durations and one curve, no springs | Fluent, KDE |
| Small windows | Fullscreen on a compact screen | Phosh, Plasma Mobile |

## Principles

1. **The assistant is home.** At every size, what the user returns to is the conversation.
   Programs are things it shows, as cards, or things opened beside it.
2. **The same abilities at every size.** A smaller window arranges less on screen at once. It
   never removes a function.
3. **Clear before decorated.** A surface, a label and one obvious action. Nothing is drawn
   that does not say something.
4. **Undo before confirm.** Do the thing and offer to undo it. Ask first only when it cannot
   be undone.
5. **Do not interrupt.** Say it in place, or in a message that goes away by itself. A dialog
   is for a decision the user must make now.
6. **Everything can change while it runs.** Scale, size, theme, text size, language, region
   and layout direction can each change under a running program. A program reads them when
   it builds its view, and its view is built again when one changes.

## Units and scale

- All sizes are in **units**. One unit is one pixel at scale 1. **Today.**
- A screen has a **scale**: device pixels per unit. It may be fractional (1.25, 1.5, 2).
  Tokens are multiples of 4 units so that they stay whole at steps of 0.25. **Today.**
- The scale can change at any time. A program keeps its size in units, draws into a larger or
  smaller buffer, and lays out again. **Today.**
- Programs never read the scale to choose a layout. They read the [size class](#size-classes).
- A screen's scale is a step of 0.25 from 1 to 4, and never so large that the screen has
  fewer than 360×288 units below the bar. It starts as `scale=` on the kernel command line
  says, else 1. **Today.**
- A program that knows nothing of scales is shown a unit for each of its pixels, stretched.
  **Today.**
- **Text size** is a second, separate setting that multiplies the type tokens only (0.85 to
  2.0). Layout must hold at 2.0: text wraps, containers grow, nothing is cut. **Gap.**

Reference screens:

| Screen | Device pixels | Scale | Units | Width class |
|---|---|---|---|---|
| PinePhone, portrait | 720×1440 | 2 | 360×720 | compact |
| PinePhone, landscape | 1440×720 | 2 | 720×360 | medium, short |
| Steam Deck | 1280×800 | 1.25 | 1024×640 | expanded |
| 13" laptop | 2560×1600 | 2 | 1280×800 | expanded |
| 24" monitor | 1920×1080 | 1 | 1920×1080 | expanded |
| 27" 4K monitor | 3840×2160 | 1.5 | 2560×1440 | expanded |

## Size classes

A layout is chosen from the size of the **window** it is in, in units. Never from the kind of
device, never from the orientation.

| Width class | Width in units | Typical |
|---|---|---|
| Compact | below 600 | a phone held upright, a narrow window |
| Medium | 600 to 839 | a phone on its side, a tablet upright |
| Expanded | 840 and above | a desktop window, a tablet on its side |

| Height class | Height in units |
|---|---|
| Short | below 480 |
| Regular | 480 and above |

- `ui::width_class()` and `ui::height_class()` give them; the view is built again when one
  changes. **Today.**
- Width decides the layout. Height only takes things away: a short window shows one pane and
  no bottom bar taller than it must be.
- Every program works at **360×288 units**. That is the smallest window there is.
- The card in the assistant's conversation (`ui::embedded()`) is a third form of a program,
  beside these: a fixed, compact view. It is not a size class. **Today.**

### Adaptive patterns

Use these and no others, so that every program changes shape the same way.

| Pattern | Expanded | Medium | Compact |
|---|---|---|---|
| List and detail | Two panes; the list is 240 to 320 units | Two panes if regular height, else as compact | One pane: the list, then the detail pushed over it with a Back control |
| Places (a program's top-level sections) | Sidebar | Narrow rail of icons | Bar at the bottom, five places at most |
| Supporting pane | Beside the content, trailing | Beside or below | A sheet from the bottom |
| Dialog | Centred, 320 to 560 wide | Centred | A sheet from the bottom, full width |
| Grid of things | As many columns as fit at 160 minimum | The same | One or two columns |
| Reading text, forms | Clamped to 640 wide, centred | Clamped | Full width, 16 margin |
| Toolbar actions | In the title bar, trailing | The same | The primary one stays; the rest go to a bar at the bottom or a menu |

- When a window narrows from two panes to one, it shows the detail the user was looking at.
  When it widens, the list marks which item is shown.
- State survives every change of class: scroll position, selection, text being typed.
- `apps/bin/files` is the worked example of list and detail. **Today**; the other patterns
  are **gaps** in the toolkit (no sheet, rail, bottom bar, clamp or wrapping grid yet).

## The shell

The shell reads the size class of the **screen**.

| | Compact, medium or short screen | Expanded screen of regular height |
|---|---|---|
| Home | The assistant, filling the screen | The assistant, a panel docked at the leading edge, 360 to 440 wide |
| Programs | Fill the screen below the status bar | Floating windows in the rest of the screen |
| Top | Status bar: time, state | Top bar: Jarvis, the open windows by name, time |
| Getting home | The handle | The panel is always there |
| Switching | Swipe along the handle | Click the window, or its name in the top bar |
| Window controls | None; a program is closed from the switcher | Title bar, trailing: Hide, Fill, Close. Edges and corners resize |

- On a medium screen the assistant may open as a panel over the program.
- A window's name in the top bar shows its state by shape as well as tone: lit for the one
  in front, quiet for one behind, an outline for one put away. Clicking it brings the window
  to the front; clicking the one in front puts it away.
- A floating window is resized from a band 6 units wide just outside its edge, where the
  pointer becomes a two-headed arrow. It gets no smaller than 360×288 and stays on the screen.
- Fill makes a window take the screen below the bar; the same button makes it float again,
  where and as large as it was. Where every window fills the screen, the button is left out.
- A floating window is told how much room the screen has and takes no more; when the screen
  changes under it, it is fitted again and kept on the screen.
- **The handle** is a bar at the bottom edge, 20 units tall, with a 4-unit pill drawn in it.
  Swipe up: home. Swipe along it: the previous or next program. Tap: home. A swipe in from a
  side edge: back. The top and bottom edges belong to the shell; programs do not put
  gestures there.
- A card can be moved out of the conversation and becomes a window (expanded) or the
  fullscreen program (compact).
- A phone connected to a monitor needs no mode: each screen has its own size class.
- Programs are told the **insets**: the parts of their window covered by the status bar, the
  handle, the on-screen keyboard or a cutout. Controls stay out of them; backgrounds run
  under them.

**Today:** the top bar with its window names, floating windows fitted to the screen, resized, hidden and filled, the programs menu, cards
moving to the desktop, and programs filling a screen that is not expanded or is short. **Gaps:** the docked panel, the handle and its
gestures, the switcher, insets, the on-screen keyboard.

## Colour

Programs use **roles**, never a ramp step. The roles have a value per theme.

| Role | Dark | Light | For |
|---|---|---|---|
| `SURFACE_0` | zinc-950 | zinc-50 | The window and the desktop |
| `SURFACE_1` | zinc-900 | zinc-100 | Panels, cards, bars, sidebars |
| `SURFACE_2` | zinc-800 | zinc-200 | Controls on a panel; a hovered row |
| `SURFACE_3` | zinc-700 | zinc-300 | A hovered or pressed control; nothing else |
| `TEXT` | zinc-50 | zinc-950 | Text |
| `TEXT_MUTED` | zinc-400 | zinc-600 | Secondary text; not on `SURFACE_3` |
| `OUTLINE` | zinc-500 | zinc-500 | The edge of an input field; dividers that must be seen |
| `ACCENT` | blue-600 | blue-600 | Fill of the primary action; selection |
| `ON_ACCENT` | white | white | Text on `ACCENT` or `DANGER` |
| `ACCENT_TEXT` | blue-400 | blue-700 | Links, the focus ring, accent-coloured text |
| `DANGER` | red-600 | red-600 | Fill of a destructive action |
| `DANGER_TEXT` | red-400 | red-800 | Error text |
| `SUCCESS_TEXT` | green-400 | green-800 | Success text |
| `WARNING_TEXT` | amber-400 | amber-800 | Warning text |

- **Depth is tone.** A thing that lies on another takes the next surface. No borders between
  surfaces, and a shadow only under what floats over other content: windows, menus, sheets.
- An input field keeps an `OUTLINE` edge. Neighbouring surfaces differ by less than 1.5:1,
  which is enough to group things and not enough to show where a field is.
- **Contrast.** Text 4.5:1 against its surface; text of 24 units and above, and the parts of
  a control one must see to use it, 3:1. Every pairing in the table meets this on surfaces 0
  to 2. Muted, accent and status text do not go on `SURFACE_3`.
- **Colour is never the only sign.** An error has words or an icon, a selected row has a
  mark or a weight, a chart has labels.
- Red is for destruction and errors. Accent is for the one primary action and for selection.
- **High contrast** is a third theme: surfaces 0 and 1 only, an `OUTLINE` edge on every
  control, `TEXT_MUTED` equal to `TEXT`.
- The theme follows one system setting and changes while programs run.

**Today:** dark only, as constants. `BACKGROUND`, `SURFACE`, `SURFACE_HOVER` are surfaces 0, 1
and 2; `BORDER` draws hairlines the tonal model does not have. `ACCENT` is blue-500, on which
white text reaches 3.7:1 and fails; blue-600 reaches 5.2:1. Programs use `RED[4]`, `GREEN[4]`
and the like directly. **Gaps:** the role table as runtime themes, light, high contrast.

## Type

One family for the interface, Inter, and one monospaced, DejaVu Sans Mono. Two weights:
regular and semibold. No italics, no capitals for emphasis, no light weights.

| Role | Token | Size | Line height | Weight | For |
|---|---|---|---|---|---|
| Display | `DISPLAY` | 36 | 1.2 | Semibold | One large figure: a time, a temperature, a result |
| Headline | `HEADLINE` | 24 | 1.3 | Semibold | The title of a page or an empty state |
| Title | `TITLE` | 16 | 1.4 | Semibold | Section headings, window titles |
| Body | `BODY` | 14 | 1.4 | Regular | Everything else |
| Label | `LABEL` | 12 | 1.4 | Regular | Captions, metadata; never the only way to learn something |

- Semibold body is for a control's label and for the selected item.
- Sizes are in units and are multiplied by the text size setting.
- Lines of running text are 45 to 85 characters; clamp the column, not the font.
- Numbers that change in place (a clock, a counter) use tabular figures.
- Line height is a property of the script as well as the role: see [Languages](#languages).

**Today:** the five sizes and both weights; every line height is 1.4 (1.3 monospaced).
**Gaps:** per-role line height, tabular figures, the text size setting.

## Space and shape

| Token | Units | For |
|---|---|---|
| `SPACE_1` | 4 | Between an icon and its label |
| `SPACE_2` | 8 | Between related controls; padding inside a control |
| `SPACE_3` | 12 | Between a label and its field; padding inside a row |
| `SPACE_4` | 16 | The margin of a compact window; between groups |
| `SPACE_6` | 24 | The margin of a medium or expanded window |
| `SPACE_8` | 32 | Between sections |

| Token | Units | For |
|---|---|---|
| `RADIUS_SMALL` | 6 | Controls, rows |
| `RADIUS_WINDOW` | 8 | Windows |
| `RADIUS_PANEL` | 12 | Cards, panels, menus, sheets |
| `RADIUS_PILL` | 999 | Pills, the handle, round buttons |

- A thing inside a rounded thing has a smaller radius than it, never a larger one.
- A window that fills the screen has square corners.
- Widths are not fixed where a label sets them: a control is as wide as its text plus
  padding, and a column is as wide as its longest entry or a share of the window.

**Today:** all tokens. Fixed pixel widths remain in program layouts (files, archives).

## Controls

Two densities. The toolkit chooses; a program never does.

| | Pointer density | Touch density |
|---|---|---|
| When | A mouse or trackpad was used last | A finger was used last |
| Control height | 36 | 44 |
| List row | 36 | 52 |
| Smallest target | 24×24 | 44×44 |
| Gap between targets | 4 | 8 |

A target may be larger than what is drawn: a 20-unit icon button still answers over 44.

States, the same for every control:

| State | Sign |
|---|---|
| Hover (pointer only) | The next surface |
| Pressed | The surface after that; no movement |
| Focused by keyboard | A 2-unit ring in `ACCENT_TEXT`, 2 units outside the control |
| Selected | `ACCENT` at low opacity behind it, and semibold text or a mark |
| Disabled | `TEXT_MUTED` text; does not react; still readable |
| Busy | The label stays; a progress sign joins it after one second |

Kinds of button:

| Kind | Looks | Use |
|---|---|---|
| Primary | `ACCENT` fill | The one action a view is for. One per view at most |
| Regular | `SURFACE_2` fill | Everything else |
| Subtle | No fill until hovered | Actions in a toolbar or a row |
| Danger | `DANGER` fill | Destroying something that cannot be undone |

- In a dialog, the affirmative button is last (trailing), Cancel before it. Return presses
  the affirmative button unless it is a Danger button. Esc cancels.
- Nothing appears only on hover. What hover shows, a touch user and a keyboard user must
  reach another way.
- A secondary click and a long press open the same menu. It holds nothing that cannot be
  reached elsewhere.
- No double click as the only way to do something.

**Today:** the four kinds; hover, pressed and selected; one density, with buttons 36 tall and
menu rows 52. **Gaps:** touch input and with it the second density; the focus ring; Tab
traversal; menus and popups; checkbox, switch, slider, tabs, dialog, sheet, tooltip.

## Input

| | Pointer | Keyboard | Touch |
|---|---|---|---|
| Activate | Click | Return or Space on the focused control | Tap |
| More actions | Secondary click | Menu key, Shift+F10 | Long press |
| Scroll | Wheel, two fingers | Arrows, Page Up and Down, Home, End | Drag |
| Back | Back control | Esc, Alt+Left | Back control, swipe from a side edge |
| Move focus | | Tab, Shift+Tab; arrows inside a group | |

- Everything can be done with the keyboard alone. Tab order follows reading order.
- Super belongs to the shell: alone it opens the programs menu; Super and drag moves a
  window; Super with `=`, `-` and `0` changes the scale (a stand-in until there is a
  setting). Programs do not use Super.
- Standard shortcuts mean the same everywhere: Ctrl+C, X, V, Z, A, F, W, Q.
- Text in the interface does not name a device: "choose", not "click" or "tap".
- When the on-screen keyboard opens, the focused field scrolls into what is left of the
  window.

**Today:** pointer (left button, vertical wheel) and keyboard, with a fixed US layout.
**Gaps:** touch, long press, gestures, the on-screen keyboard, Tab, keyboard layouts,
key repeat in the toolkit, the clipboard.

## Icons

- Interface icons are single-colour outlines drawn as vector paths and take the colour of the
  text beside them. Filled only to show the selected state.
- Drawn on a 20-unit square with a 1.5-unit stroke; shown at 16, 20 or 24.
- An icon alone is a control only where its meaning is beyond doubt (close, back, search,
  add, more). It then has a name for the screen reader and a tooltip.
- Icons that point somewhere (back, forward, a disclosure arrow) mirror in right-to-left
  languages. Icons of real things (a clock, a tick) do not.
- No text inside an icon.

**Today:** no icon set. The weather program draws its own; the programs menu shows letter
badges. **Gaps:** the set, and a decision on what a program's own icon is (see
[Open questions](#open-questions)).

## Motion

| Token | Duration | For |
|---|---|---|
| `MOTION_FAST` | 100 ms | A change of state: hover, press, a switch |
| `MOTION_BASE` | 200 ms | Something appearing or leaving: a menu, a sheet, a message |
| `MOTION_SLOW` | 300 ms | Something that takes over the screen: a program opening, going home |

- One curve, fast at the start and settling: cubic-bezier(0.2, 0, 0, 1).
- Motion says where a thing came from or went. Nothing moves to decorate.
- A gesture drives its own motion: the sheet follows the finger, and the curve only finishes
  what the finger let go of.
- **Reduce motion** is a setting. With it on, movement becomes a 100 ms fade.
- The phone draws on the processor. Animate position and opacity of whole surfaces; do not
  animate blur, shadow or layout.

**Today:** no animation. **Gap:** all of it.

## Languages

Jarvis is written to be translated, even while it speaks one language.

- **Layout has a leading and a trailing side**, not a left and a right. In Arabic, Hebrew and
  Persian the leading side is the right: sidebars, the docked assistant, the order of a row,
  text alignment and the back gesture all mirror. Clocks, media controls, charts with a time
  axis and telephone numbers do not.
- **Text grows.** A translation may be half as long again as the English, and a short label
  twice as long. No label has a fixed width. A row of buttons that no longer fits stacks, with
  the affirmative button first.
- **Never cut a label.** Wrap it. Only what the user wrote or named (a file name, a title)
  may be shortened with "…", and then the whole of it is reachable.
- **Scripts differ in height.** Line height is 1.4 for Latin, Greek and Cyrillic and 1.5 or
  more for scripts with tall or stacked marks (Arabic, Devanagari, Thai). The font stack names
  a fallback per script; a control's height is a minimum, never a fixed height.
- **Whole sentences.** A message is one string with named places for what varies. Never join
  fragments, never build a plural by adding a letter: languages have between one and six
  plural forms, and word order differs.
- **Region is not language.** Dates, times, numbers, units, the first day of the week and
  paper sizes follow the region setting. Nothing is formatted by hand.
- **No meaning in a letter or a gesture of the hand.** No "Y/N" keys, no icons of text, no
  colours whose meaning is local.
- **Shortcuts are by key meaning**, so they hold on every keyboard layout.
- **Sort and search** by the rules of the language, not by code point.
- **The language can change while programs run**, and with it the direction. What was already
  said stays as it was: the assistant's earlier answers, a terminal's output.
- Sentence case helps here: most languages have no title case to translate into.

**Today:** none of it. Strings are English literals, the clock shows UTC, the fonts cover
Latin, Greek and Cyrillic, and the toolkit's rows run left to right. **Gaps:** a string
catalogue, leading and trailing in the toolkit, fallback fonts, region formats.

## Writing

- **British English** in the source strings. **Sentence case** everywhere: "Move to desktop",
  "Empty the bin". Names keep their capitals.
- **Buttons are verbs that say what happens**: "Delete 3 files", "Save", "Try again". Never
  "OK", "Yes" or "No".
- "…" (one character) ends a label that opens something asking for more before it acts.
- No full stop on a label, a button, a heading or a single-sentence message.
- Plain and short. No "please", no "sorry", no "oops", no exclamation marks. Say "you" only
  where a sentence needs it.
- **An error says what happened and what to do**, next to where it happened: "This folder
  cannot be read. Check its permissions". It does not blame, and it does not show a code
  without words.
- No message for a success the user can see.
- **An empty view says why it is empty and offers the first action.**
- Anything longer than a second shows that it is working. Anything longer than ten says how
  far it is.
- The assistant speaks in the same voice as the rest of the system.

## Accessibility

- Contrast as under [Colour](#colour); never colour alone.
- Keyboard for everything; focus always visible, and different from selection.
- Targets as under [Controls](#controls).
- Text size up to 2.0 without loss; reduce motion; high contrast.
- Every control has a name and a role a screen reader can be told. An icon-only control has a
  written name.
- Nothing flashes more than three times a second. Nothing times out without warning.

**Today:** none of the machinery. **Gaps:** focus, the settings, an accessibility tree.

## Checklist for a program

1. It works at 360×288 units and at 1920×1080.
2. It chooses its layout from `ui::width_class()` and uses only the adaptive patterns.
3. It has a card form if the assistant can show it.
4. It holds at scale 1, 1.5 and 2, and when the scale changes while it runs.
5. Every colour is a role, every size a token.
6. Every action can be reached by pointer, by keyboard and by touch.
7. One primary action per view. Destructive actions can be undone, or ask.
8. No fixed-width label; every string is whole; nothing reads left or right.
9. Sentence case; buttons are verbs.
10. Empty, busy and error states are designed, not left over.

## Gaps

In the order the work depends on. Earlier entries unblock later ones.

| # | Gap | Unblocks |
|---|---|---|
| 1 | Colour roles as runtime themes; tonal surfaces; `ACCENT` to blue-600; status roles | Light, high contrast |
| 2 | Light theme and high contrast, with a system setting | |
| 3 | Leading and trailing in the toolkit; min and max sizes; wrapping | Mirroring, adaptive patterns |
| 4 | Toolkit pieces for the patterns: sheet, clamp, rail, bottom bar, wrapping grid, dialog | Converting programs |
| 5 | Convert the remaining programs to size classes: archives, processes, weather, terminal, assistant | A usable compact screen |
| 6 | Focus ring and Tab traversal | Keyboard-only use |
| 7 | Touch input (`wl_touch`), long press, the touch density | The phone |
| 8 | Compact shell: handle, gestures, switcher, status bar, insets | The phone |
| 9 | On-screen keyboard | The phone |
| 10 | Docked assistant panel on expanded screens | Home at every size |
| 11 | A settings surface and assistant tools for scale, theme, text size, language, region (Settings has the scale and thumbnails) | Replaces the Super shortcuts |
| 12 | String catalogue, runtime language change, region formats | Translation |
| 13 | Fallback fonts per script; per-script line height | Non-Latin languages |
| 14 | Keyboard layouts (US, German and UK in Settings; more layouts, dead keys, the keymap sent to other programs) | Non-US keyboards |
| 15 | Icon set | Rails, toolbars, compact title bars |
| 16 | Motion, with reduce motion | |
| 17 | Accessibility tree and a screen reader | |

## Open questions

- What a program's own icon is: a free shape, or a shape the system masks. Until decided, the
  letter badge stays.
- Whether the docked assistant panel can be hidden on an expanded screen, and how it comes
  back.
- The scale a screen starts with when nothing says: from its physical size if the hardware
  reports one, otherwise 1.
