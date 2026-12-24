# Notes and Tasks

Delivered November 2026 (layout A, Focused workspace). Same runtime, database and
identity as the other apps; no worker. The Notes editor is CodeMirror 6 (npm packages
bundled into the client's dist, loaded the first time a note opens). UI rules are in
the [design guide](../design.md).

## Notes

- Notes are Markdown files in a Files folder, like an Obsidian vault: Files ›
  `docs/notes` by default (Notes settings › Notes folder), created on first use.
  Folders inside it are notebooks; hidden names (such as `.obsidian`) are skipped.
  Any editor, WebDAV client or the Files app edits the same files, with Files'
  versions, favorites (the note star), sharing and Deleted files (restore there).
- The list shows each note's title (front-matter `title`, a leading `#` heading,
  else the file name), a plain-text excerpt, edit time and folder. Summaries come
  from the immutable blobs and are cached by blob ID. The library lists up to
  3,000 notes and 5,000 entries, 16 folders deep.
- New notes start as `Untitled.md` and take their first heading as the file name
  when closed. Rename, move between folders, favorite and delete from the row menu.
- The editor (autosave 900 ms after typing stops, with revision checks, tab-local recovery
  drafts, explicit conflicts, Ctrl/Cmd+S, Escape to close) has two modes, remembered per
  session and defaulting to Notes settings › Open notes in (`notesEditorMode`: `write` is
  Live, `preview` is Reading). Live is CodeMirror with Obsidian's live preview
  (`crates/client/editor/notes-editor.js`): the lines the selection touches show their
  Markdown; elsewhere heading, emphasis, highlight, strike, code, quote and link markers hide,
  `[[wikilinks]]` and links show as links (resolved or dashed; Ctrl/Cmd+click, Alt+Enter or
  Ctrl/Cmd+Enter follows), tags are chips, task boxes are checkboxes (click or Ctrl/Cmd+Enter),
  callouts, code blocks, tables and front matter keep their look. CodeMirror's history backs
  Undo/Redo (toolbar and keys); Ctrl/Cmd+B and +I bold and italicize. Reading is the rendered
  preview with references, embeds, hover cards and queries. The Rust side
  (`crates/client/src/workspace/note_editor.rs`) keeps suggestions, the outliner, formatting,
  attachments and saving; offsets cross as UTF-16, line endings stay as written.
- Tabs (`crates/client/src/workspace/note_tabs.rs`): each open note is a tab in the note sheet,
  in one pane or two side by side; the URL's `?note=` is the focused pane's tab. Background tabs
  keep their editor mounted and hidden (text, undo history, scroll), up to 8 editors; older
  clean ones unmount and load again when shown. Closing a tab with unsaved changes uses the
  editor's keep/discard banner. The tab set is remembered per browser tab in sessionStorage
  (`dar.notes-tabs.<user>`) and comes back with a link or reload that names a note. A note is
  open in one tab at most; opening it again shows that tab.
- Canvases (`crates/client/src/workspace/note_canvas/`): `*.canvas` files in the Notes folder use
  JSON Canvas 1.0 (`nodes` of type `text`, `file`, `link`, `group`; `edges` with sides, ends,
  colour and label), preserving unknown fields on save. Canvases list alongside notes (via
  `/api/v1/notes/attachments`), open in the note sheet and tabs (`?note=<id>`), autosave with
  revision checks, and provide pan/zoom, drag/resize/connect, undo/redo, keyboard navigation and
  an accessible card outline.
- Global search finds notes by file name and text; `/api/v1/search` adds the notes a `#tag`
  query names (tags from properties and text, nested tags and prefixes included) and notes whose
  alias matches, from the runtime's notes cache (same rows, no duplicates, eight per group).
  Notes from the earlier database storage
  are copied once into the folder (one folder per notebook; title as a heading,
  tags as front matter, favorites kept); the old copies are left untouched and
  their notebook import/export stays in Notes settings.
- Linked notes, in Obsidian's syntax so a vault opens elsewhere unchanged: `[[note]]`,
  `[[note#heading]]`, `[[note#^block]]`, `[[note|label]]`, `![[embed]]`, relative Markdown links
  (`[x](Other%20note.md)`), `#tags` (nested as `a/b`), YAML properties (`tags`, `aliases`),
  `^block` ids, `> [!type]` callouts, `==highlights==`, `%%comments%%`, tables, footnotes,
  task lists, `$…$`/`$$…$$` math and ```` ```mermaid ```` diagrams. Links resolve by file name
  (the linking note's folder first, then the shortest path) or by path; the shared model is
  `crates/notes` (`dar-notes`).
- Math and diagrams: `$…$` inline math, `$$…$$` display math and ```` ```mermaid ```` fenced
  blocks render in every Markdown preview (Notes Reading mode, embeds, references, Files and
  Mail). KaTeX (MathML output) and Mermaid (`securityLevel: "strict"`, themed from Dar's
  light/dark CSS variables inside a per-diagram shadow root with constructed stylesheets for
  strict CSP) are bundled separately in `crates/client/render/` and loaded lazily only when a
  preview contains math or a diagram; the source stays as the fallback while loading and on error.
- Writing: `[[` suggests notes (title, file name or alias) and `#` suggests tags. The preview
  follows links, creates a missing note on click, filters by a tag and toggles checkboxes in
  the source; Outline jumps to a heading. Below each note: linked references (with the
  linking lines) and, on demand, unlinked references with a Link action.
- Embeds: `![[note]]`, `![[note#heading]]` and `![[note#^block]]` show that part of the note
  in place (read-only, one level deep); `![[photo.png]]`, `![[photo.png|300]]` and
  `![](attachments/photo.png)` show images, audio and video from the Notes folder, and
  other files as links. Pasted or dropped files go to `attachments/` (made on first use)
  and are embedded at the caret.
- `/` at a line start or after a space lists commands (headings, to-do, lists, quote,
  callout, code, table, divider, link, date, time, math) and the notes in `Templates/`;
  a template is inserted with `{{title}}`, `{{date}}` and `{{time}}` filled in and its
  properties dropped. Today opens `Journal/YYYY-MM-DD.md`, made from `Templates/Daily`
  (or `Daily note`, `Journal`) when it exists.
- Outliner keys in lists: Enter continues the list (numbers count up, checkboxes start
  open; Enter on an empty item ends it), Tab and Shift+Tab indent and outdent (outside
  lists Tab moves focus), Alt+Shift+Up/Down move the selected lines.
- Query blocks (` ```query `) list matching notes as a table or list, one condition per
  line: `tag:`, `folder:`, `text:`, `where: field op value` (`= != > < >= <= contains`,
  numbers compared as numbers), `sort:`, `show:`, `view: list`, `limit:` (at most 200).
  Fields are properties plus `title`, `folder`, `path`, `tags` and `modified`. See
  `crates/client/src/workspace/note_query.rs`.
- Base blocks (` ```base `, a `.base` file's YAML from Obsidian Bases) run on the same engine:
  `filters` with `and`/`or`/`not` lists of `file.hasTag(…)`, `file.inFolder(…)`,
  `file.hasProperty(…)`, `x.contains(…)`, comparisons (`== != > < >= <=` against literals),
  `!`, `&&` and `||`; `properties` display names; the first view's `type` (`table`, `list`;
  `cards` shows as a table), `order`, the first `sort` and `limit`. `file.name`, `basename`,
  `path`, `folder`, `tags` and `mtime` map to built-in fields. Formulas, summaries, grouping,
  other functions and other views are left out and named under the results. `.base` files
  themselves are not opened by Notes yet.
- Random note (sidebar) opens any note but the open one and those in `Templates/`.
- Notes settings › Import and export › Import a Logseq graph takes the graph's Markdown files
  (or its folder) and writes notes through the Files API (`crates/notes/src/logseq.rs`):
  pages `a___b.md`/`a%2Fb.md` become `a/b.md`, journals `2026_11_23.md` become
  `Journal/2026-11-23.md`, `((uuid))` becomes `[[Page#^id]]` (the block with `id:: uuid` gets
  a `^id` of the uuid's first hex digits), `{{embed …}}` becomes `![[…]]`, first-block
  `key:: value` page properties become YAML (`tags`, `alias` as `aliases`), `TODO`/`LATER`/`NOW`/
  `DOING`/`WAITING` become `- [ ]` and `DONE` `- [x]`; Logseq's `collapsed::` and `:LOGBOOK:`
  drawers are dropped and the rest is kept as written. `logseq/`, `assets/` and non-Markdown
  files are skipped; nothing is overwritten (a taken name gets ` 2`, and block links follow it).
- Hovering or focusing a resolved link in the preview opens a preview card of that note or
  section after a moment. File options › Copy block link gives the caret's line a `^id`
  (when it has none) and copies `[[note#^id]]`.
- Graph (sidebar): the notes and their links on a canvas (pan, zoom, hover neighbors, a
  text or `#tag` filter, Local graph for the open note) beside a list of the same notes by
  link count; reduced motion lays it out without animating.
- Review (sidebar, with the due count): spaced-repetition flashcards compatible with
  Obsidian's Spaced Repetition plugin — single-line `Question::Answer` (or `:::` reversible),
  multi-line `?` blocks, and Logseq-style `#card` list items with nested answers. Decks come
  from `#flashcards/...` tags or the note's folder; grading (Again/Hard/Good/Easy, keys 1–4,
  Space to reveal) runs the SM-2 variant in `dar-notes` and rewrites only that card's
  `<!--SR:!YYYY-MM-DD,interval,ease-->` comment with revision checks.
- Renaming or moving a note, or renaming a folder, rewrites the links to the affected
  notes in other notes (each write checked against the revision read); a clean open editor
  reloads. The sidebar lists tags.
- APIs: `/api/v1/notes/library` (tree, summaries, tags, aliases and properties; search also matches
  aliases), `/api/v1/notes/backlinks?id=`, `/api/v1/notes/mentions?id=`, `/api/v1/notes/graph`
  (nodes and resolved, deduplicated edges from the cache), `/api/v1/notes/cards` (due and new
  flashcards and per-deck counts from the cache) and `/api/v1/notes/attachments`
  (the folder's other files, `service_notes` operation `attachments`); writes use the
  Files APIs. The runtime caches parsed content by blob ID. A note without a heading
  takes its title from the current filename. Searching does not create a Notes folder.

  The older `/api/v1/notes/notebooks`, `/items` and `/trash` remain for the copy.

## Tasks

- Modular client under `crates/client/src/pim/tasks/` (`model`, `sidebar`, `list`,
  `board`, `inspector`, `settings`, `sync`, `mod`) styled by `crates/client/styles/tasks/tasks.css`.
- Standard VTODO resources in calendar collections, so CalDAV clients and the app
  edit the same records; sharing a list shares its events and tasks.
- Subtasks (no cycles, expandable nested trees in List view and inline checkable
  subtasks in the inspector), title, description, start/due (date-only or zoned),
  priority, status, progress slider, completion time, categories, `LOCATION`, `URL`,
  `X-DAR-STARRED` and `X-DAR-ORDER`.
- Smart views (`Today`, `Next 7 days`, `Inbox`, `Starred`/`Important`, `All tasks`,
  `Completed`) with live sidebar counts and configurable Show/Auto/Hide visibility,
  using the Regional timezone. Three layouts: List (Smart Quick-Add, quick filters,
  bulk actions, due-date sections with 1-click overdue reschedule, collapsible
  Completed drawer), List Board (side-by-side task lists with drag-and-drop moves),
  and Status Kanban (To do / In progress / Completed with drag-and-drop status updates).
- Direct-manipulation right inspector autosaves inline edits; reversible actions
  show a floating Undo toast. Undo checks the revision saved by that action and
  skips tasks changed since then. Tasks settings holds layout/view/sort/quick-add defaults,
  display switches, smart-view visibility, CalDAV sync URL and ICS + Markdown export.
  Markdown export reads all pages and includes nested subtasks. If it cannot get
  a consistent list, it reports an error without downloading a partial file.
- Recurring tasks: completing an occurrence stores a completed exception; the
  series continues. Completing the whole series is explicit. Parent completion
  and deletion ask how to handle children and commit atomically.
- Reminders reuse the Calendar inbox with a live due badge; completion, edits,
  moves and deletion invalidate old reminders.
- APIs: `/api/v1/tasks/lists`, `/items` (with `parentId` and `children` summaries,
  `week`/`starred` views, and `priority`/`manual`/`start` sorts). CalDAV advertises
  VEVENT and VTODO with query, multiget, time ranges and conditional CRUD;
  unsupported filters fail.

## Limits

- 100 collections per owner; searches over 10,000 resources with 200-row pages.
- Notes up to 256 KiB; notebook JSON import/export up to 500 notes / 2 MiB.
- ICS imports up to 2 MiB / 1,000 resources; subtree operations up to 500 records,
  depth 32; recurrence windows one year, 10,000 steps, 2,000 results.
- Trash up to 10,000 entries per instance.
- Moves keep IDs and require the same owner; copies get new IDs.

Verified by the `notes-links`, `notes-graph`, `notes-extras` and `workspace-browser` suites,
the workspace integration and standards tests,
vdirsyncer round trips and forced restart. Backups include note trash.
