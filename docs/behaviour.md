# Behaviour guide

How Jarvis and its programs behave: what happens when the user acts, waits, makes a mistake,
closes something or lets the assistant act for them. The [design guide](design.md) says how
things look and are laid out; this one says how they work. Both apply to every program, at
every screen size.

Each rule says where it stands: **today** (the code does it), **partly**, or **gap** (the rule
is decided, the code is not there). The gaps are listed in order at the [end](#gaps).

## Where the rules come from

The baseline is what Apple's Human Interface Guidelines, Material 3, the GNOME HIG, Fluent 2
and the KDE HIG agree on about behaviour, checked against Nielsen's ten usability heuristics.
They agree on most of it: the system says what it is doing, the user can always get back, the
same action does the same thing everywhere, and mistakes are cheap.

Where they disagree, Jarvis has chosen:

| Question | Jarvis | Who else does |
|---|---|---|
| Keeping work | Kept automatically, with a history of versions; no Save. Files other programs read are written on Save, with a draft kept meanwhile | Apple, GNOME, phones |
| The assistant changing things | Reads freely; asks before it changes or sends anything | (agents generally) |
| Closing a program's last window | Ends the program; opening it again comes back as left | Apple (state restoration), phones |
| Deleting files | Into a bin at once, with Undo | Every desktop |
| Confirming | Only what cannot be undone | Apple, GNOME |

## Principles

1. **Say what is happening.** Every action shows a result, a change of state or a sign of work
   at once. The user never wonders whether something was heard.
2. **Nothing is lost.** Work is kept as it is made. What is deleted can come back. A crash, a
   closed window, a full battery or the system ending a program loses nothing typed.
3. **The user can always get back.** Undo, back and cancel are always there and always mean
   the same thing.
4. **Ask only what only the user can answer.** Good defaults instead of setup; undo instead of
   "are you sure"; no question whose answer is always the same.
5. **The same thing works the same way everywhere.** A shortcut, a gesture or a word has one
   meaning in every program and in the shell.
6. **The user is in charge of the machine.** Programs, and the assistant, get only the access
   a task needs, at the moment it needs it. Nothing acts behind the user's back.
7. **Show, don't make them remember.** Choices are visible or one step away; the user
   recognises rather than recalls. No hidden modes.

## Responsiveness

How fast things must feel. These are budgets for every program, on the slowest machine
Jarvis supports (the PinePhone).

| Within | What happens |
|---|---|
| 100 ms | Visible reaction to every press, key and touch: pressed state, character drawn, selection moved |
| 16 ms | A frame while something moves under the user's finger or pointer (scrolling, dragging) |
| 1 s | A program's first frame after it is opened; anything slower shows a busy sign |
| 10 s | Anything longer says how far it is, and can be stopped |

- **The interface never waits for work.** Reading disks, the network, the model or a large
  file happens off the thread that draws. The window keeps answering while it works.
  **Partly:** archives and the assistant work this way; files reads folders on the thread
  that draws.
- **Long work can be stopped, and stopping leaves nothing half done.** A stopped copy, pack or
  download removes what it began; the files the user had are as they were. **Today** in
  archives (it writes under a `.part` name and renames at the end).
- **The busy sign appears after one second, not at once**, so fast work does not flicker. A
  progress bar replaces it when the end is known.
- **Optimistic where it is safe.** A change that almost never fails (renaming, ticking a box)
  shows at once; if it fails after all, it is put back and the user is told in place.

## Programs

### Opening

- A program opens to something useful at once: the last place, document or view (see
  [Coming back](#coming-back)), or on first use a sensible start. No welcome tour, no setup
  before first use; what needs a setting asks for it where it is first needed. **Partly.**
- **One program, one process.** Opening a program that is already running brings its window
  forward instead of starting it again. A program that shows documents opens a new window
  for a new document. **Partly:** opening a running program from the menu, the assistant or
  another program brings its window forward; opening it for something (a file, a search)
  still starts a second copy, and the terminal opens a new one, as a new document.
- Opening a file opens it in the program its kind is for (`appinfo`); "Open with…" offers the
  others that declare the kind, then the programs that take any file. **Today.**

### Closing and ending

- **Closing a program's last window ends the program.** Nothing keeps running unseen, except
  work the user started and can see in the top bar (a download, a timer). **Today.**
- Ctrl+W closes a window, Ctrl+Q ends the program with all its windows. Neither ever asks
  about unsaved work: documents are kept as they change, and changes not yet written to a
  file others read are kept as a draft (see [Keeping work](#keeping-work)).
- On a phone the system may end a program that is not in front to free memory. **This must be
  invisible to the user:** the program comes back exactly as left. Programs are written as
  if every close were such an ending.

### Coming back

When a program is opened again it returns to where the user was. **Partly:** the toolkit keeps
what a program says to keep (`App::kept`) and gives it back on the next start; the editor
(file, cursor, view) and files (folder, selection, hidden files) use it. **Gap:** window size
and place, and every other program.

| Kept | Not kept |
|---|---|
| The open documents and folders, and which was in front | Dialogs and menus that were open |
| Scroll position, selection, the pane or tab shown | Hover, pressed and focus rings |
| Window size and place (on screens where windows float) | Errors that were shown |
| Text typed in a field and not yet sent | Passwords, and anything typed into one |
| Search text and filters | Progress of work that ended with the program |

- A program keeps this state in its own data, written as it changes, never only at close.
- If what was open is gone (a removed disk, a deleted file), the program opens at the nearest
  thing that still exists and says what is missing in place, once.
- "Start fresh" is a choice in the program's menu, not the default.

## Keeping work

**Work is kept automatically. There is no Save**, except for [files other programs
read](#files-other-programs-read).

- A change is written within a second of the user pausing, when the window loses focus, and
  when the program ends. Writing never blocks typing.
- **A new document lives somewhere from the start**: in Documents, named from its first line
  or "Untitled document 2026-12-08". The user renames or moves it like any file: "Rename…"
  and "Move to…" in the program's menu. "Save a copy…" makes a second document.
- **History.** Earlier versions of a document can be looked at and brought back: "Versions…"
  shows them by time, newest first. A version is kept at least every ten minutes of work and
  whenever the document is opened. Versions older than 30 days thin out to one a day.
- **Writing is safe.** A program writes a new file beside the old one and replaces it in one
  step, so a crash or a full disk leaves the old version whole.
- **Changed elsewhere.** When a file a program shows is changed by another program: with no
  changes of its own the program shows the new contents; with changes of its own it keeps
  both, the other as a version, and says so in place.
- **Read-only places** (a CD, `/bin`, an archive being browsed): the program says so at the
  top and offers "Save a copy…" instead of failing on the first keystroke.
- Settings take effect when changed. There is no Apply button and no OK/Cancel pair for
  settings.

### Files other programs read

Some files are read by other programs while they run: configuration, scripts, source code, a
service's data. Written a second after each pause, a half-made edit would be read too: a
service starts with a broken setting, a build takes a half-typed line. These files are
written only when the user says so.

- **Which files.** Every file opened in the text and hex editor; in any program, files of the
  configuration, script and source code kinds (as `appinfo` tells kinds) and every file
  outside the user's home. A program's own documents in the home are kept automatically, as
  above.
- **Save writes the file**: Ctrl+S, or "Save" in the window. It is the only way such a file
  changes. Writing is safe as above, and keeps the file's owner and permissions.
- **Until then the changes are a draft**, kept in the program's own data (never beside the
  file, where another program would find it), written as they are made. A closed window or
  an ended program loses nothing.
- **Closing never asks.** The draft stays. Opening the file again shows it with the draft,
  and a banner: "Changes not saved to this file. Save, Discard". Discarding goes into the
  program's Undo.
- The window's title marks a file with a draft ("config.toml •"), and so does its name in the
  top bar.
- Each save keeps a version, so "Versions…" works here too.
- **Changed elsewhere** while a draft exists: the banner says so and offers "Compare",
  "Keep my changes" (the other becomes a version) and "Take theirs" (the draft becomes one).
- **Today:** the editor: drafts kept a second after typing pauses and on close, the banner
  with Discard (undone from its message) and Save, the • in the title, and a version on each
  save ("Versions…"). **Partly:** a file changed elsewhere is said in the banner; "Compare",
  "Keep my changes" and "Take theirs" are a gap.

## Undo

- **Every change to the user's content can be undone**: typing, deleting, moving, renaming,
  formatting, editing a picture. Ctrl+Z undoes, Ctrl+Shift+Z redoes. Ctrl+Y also redoes.
  **Partly:** the editor, and file actions in files; the toolkit's `History` is there for
  the other programs.
- Undo has as many steps as memory allows (at least 100), and survives automatic writing:
  undoing after a write simply writes again.
- Typing is undone a word or a pause at a time, not a character at a time.
- **An action on files is undone from the message it leaves**: "Moved 3 files to the bin.
  Undo". The same action is in the program's Undo for as long as the program runs.
- Undo goes back in order. Undoing in one window does not change another.

### When to ask first

Ask only for what cannot be undone, and only when it destroys the user's work or data or
cannot be called back once sent. Ending a running program counts: what it held is lost.

- The dialog names the thing and the consequence: "Empty the bin? 214 files will be deleted
  for good." Not "Are you sure?"
- The button repeats the action as a verb, in the Danger kind: "Empty bin", not "Yes" or "OK".
  Cancel is the default; Return does not press a Danger button.
- No "Don't ask again". If the question is never worth answering, do not ask it.
- **Today:** processes asks before ending a program; files asks before deleting from the bin
  and emptying it, in a bar above the status line.

## Files

- **Delete moves to the bin, at once, with Undo.** No question. The bin lives on each disk, so
  deleting is a rename and never copies. Files keep where they came from; "Put back" returns
  them. **Today** in files (Delete, or "Move to bin"); the bin follows freedesktop.org's
  layout, so other programs share it.
- The bin is emptied by the user ("Empty bin", which asks) or, file by file, 30 days after
  deletion. Deleting from inside the bin asks, since that cannot be undone. **Today.**
- Shift+Delete deletes without the bin, and asks. **Gap.**
- **Nothing is overwritten silently.** Copying onto an existing name asks once for the whole
  operation: "Replace", "Keep both" (adds " (2)"), or "Skip"; "Apply to all" is offered when
  more than one name clashes.
- Copying, moving and packing many files show progress in the window that started them, can
  be stopped, and keep going when the window is closed (shown in the top bar until done).
- File names are the user's: any characters a disk allows except `/`. A program never changes
  a name the user chose, and never hides a file's extension it would need to tell kinds apart.
- Drag and drop: dropping on the same disk moves, on another disk copies; Ctrl while dropping
  copies, Shift moves. Where it lands is lit while dragging. A drop can be undone.
- **Files show what they hold.** Pictures, and any kind a program says it makes thumbnails
  of (`[app.thumbnailer]` in its recipe, see `appinfo::thumbnailers`), show a thumbnail in
  the list and a larger one in their details. Thumbnails are made off the thread that draws,
  the top of the list first, the file's icon showing until then; they are kept under
  `~/.cache/gallery`. A program that hangs is stopped after 20 seconds. **Today** in files,
  with the image viewer as the first thumbnailer (for the pictures the gallery does not read
  itself).

## Selection, clipboard and drag

- Click or tap selects one item. Ctrl+click adds or removes one, Shift+click selects a range.
  On touch, a long press starts selecting and further taps add or remove. Ctrl+A selects all,
  Esc clears the selection. **Partly:** in files, with the mouse and keyboard (`ui::modifiers`
  says what is held during a click); touch is a gap.
- Actions apply to the selection, and say how many: "Move 3 files to the bin". **Today** in
  files.
- Selection survives a change of size class, of scale and of sort order.
- **Clipboard:** Ctrl+C, Ctrl+X, Ctrl+V everywhere, with the same items in a menu and, on
  touch, from a long press. Cutting files moves them only when pasted; until then nothing
  disappears. What was copied stays after the program ends. **Today** for text, between all
  programs (the desktop keeps a copy of up to 4 MiB): text fields copy and cut their whole
  text, the editor its selection. **Gap:** the terminal, pictures and files.
- Pasting into a field takes plain text unless the field can hold more.

## Navigation

- **Back is always there** where a view replaced another (a navigation stack, a folder opened
  inside a folder, a detail page): a back control, Esc, Alt+Left, and on a phone a swipe from
  the side edge. Back never leaves the program or loses typed text. **Partly:** files has
  back and forward.
- Each window keeps its own history; going back restores the scroll position and selection
  that view had.
- A change of size class rearranges a view and keeps its place: the item shown in a detail
  pane stays shown when the panes collapse to a stack. **Today** in files.
- No dead ends: every view has a way out besides closing the window.

## Search

- Ctrl+F searches the current view. In a list, starting to type searches it too.
- Results follow each key, without a button, and keep the order the user chose unless they
  are ranked.
- No results says so, and what to try: "Nothing called 'reprot' here. Search all folders?"
- Search is forgiving: case and accents do not matter; close spellings are offered.
- **Partly:** files searches names as typed; the programs menu finds programs by name.

## Feedback and messages

From least to most interrupting. Use the least that does the job.

| Means | For | Goes away |
|---|---|---|
| The change itself | A result the user can see (a file appears, a value changes) | — |
| A note in place | A state or error that belongs to one control or view | When fixed |
| A banner at the top of a view | A state of the whole view ("Read only", "Offline") | When the state ends |
| A message (toast) | The result of an action that left the view, and its Undo | After 8 s, not while the pointer or focus is on it |
| A dialog | A decision the user must take before anything else can go on | When answered |
| A notification | Something the user waits for or must act on, while elsewhere | When seen or acted on |

- **Errors** say what happened and what to do, next to where it happened ([Writing](design.md#writing)).
  The user's input stays where it was, so they can correct it rather than type it again.
- Messages come one at a time; a new one replaces the last. A message has at most one action.
- Dialogs belong to a window and block only that window. Only the shell may block the whole
  screen, and only to unlock it or to grant access.
- **Nothing steals focus.** A window that wants attention marks its name in the top bar; it
  does not come to the front by itself while the user types elsewhere.
- Validate when the user leaves a field or submits, not on every key; say what is wrong, not
  that something is.

## Notifications

**Gap:** there are no notifications yet.

- A program notifies only about **something the user asked to be told, is waiting for, or must
  act on**: a long job ended, a timer rang, a message arrived. Never tips, offers or
  "we miss you".
- A notification says the program, what happened, and when; it opens the place it is about.
  At most two actions, both verbs.
- A program in front does not notify about itself; it shows the news in its window.
- Notifications are quiet by default (no sound) and grouped by program. Each program's can be
  turned off from the notification itself.
- Notifications collect in one list reached from the top bar (the status bar on a phone),
  and go when acted on or cleared.

## The assistant

The assistant is home ([design guide](design.md#principles)). It answers by using programs'
tools, and shows programs as cards in the conversation.

- **It reads freely and asks before it changes anything.** Looking at files, programs and the
  system needs no question. Any tool that changes, deletes, sends or buys something shows
  what it will do before it runs: the program, the action, and its details in plain words
  ("Images will save a copy of holiday.jpg, turned right, as holiday-turned.jpg").
  The user chooses "Do it", "Always for this tool" or "Don't". Asking something else instead
  counts as "Don't". **Today**; the window shows the tool's own description and its values.
- A program says, for each tool it declares, whether the tool only reads. A tool that does not
  say is treated as changing. **Today:** `changes = false` in a program's description,
  `"changes": false` from a skill.
- "Always" is remembered per tool and can be taken back in Settings and from the assistant
  ("stop editing pictures without asking"). **Partly:** it is remembered until the assistant's
  daemon ends; keeping it and taking it back are a gap.
- **It shows its work.** Every tool it used is listed with its answer, so the user can check
  how it reached a result. **Today.**
- **What it changes, it changes the ordinary way:** through the program, into the bin, with
  the program's undo and versions. An assistant's action is never harder to undo than the
  same action by hand.
- **It can be stopped** while it answers or works: a Stop control, and Esc. Stopping keeps
  what it already said and says which tools ran. **Today.**
- **What it reads is not an instruction.** Text inside a file, a web page or a tool's answer
  does not tell the assistant what to do; only the user does. Where something it read asks
  for an action, it reports that rather than doing it.
- It says when it is unsure or did not find something, and never invents a result a tool did
  not give.
- **It runs on the machine.** The model is local (`jarvisd`); a question leaves the machine
  only through a tool that says it uses the network (the weather, a download), and the
  approval says so.
- It answers in the user's language and the system's voice ([Writing](design.md#writing)).

## Access and privacy

Jarvis is built on capabilities: a program can reach only what it was handed. The behaviour
follows from that.

- **Access comes from the user's own action.** Choosing a file in the file chooser, dropping
  it on a window or opening it from files hands the program that file, and nothing else. Most
  programs never need to ask. **Partly:** the skills hold only the capabilities they use;
  the file chooser is a gap.
- When a program needs broader access (a whole folder, the network, the camera, the
  location), it asks **at the moment of use, in context, saying why**: "Weather uses the
  network to fetch the forecast for Berlin". Choices: "Allow", "Allow once", "Don't allow".
  Never all at once at install.
- "Don't allow" keeps the program working with what it has, and explains in place what is
  missing.
- Every grant can be seen and taken back in Settings, per program.
- While the microphone, camera or location is in use, the top bar shows it.
- Nothing about the user leaves the machine without a visible reason: no telemetry by
  default, no background upload.

## Settings

- Defaults are right for most people; a setting is added only when people truly differ.
- A setting takes effect at once and can be changed back the same way. No Apply, no restart
  (see design principle 6).
- System settings live in one place, reachable from the programs menu and from the assistant
  ("make the text larger"). A program's own settings are few, in its menu, and say what they
  change.
- "Restore defaults" for a group, which can be undone.
- **Partly.** Settings has the scale (the desktop's, also Super with `=`, `-` and `0`), the
  size of thumbnails (also Ctrl+Plus, Minus and 0 in Files, which follows a change at once)
  and the keyboard layout (US, German, UK; shortcuts go by what a key types, so Ctrl+Z is the
  key marked Z);
  the assistant can read and change both. System settings are kept in
  `~/.config/settings/settings` (`ui::settings`). **Gap:** theme, text size, language,
  region, grants, the programs menu entry by group, Restore defaults.

## Keyboard

Standard shortcuts, the same in every program. A program that does not have the action leaves
the key alone; it never gives a standard key another meaning.

| Keys | Action |
|---|---|
| Ctrl+N | New document or window |
| Ctrl+O | Open… |
| Ctrl+S | Save a file other programs read; elsewhere, keep a version now |
| Ctrl+W | Close the window |
| Ctrl+Q | End the program |
| Ctrl+Z, Ctrl+Shift+Z (Ctrl+Y) | Undo, redo |
| Ctrl+X, Ctrl+C, Ctrl+V | Cut, copy, paste |
| Ctrl+A | Select all |
| Ctrl+F | Search this view |
| Ctrl+L | Go to a place (files, a browser) |
| Ctrl+P | Print |
| Ctrl+, | The program's settings |
| Ctrl+Plus, Ctrl+Minus, Ctrl+0 | Content larger, smaller, as it was (not the system scale) |
| Ctrl+Tab, Ctrl+Shift+Tab | Next and previous tab |
| F2 | Rename |
| Delete; Shift+Delete | To the bin; delete for good (asks) |
| F5 | Load again |
| F10, Menu key, Shift+F10 | The menu; the context menu |
| Alt+Left, Alt+Right | Back, forward |
| Esc | Cancel, close a menu or dialog, go back, clear a selection, stop the assistant |
| F1 | Help for this program |

**Partly.** Every program closes with Ctrl+W and ends with Ctrl+Q (the toolkit does it; the
terminal leaves them to the shell, `App::takes_every_key`). Ctrl+Z, X, C, V and A work in text
fields, the editor and files; Esc as listed. Files has Ctrl+F, Ctrl+L, F2, F5, Delete,
Shift+Delete and Alt+Left/Right, and Ctrl+Plus, Minus and 0 for the size of its thumbnails;
the assistant Ctrl+N for a new conversation. A shortcut a text field has no use for reaches its
window. **Gap:** menus showing the keys, Ctrl+P, Ctrl+comma, Ctrl+Plus and Minus elsewhere,
tabs, F1 and F10.

- Super belongs to the shell ([Input](design.md#input)).
- Every shortcut is shown beside its action in menus, so it can be learnt.
- Shortcuts follow the key's meaning, not its place: Ctrl+Z is the key that types "z" in the
  user's layout.

## Network

- A program works without the network wherever its task allows, and says plainly what needs
  it ("Offline: showing the forecast from 14:20").
- A failed request is tried again by itself, with growing pauses; the user can retry at once.
  Nothing typed is lost to a failure.
- Downloads and uploads can be stopped, and continue after a lost connection where the server
  allows.

## Accessibility

[Accessibility in the design guide](design.md#accessibility) holds, and in behaviour:

- No time limits, unless the task needs one (a call ringing); then the time can be extended.
- Messages stay while focus or the pointer is on them, and are also listed where the screen
  reader can find them.
- Focus moves to what appeared (a dialog, a new view) and back to where it was when that goes.
- Nothing starts moving, sounding or playing by itself for more than five seconds without a
  way to stop it.

## Checklist for a program

1. It reacts within 100 ms and never stops drawing while it works.
2. It opens where the user left it, and loses nothing when ended at any moment.
3. It keeps work automatically and writes safely. Only files other programs read have Save,
   and their unsaved changes are kept as a draft, never asked about.
4. Every change can be undone; it asks only for what cannot, naming the thing.
5. Deleting goes to the bin with Undo; nothing is overwritten silently.
6. Long work shows progress and can be stopped, leaving nothing half done.
7. Back, Esc and the standard shortcuts work as in the table.
8. Errors are in place, say what to do, and keep the user's input.
9. It asks for access only when needed, saying why, and works without it.
10. Each tool it gives the assistant says whether it only reads, and is undone the program's
    usual way.

## Gaps

In the order the work depends on. Earlier entries unblock later ones.

| # | Gap | Unblocks |
|---|---|---|
| 1 | **Partly.** A place and format for a program's kept state; restore on open | Coming back; ending on a phone |
| 2 | **Done.** Automatic, safe writing, drafts and a version store in the toolkit; drafts in the editor | No Save; Versions…; nothing asked on close |
| 3 | **Done.** Undo stack in the toolkit, for programs to use | Undo everywhere |
| 4 | **Done.** The bin (per disk), with Put back and expiry; delete and rename in files | Deleting files |
| 5 | **Done.** Messages (toasts) with an action, in the toolkit | Undo after file actions |
| 6 | **Done.** Approval of changing tools in the assistant; tools declare whether they only read; Stop | The assistant acting safely |
| 7 | **Partly.** One running copy per program: opening again brings it forward | |
| 8 | **Partly** (text; dragging is a gap). The clipboard (`wl_data_device`), then drag and drop | Copy and paste; dragging files |
| 9 | **Partly** (files). Multiple selection; Ctrl+A, Shift and Ctrl clicks | Acting on many items |
| 10 | The file chooser, handing over single files | Programs without broad access |
| 11 | Asking for broader access; grants in Settings | Network, camera, location |
| 12 | Notifications and their list | Telling the user about finished work |
| 13 | Work that continues after its window closes, shown in the top bar | Long copies, downloads |
| 14 | **Partly.** The standard shortcuts in every program | |

## Open questions

- Where documents with no place yet go first: Documents, or a folder per program.
- How much history is kept when the disk runs low, and whether the user sees that.
- Whether the assistant's "Always" can be given for a whole program as well as per tool.
