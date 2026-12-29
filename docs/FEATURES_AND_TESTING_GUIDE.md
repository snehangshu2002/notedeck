# NoteDeck — Complete Features & Step-by-Step Testing Guide

This guide explains every new feature added in the 6-phase upgrade in simple, everyday language, and walks you through testing each one step by step.

> **Tip:** Make a copy of your `sample-notes` folder before testing if you want to keep the original untouched.

---

## Before You Start: How to Launch NoteDeck

Open a terminal inside the `notedeck/src-tauri` folder and run:

```bash
cargo tauri dev
```

Wait for the NoteDeck window to open, then add or select your test library folder (such as a copy of `sample-notes`).

---

## 1. Safer Library & Automatic Backups (Phase 1)

### What it does
- Your real files (`.md`, `.pdf`, `.tex`, `.xlsx`, etc.) are always the source of truth.
- Your personal data—**manual tags, favorites, companion notes, and PDF highlights**—is automatically backed up into readable files inside your library's `.notedeck/` folder:
  - `.notedeck/meta.json` stores your manual tags, favorites, and custom properties for non-Markdown files.
  - `.notedeck/sidecars/<file>.notes.md` stores companion notes and PDF highlights.
- If the internal search database (`.notedeck/index.db`) is ever deleted, NoteDeck rebuilds it automatically and brings back all your data.
- NoteDeck also reads note properties at the top of Markdown files, links between files, inline `#tags`, LaTeX references, PDF page counts, spreadsheet sheet names, and PowerPoint slide counts.

### How to test it
1. **Add some personal data:**
   - Open any file (for example, a PDF in `Study/`).
   - Add a **manual tag** (like `test-tag`) and mark it as a **Favorite** (star icon).
   - Open the **Notes drawer** on the right side and type a short companion note (for example: `My backup test note`). Save it.
2. **Check the backup files:**
   - Open your library folder in your file manager.
   - Make sure hidden files are shown, then open `.notedeck/`.
   - Confirm `.notedeck/meta.json` exists and contains your `test-tag` and favorite.
   - Confirm `.notedeck/sidecars/` contains a `.notes.md` file with `My backup test note`.
3. **Simulate losing the database:**
   - Close NoteDeck completely.
   - Delete `.notedeck/index.db` (and any `index.db-wal` / `index.db-shm` files if present). **Do NOT delete `meta.json` or `sidecars/`.**
   - Reopen NoteDeck.
4. **Expected result:**
   - [ ] NoteDeck reopens and rebuilds the search index cleanly.
   - [ ] Your `test-tag`, favorite star, and `My backup test note` are all still there.
   - [ ] Your original note files were not modified or lost.

---

## 2. Upgraded Live-Preview Editor (Phase 2)

### What it does
- Replaces the old plain text box with a rich, fast editor for **Markdown, LaTeX, and code files**.
- **Live Preview:** As you write Markdown, headings, bold/italic text, strikethrough, inline code, clickable checkboxes, callout boxes, collapsible toggle sections, tables, and math formulas render nicely right inside the editor. Moving your cursor onto a line reveals the plain Markdown so you can edit it easily.
- **Slash Menu (`/`):** Type `/` at the start of a line or after a space to insert common blocks quickly (headings, checklists, callouts, toggles, tables, math blocks, code blocks, interactive HTML blocks, or file embeds).
- **Wikilink Autocomplete (`[[`):** Type `[[` to search and insert links to any note, PDF, LaTeX file, spreadsheet, or HTML file in your library.
- **View Modes (`Ctrl+E`):** Cycle smoothly between **Live Preview**, **Split Preview**, and **Raw Source**.
- **LaTeX & Code:** Shows line numbers, syntax highlighting, word/line stats, search (`Ctrl+F`), wrap toggle, and error/warning markers.
- **LaTeX suggestions:** `\` suggests commands, environments and the open file's own macros; `\ref{` and `\cite{` suggest its labels and citation keys (not those of `\input` or `.bib` files). `/` at the start of a line or after a space opens a menu of things to insert.
- **PDF to source:** With source and PDF side by side, a click on a word in the PDF goes to it in the source. With only the PDF shown, use `Ctrl+Click`, which works in both. Dragging or double-clicking selects text to copy, and with the source beside the PDF also shows its place there.
- **File outline:** A folding tree of the document's sections with the abstract, the current section marked. `Ctrl+Alt+O` shows or hides it.
- **Shortcuts still work:** `Ctrl+S` saves, `Ctrl+F` searches, autosave and unsaved-dot indicator keep working, and files stay 100% plain Markdown on disk (safe for Git and VS Code).

### How to test it

#### A. Live Preview formatting
1. Create or open a `.md` note and switch to Edit mode.
2. Make sure the editor toolbar shows **Live** mode selected.
3. Paste or type this sample content:

   ```markdown
   ---
   status: todo
   priority: 1
   ---

   # My Test Note

   This is **bold**, *italic*, ~~crossed out~~, and `inline code`.

   - [ ] Buy groceries
   - [x] Finish reading

   > [!NOTE]
   > This is a styled callout box.

   > [!WARNING]
   > Keep an eye on this detail.

   <details>
   <summary>Click to expand</summary>
   Hidden text inside a toggle block.
   </details>

   | Topic | Status |
   | --- | --- |
   | Math | Done |
   | Physics | Reading |

   Inline math: $E = mc^2$

   $$
   \int_0^1 x^2 \, dx = \frac{1}{3}
   $$
   ```

4. Click away from those lines onto another line.
5. **Expected result:**
   - [ ] Headings look larger and bold.
   - [ ] Bold, italic, strikethrough, and inline code look styled without raw `**` or `*` cluttering inactive lines.
   - [ ] Clicking the `- [ ] Buy groceries` checkbox toggles it to checked (and updates the file text underneath).
   - [ ] Callout boxes show styled badges and colored borders.
   - [ ] The `<details>` toggle expands and collapses when clicked.
   - [ ] The table renders cleanly.
   - [ ] Both inline and block math formulas render cleanly.
   - [ ] Clicking back on any line reveals its plain Markdown text.

#### B. Slash Menu (`/`)
1. On a blank line, type `/`.
2. **Expected result:**
   - [ ] A popup menu appears with options like Heading, Checklist, Callout, Toggle, Table, Math Block, Code Block, `html-live` Block, and Cross-Format Embed.
   - [ ] Picking an option inserts the block template cleanly.
3. Now type `/` inside a triple-backtick code block.
   - [ ] The slash menu does **not** pop up inside code blocks.

#### C. Link Autocomplete (`[[`) & Mode Switching (`Ctrl+E`)
1. On a blank line, type `[[` followed by a few letters of another file in your library.
2. Pick a suggestion and press Enter.
3. Click the link while in Live Preview (or `Ctrl+Click` in Raw mode).
   - [ ] The suggestion menu shows matching files (notes, PDFs, LaTeX, spreadsheets, HTML).
   - [ ] Clicking the link opens the target file.
4. Press `Ctrl+E` a few times inside the Markdown editor.
   - [ ] It cycles **Live → Split → Raw → Live** without kicking you out of Edit mode.
5. Press `Ctrl+S` and `Ctrl+F`.
   - [ ] `Ctrl+S` saves cleanly (no double-save).
   - [ ] `Ctrl+F` opens the editor's search bar cleanly (no duplicate find bar).

#### D. LaTeX & Code Editors
1. Open a `.tex` file and a code file (like `.js` or `.py`).
2. **Expected result:**
   - [ ] Both open with line numbers and syntax highlighting.
   - [ ] In LaTeX, the Wrap toggle works and compiling still shows errors/warnings both in Problems and inside the editor.

#### E. LaTeX Suggestions, PDF Clicks & File Outline
1. In a `.tex` file with a few sections and a `\label`, type `\sec` on a new line, then `\ref{`.
   - [ ] The list shows `\section`; `Enter` or `Tab` inserts it.
   - [ ] Inside `\ref{` it lists the labels of this file.
2. Type `/` on an empty line, then `tab`.
   - [ ] The insert menu opens and narrows to the table; `Tab` goes from one field to the next.
   - [ ] `/` after a number, or inside `$…$`, opens nothing.
3. Show source and PDF side by side (`Ctrl+Alt+2`) and click a word in the PDF.
   - [ ] The cursor goes to that word in the source. Selecting text in the PDF with the mouse shows its place too, keeps the selection, and `Ctrl+C` copies it.
4. Show only the PDF (`Ctrl+Alt+3`) and `Ctrl+Click` a word.
   - [ ] The source opens at that word. Double-clicking a word only selects it, and `Ctrl+C` copies it.
5. Look at the outline to the left of the text.
   - [ ] It lists the abstract and all sections, marks the current one, and folds with the arrows.
   - [ ] `Ctrl+Alt+O` hides and shows it.

#### F. Sidebar Tree
1. Open a folder that has files and subfolders in it.
   - [ ] Folders have an icon, a bold name and an arrow on the right that turns when they open.
   - [ ] A line joins the folder with its contents and curves into the last item.

---

## 3. Backlinks, Auto-Updating Links & Knowledge Graph (Phase 3)

### What it does
- **Backlinks Panel:** Shows every file that links to the note or file you currently have open, along with a short preview snippet. Click any item to jump straight to that file.
- **Auto-Updating Links on Rename/Move:** When you rename or move a file or folder, NoteDeck automatically rewrites matching `[[links]]` and `![[embeds]]` across your Markdown notes—while keeping aliases (`|label`) and anchors (`#section`) intact, and leaving code blocks untouched. A toast tells you how many files were updated.
- **Knowledge Graph:** An interactive visual map of how all your files connect (notes, PDFs, LaTeX, spreadsheets, HTML), color-coded by file type.

### How to test it

#### A. Backlinks
1. Create two notes: `Alpha.md` and `Beta.md`.
2. Inside `Beta.md`, write: `See [[Alpha]] for the full summary.` and save.
3. Open `Alpha.md` and open the **Notes drawer** on the right.
4. **Expected result:**
   - [ ] A **Backlinks** section appears showing `Beta.md` with the surrounding sentence snippet.
   - [ ] Clicking it opens `Beta.md`.

#### B. Auto-Updating Links on Rename / Move
1. Rename `Alpha.md` to `Alpha-Renamed.md` from the sidebar.
2. **Expected result:**
   - [ ] A toast notification appears saying links were updated in `1` file.
   - [ ] Open `Beta.md` — `[[Alpha]]` was automatically updated to `[[Alpha-Renamed]]`!
3. Try the same with an alias like `[[Alpha-Renamed|My Summary]]` and move it into a subfolder.
   - [ ] The link path updates while keeping `|My Summary` intact.
   - [ ] Any `[[Alpha-Renamed]]` inside a fenced code block is **not** changed.

#### C. Knowledge Graph
1. Click the **Link Graph** button in the sidebar header.
2. **Expected result:**
   - [ ] A smooth interactive graph opens showing connected files as colored circles (different colors per file type).
   - [ ] Typing in the filter box narrows down matching nodes.
   - [ ] Dragging pans the view; scrolling zooms in and out.
   - [ ] Hovering a node highlights its neighbors and shows a tooltip (name, path, connections, tag count).
   - [ ] Clicking a node opens that file in NoteDeck.

---

## 4. Folder-as-a-Database Views (Phase 4)

### What it does
- Any folder can be viewed in 7 ways: **Files | Table | Gallery | Board | List | Timeline | Chart**.
- **Table:** Shows every file in the folder (Markdown, PDF, LaTeX, Excel, Word, PowerPoint, HTML) with sortable columns and inline editing for tags and properties (like `status`, `priority`, `due`).
- **Gallery:** Displays visual cards with file type badge, tags, properties, and quick file details (page count for PDFs, sheet names for spreadsheets, slide count for presentations).
- For **Markdown notes**, editing a property updates the note's top YAML block cleanly without touching the note body.
- For **non-Markdown files** (PDFs, Excel, etc.), editing a property stores it in `.notedeck/meta.json` so the original binary file is never altered.

### How to test it
1. Click a folder (such as `Study`) in the sidebar.
2. Use the view switcher bar at the top to try each mode:
   - **Table:**
     - [ ] All files in the folder appear with Name, Type, Tags, Modified, and any discovered properties.
     - [ ] Click a column header to sort ascending/descending.
     - [ ] Edit a Markdown note's `status` property inline (e.g., change `todo` to `done`) and press Enter. Open the `.md` file and confirm only the top frontmatter changed—your body text is untouched.
     - [ ] Edit a property on a PDF or Excel file inline. Confirm it persists after refresh without altering the PDF/Excel file.
     - [ ] Click away from an unchanged cell and confirm nothing unnecessarily reloads or saves.
   - **Gallery:**
     - [ ] Cards show file type badges, tags, properties, and metadata counts (pages / sheets / slides).
     - [ ] Clicking any card opens that file.
   - **Subfolders & Filters:**
     - [ ] Toggle the **Subfolders** option and test the extension filter, tag filter, and search box.

---

## 5. Multi-Format Power Features (Phase 5)

### 5A. Interactive `html-live` Blocks

#### What it does
Lets you embed small, interactive offline HTML/JavaScript mini-apps inside a Markdown note. Each block runs inside a locked-down sandbox—it can run its own scripts, but it **cannot** access your files, the rest of NoteDeck, or app commands.

#### How to test it
1. In a Markdown note (Live Preview), insert this block (or use `/` → `html-live` Block):

   ````markdown
   ```html-live
   <button id="b">Clicked 0 times</button>
   <script>
     let n = 0;
     b.onclick = () => b.textContent = "Clicked " + (++n) + " times";
   </script>
   ```
   ````

2. Move your cursor outside the block.
3. **Expected result:**
   - [ ] A live mini-widget appears with an `html-live` header and an **Edit** button.
   - [ ] Clicking the button increments the counter (`Clicked 1 times`, `Clicked 2 times`, etc.).
   - [ ] Clicking **Edit** jumps your cursor back inside the code block so you can tweak it.
   - [ ] Safety check: if a block tries to check `window.__TAURI__`, it is `undefined` (completely blocked).

---

### 5B. Live Cross-Format Embeds (`![[file#fragment]]`)

#### What it does
Lets you embed live pieces of other files inside a Markdown note:
- **Spreadsheet range:** `![[data.xlsx#Sheet1!A1:C4]]` or `![[data.csv#A1:B3]]` → shows a live table pulled straight from the spreadsheet.
- **LaTeX label:** `![[paper.tex#eq:euler]]` or `![[paper.tex#sec:intro]]` → shows the matching equation or section snippet.
- **PDF page or highlight:** `![[paper.pdf#page=2]]` → shows a clickable jump card that opens the PDF right at that page (plus the highlight quote if an annotation ID is included).
- **Local HTML file:** `![[widget.html]]` → renders inside a sandboxed preview box.

#### How to test it
1. Add one or more `![[...]]` lines matching files in your test library (for example, `![[Study/research-paper.pdf#page=1]]` or a CSV/XLSX range in your folder).
2. **Expected result:**
   - [ ] An **Embeds** strip appears beneath the editor showing live rendered previews for each embed.
   - [ ] Clicking a PDF embed jump card opens the PDF directly on that page.
   - [ ] Updating the source CSV/XLSX file refreshes the embedded table when reloaded.
   - [ ] An embedded HTML file displays safely in a sandboxed iframe.

---

### 5C. Non-Destructive PDF Highlighting & Sidecar Sync

#### What it does
Lets you highlight text inside any PDF in **Yellow, Green, Blue, or Pink** and attach a note. The original PDF file is **never modified**—highlights are drawn on top and stay aligned when you zoom or scroll. All highlights are synced into the file's `.notes.md` backup and shown inside the Notes drawer.

#### How to test it
1. Open a PDF in NoteDeck.
2. Select a sentence of text with your mouse.
3. **Expected result:**
   - [ ] A floating highlight toolbar appears with 4 color buttons (**Yellow, Green, Blue, Pink**) and an optional **note** box.
   - [ ] You can click inside the note box and type without the toolbar disappearing.
   - [ ] Clicking a color saves the highlight and immediately draws a translucent highlight overlay on the PDF page.
4. Zoom in and out on the PDF.
   - [ ] The highlight stays aligned over the exact same text.
5. Open the **Notes drawer** on the right.
   - [ ] A **PDF Highlights** section lists your highlight with its color dot, page button (`p. N`), quoted text, color selector, editable note, and delete button.
   - [ ] Scroll to another page, then click the `p. N` button—the PDF jumps straight back to that highlighted page.
   - [ ] Change the highlight's color or note, or delete it.
6. Confirm the original `.pdf` file's modified time/size has **not** changed.

---

### 5D. Spreadsheet-to-LaTeX Table Bridge

#### What it does
- **Copy as LaTeX:** Converts a spreadsheet table into clean, publication-ready LaTeX `booktabs` code (`\toprule`, `\midrule`, `\bottomrule`) with special characters escaped automatically.
- **Refresh Linked Tables (in LaTeX):** If a `.tex` file contains a linked marker block pointing to a spreadsheet range, clicking **Tables** in the LaTeX toolbar updates the table from the spreadsheet and recompiles your PDF.

#### How to test it

**Test 1: Copy as LaTeX**
1. Open any `.xlsx`, `.ods`, or `.csv` file in NoteDeck.
2. Click the **Copy as LaTeX** button in the toolbar.
3. Paste into a text editor or `.tex` note.
4. **Expected result:**
   - [ ] A toast confirms the table was copied.
   - [ ] Pasted text is clean `\begin{tabular}...\toprule...\midrule...\bottomrule\end{tabular}` with characters like `%`, `_`, `&`, `$`, and `#` properly escaped.

**Test 2: Refresh Linked Tables in LaTeX**
1. In a `.tex` file, add:

   ```latex
   % notedeck:table path/to/data.csv#A1:B3
   % notedeck:end
   ```

   *(Replace `path/to/data.csv#A1:B3` with a real spreadsheet/CSV path and range in your library.)*
2. Click the **Tables** button in the LaTeX viewer toolbar.
3. **Expected result:**
   - [ ] NoteDeck fills the LaTeX table between those two comment lines directly from your spreadsheet and triggers a recompile.
   - [ ] If you edit the spreadsheet and click **Tables** again, the LaTeX table updates automatically.

---

## 6. Smart Filtered Search with Direct Jump (Phase 6)

### What it does
Makes `Ctrl+K` search much faster and more precise with clickable filter chips and smart search terms:
- `ext:pdf` / `ext:md` / `ext:tex` / `ext:xlsx` — filter by file type.
- `tag:ml` — filter by tag.
- `folder:Study` — filter to a specific folder.
- `in:note` — search inside your companion notes and PDF highlights.
- `prop:status=todo` — filter by frontmatter/sidecar property.
- You can combine multiple filters together (or use a filter by itself with no search word).
- Clicking a result opens the file and jumps directly to the matching **PDF page**, **line**, or **Notes drawer** (for companion notes & highlights).

### How to test it
1. Press `Ctrl+K` to open Search.
2. **Test the filter chips:**
   - [ ] Click `ext:pdf` chip — only PDF files appear. Click it again to turn it off.
   - [ ] Try `ext:md`, `ext:tex`, `ext:xlsx` chips.
3. **Test companion notes & PDF highlights search:**
   - [ ] Click `in:note` and type a word from a companion note or PDF highlight you created earlier.
   - [ ] Results show matching **PDF Highlights** (with a `highlight p. N` badge) and **Notes** (with a `note` badge).
   - [ ] Click a PDF highlight result — NoteDeck opens the PDF, opens the Notes drawer, and jumps directly to that page.
4. **Test combining filters:**
   - [ ] Type `folder:Study ext:pdf` — only PDFs inside `Study` appear.
   - [ ] Type `prop:status=todo` — only files whose `status` property is `todo` appear.
   - [ ] Type `tag:test-tag` — only files with that tag appear.

---

## 7. Version History

### What it does
- Before NoteDeck changes a file, it keeps the content the file had. It keeps one version before the first save of a session, then at most one every 5 minutes. This covers the editors (Markdown, HTML, text, LaTeX, spreadsheets, notebooks), properties and table edits, link updates after a rename, and companion notes.
- It always keeps a version before a restore, before **Keep mine** in a conflict, and before a git pull, auto-sync or discard. If it cannot, the restore, Keep mine, link update or discard does not happen.
- The history is in the app data folder, not in the library. Identical content is stored once.
- The history follows a file when you rename or move it, also to another library, and comes back with it from the trash.
- **Version history…** (the menu of a file, or the search command "Version history of the open file") lists the versions with date, time, size and reason. Select one to see how it differs from the file now, or its full text.
- **Restore** first keeps the current file, then puts the version back exactly. If the file changed since you compared it, nothing is overwritten. A file that is gone is created again.
- **Save as a copy** writes the version to a new file beside the original, with the version's date in its name. It never overwrites a file.
- The clock button in the notes drawer does the same for the companion note (without Save as a copy).
- **Settings > History** sets how many days (30) and how much space (1 GB) the history may use. 0 means no limit. Click **Apply** to use new limits. NoteDeck asks before it lowers one, then removes the oldest versions at once.

### How to test it
1. Open a Markdown note, change it and save. Open **Version history…** on it.
   - [ ] One version "Before a save" holds the earlier text. Changes are shown in red and green.
2. Click **Restore**.
   - [ ] The editor shows the earlier text. The history now also has "Before a restore" with the text you replaced.
3. Select a version and click **Save as a copy**.
   - [ ] A new file with the date in its name appears in the tree. The original is unchanged.
4. Failure case: open the dialog, change the file in another program, then click **Restore**.
   - [ ] Nothing is overwritten, the dialog says the file changed, and the comparison is updated.
5. With autosave off, type something and restore a version.
   - [ ] NoteDeck asks to save first. Cancel changes nothing.
6. Change a companion note, then click the clock button in the notes drawer and restore.
7. In **Settings > History**, check the line that shows the space in use.

### Known limits
- Changes made by other programs are not versions of their own.
- Spreadsheets other than CSV and TSV, and other files that are not text, have no preview. Restore and Save as a copy work for them.
- A file larger than the whole size limit is not kept. NoteDeck says so once per session. It cannot be discarded in the git panel or saved with Keep mine.
- A companion note emptied within 5 minutes of its last version is not kept again. In co-editing, a partner's last save can be replaced without a version of its own.
- The history of a local library belongs to its folder path: a moved library folder starts a new history.
- After 30 days without use, or with a clock set that far ahead, old versions are removed. If the app is killed between a save and its version, that version is lost.
- A file restored from the trash to another folder, or renamed on an SSH server while the app is closed, does not get its history. A file without history that another program renames onto a path with old history shows that history. Moving a file out of a library that lies inside another library leaves its history, tags and notes behind.
- Git: a push that arrives between the fetch and git's own fetch, staged and then edited text outside the library folder, and a file another program changes in the same moment are not covered.

---

## 8. Crash Recovery

### What it does
- Unsaved content is stored about 3 seconds after you stop typing, and at least every 10 seconds while you type.
- The next start of the main window lists the drafts, with **Restore**, **Compare** and **Discard** for each, and **Decide later**.
- Restore keeps the current file in the version history first. If the file changed meanwhile, you choose **Save as a copy** or **Restore anyway** (spreadsheet cells: copy only).

### How to test it
- [ ] Turn autosave off, type in a note, wait 5 seconds, then kill the app (`kill -9`). Start it: the draft is listed. **Compare** shows your lines; **Restore** puts them in the file.
- [ ] Repeat, but change the file with another program before starting: nothing is overwritten without asking.
- [ ] Repeat with a CSV cell, a notebook cell and a companion note.
- [ ] Type, save (`Ctrl+S`), kill the app: no dialog at the next start.

---

## 9. Daily Note, Templates and Quick Capture

### What it does
- **Today's note** (`Alt+D`, the clock button in the left rail, or `Ctrl+K`) opens `Daily/YYYY-MM-DD.md`, creating it first if needed. It never overwrites a note.
- **Templates** are files in the `Templates` folder (`.md`, `.txt`, `.html`, `.tex`). `{{date}}`, `{{time}}`, `{{title}}` and `{{cursor}}` are filled in; anything else stays as it is.
- **Quick capture** adds `- HH:MM text` to today's note or to an inbox file. Open it with `Ctrl+K` > *Quick capture*, the tray icon, or `notedeck --capture`. `notedeck --capture "text"` adds the line without a window.
- Settings > **Daily notes** sets the library, folder, file name format, templates and where captures go.

### How to test it
1. Press `Alt+D`. With more than one library you are asked which one to use.
   - [ ] `Daily/<today>.md` opens in the editor. Press `Alt+D` again: the same note, unchanged.
2. Create `Templates/Meeting.md` containing `# {{title}}`, `{{date}} {{time}}` and `- {{cursor}}`.
   - [ ] `Ctrl+N` lists *Template: Meeting*; the new note has the values filled in and the cursor after `- `.
   - [ ] In an open note, `Ctrl+K` > *Insert template* inserts it at the cursor (Markdown, text, HTML and LaTeX editors; not notebooks).
3. With today's note open in the editor, turn *Save automatically* off and type without saving. Then run `notedeck --capture "from outside"`.
   - [ ] Both your text and the new line are in the editor, and both are in the file after `Ctrl+S`.
4. Close NoteDeck and run `notedeck --capture "while closed"`.
   - [ ] It prints `Added to Daily/<today>.md` and exits; the line is there.
5. Rename the library folder and capture again.
   - [ ] It says the text is kept (exit code 2). Rename the folder back and start NoteDeck: the line is added.

---

## 10. Exact Search, Find and Replace, Tag Renaming

### Search (`Ctrl+K`)
- `"exact phrase"` finds these whole words in this order; `a OR b`; `-word` or `NOT word`; brackets group: `(a OR b) c`. Operators are in capitals. An unfinished or odd query still gives results.
- Filters count for the whole query and find every match: `ext:`, `tag:`, `folder:"My folder"`, `prop:key=value`, `in:note`, and negated, such as `-tag:old`.
- A list that is cut off ends with the number of matches not shown.
- **Match case** and **Whole word** chips. **Save search** keeps the query with these options; saved searches are listed when you open search (Delete key or button removes one).

### Find and replace in all files (command palette)
- Plain text in Markdown, HTML, LaTeX and text files of one or all local libraries. **Preview** lists every match with a tick box per match and per file. Nothing is changed before you press **Replace**.
- With autosave on, the open file is saved first. With autosave off nothing is saved for you: the preview says which file has unsaved text, and it is skipped until you save it.
- Linked files and folders are not searched; they are listed.
- Files that changed since the preview, have unsaved changes in any window, are read-only, not UTF-8, over 10 MB, or whose content can't be kept in the version history are left alone and listed.
- At most 3000 matches (500 per file) are listed; only listed matches are changed.
- **Undo** (the button says what it undoes) restores the exact earlier bytes of every file that still holds what was written. It is available until the next bulk change or until NoteDeck is closed. After that the earlier contents are in the version history.
- Companion notes and SSH libraries are not included.

### Rename or merge a tag (command palette)
- Front matter (all list and text forms), inline `#tags` and tags added in the app. Nested tags follow (`#work/a` becomes `#job/a`). Renaming to an existing tag merges; front matter and stored tags don't end up with it twice.
- Undo leaves the stored tags of a file alone, and says so, if the file was renamed, moved or deleted, or the new tag was removed from it.
- `#` in code, links, addresses, headings, HTML and math, and a tag written as a YAML alias, is left alone, so such a file may still show the old tag.
- Tags of files that are in the trash keep their old name.

---

## 11. Tasks and Calendar

### What it does
- Lists every `- [ ]` / `- [x]` line of your Markdown notes (not those in code blocks, comments or front matter).
- Dates: due `📅 2026-01-31` or `due:2026-01-31`, scheduled `⏳`, done `✅`. A task without a due date is grouped by its scheduled date. A date that does not exist counts as no date.
- Open with the **Tasks** / **Calendar** buttons on the activity rail, or **Open tasks** / **Open calendar** in `Ctrl+K`. Weeks start on Monday.
- Ticking changes only the `[ ]` of that line (no `✅` date is added or removed, as when ticking in the note). Changing a date rewrites only the due date.
- If NoteDeck cannot be certain which line is meant, it changes nothing and says so.
- SSH libraries: tasks are listed but cannot be changed from these pages.

### How to test it
1. Add a note with `- [ ] today 📅` and today's date, one with a past date, one with a future date, one without, and one `- [x]` line.
   - [ ] Each appears under the matching tab, and the counts are right.
2. **Tick and date:**
   - [ ] Tick a task; open the note: only that line changed.
   - [ ] Click its date, enter another date, save; only the date changed. Enter `2026-02-30`: the dialog says it is not a date.
3. **Open at the line:** click a task's text; the note opens in the editor on that line.
4. **Calendar:** switch Month / Week; tasks sit on their due dates; a day with `Daily/YYYY-MM-DD.md` has a **Daily note** button.

---

## 12. Pictures: Paste and Drop

### What it does
- Pasting a picture, or dropping picture files from the file manager onto an open Markdown note (Live, Split or Source), saves them and inserts `![](...)` links. A paste goes to the cursor, a drop to the drop position (on the preview or toolbar: the cursor). Several pictures are one undo step.
- *Settings, Editor* chooses an `assets` folder next to the note (the default) or beside the note. Existing files are never overwritten (`name (2).png`); a picture already in that folder is reused.
- Companion notes take pictures too. Their links are relative to the folder of the file they belong to; a drop goes to the cursor.
- A drop that mixes pictures with other files, a drop on the reading view, or anywhere else, imports into the library as before.
- Renaming or moving a picture, a note or a folder keeps relative Markdown links working. Web addresses, absolute paths, `data:` links and code are left alone. SSH libraries don't have links updated.

### How to test it
1. Open a note in Live mode, copy a screenshot and press `Ctrl+V`.
   - [ ] The picture appears, the file is in `assets/`, and it shows in the reading view.
2. Drag two pictures with spaces in their names from the file manager onto a line of the note.
   - [ ] The overlay says "Drop to insert into the note", both links are inserted there, and one `Ctrl+Z` removes both.
3. Drag a picture and a text file together onto the note.
   - [ ] Both are imported into the folder; the note does not change.
4. Rename one of the pictures in the sidebar, then move the note into a subfolder.
   - [ ] The links are updated and the pictures still show.

---

## 13. Mermaid Diagrams

### What it does
A code block marked `mermaid` is drawn as a diagram in the reading view, Live, Split and notebook Markdown cells, and follows
the light or dark theme. In Live the source shows while the cursor is in the block. A mistake shows a message and the source;
other diagrams still draw. `/` then "mermaid" inserts a starter. "Copy or save" (top right of a diagram) opens a menu: Copy as SVG,
Save as PNG.

### How to test it
1. In a new note type `/mermaid`, pick Flowchart, move the cursor below the block: a diagram appears.
2. Try Sequence, Gantt, Class, State and Mindmap. Switch the theme: they change colours.
3. Break one diagram: only that one shows a message and its source.
4. Use "Copy or save" and paste the SVG somewhere; save a PNG.

### Limits
Diagrams over 20,000 characters or 300 edges, and more than 60 in one note, are not drawn. A diagram cannot be interrupted
while Mermaid lays it out; the limits keep that short. Links and clicks defined inside a diagram do nothing.

## 14. Export and Print

### What it does
The menu of a file has "Export as HTML…" (Markdown, notebooks), "Export as Word…" (Markdown, only with Pandoc installed) and
"Print…" (Markdown, notebooks, HTML, Word, PDF). Unsaved text is saved first. The HTML file is one file in the light theme, with
pictures of the library inside it. Its scripts, frames and forms are removed and it loads nothing from the network; pictures
that are missing, on the web or over 10 MB (40 MB together) are reported. Saving never replaces a file without asking, and a
replaced library file is kept in the version history.

### How to test it
1. Export a note with a picture, math, code, a callout, an `![[embed]]` and a diagram; open the file in a browser.
2. Print the same note and choose "Print to File" (PDF).
3. Export to the same name again: you are asked before it is replaced.

## 15. Google Tasks and Calendar (optional)

### What it does
- **Settings > Google**: sign in with Tasks, Calendar or both. Off until you do.
- **Tasks:** *Send to Google* on a task, or **Select** then **Send N to Google**. The line gets an ID
  such as `^gt-ab12cd` (hidden in the reading view). Text, done state and due date then stay the
  same on both sides. Google Tasks keeps only a date.
- **Calendar:** events in the month view and in the **Week** view, which is hour by hour. **New
  event**, the **+** of a day, or a click or drag on an empty time makes one.
- Sync runs after start, every 5 minutes, about 10 seconds after a linked note changes, and on
  **Sync now**. Only one running NoteDeck syncs.

### How to test without Google
- [ ] `cargo test` in `src-tauri` runs sign-in and sync against a built-in fake Google, with no
  account or keyring. Also run `cargo test` in `crates/notedeck-types`.
- Debug builds only: `NOTEDECK_GOOGLE_FAKE=http://127.0.0.1:<port>` sends every Google address to
  a server on this computer. `python3 scripts/fake-google.py` is one (sign-in, Tasks and Calendar
  with invented data; it prints the address):

  ```bash
  python3 scripts/fake-google.py &
  cd src-tauri && NOTEDECK_GOOGLE_FAKE=http://127.0.0.1:8642 cargo tauri dev
  ```

  The keyring is not used, the browser is not opened, and the data goes to `google-fake/` in the
  app data folder. Release builds ignore the variable. Change things "in Google" with
  `curl http://127.0.0.1:8642/ctl` (see the top of the script). It does not model rate limits,
  token checks or repeating rules beyond daily and weekly with a count.

### How to test with a real account
Use a copy of `sample-notes`, a Google account you can safely experiment with, and a client from
[GOOGLE_SETUP.md](GOOGLE_SETUP.md). For guests, use a **second account of your own**, never other
people.

**Sign in**
- [ ] **Sign in with Google**, finish in the browser. Settings shows your address and *Allowed*.
- [ ] Sign in again (after disconnecting) with one box unticked in Google's page: the other part
  works and Settings says which was not allowed.
- [ ] Start a sign-in and press **Cancel**: nothing is connected.

**Tasks**
- [ ] Choose the list under *Send tasks to*. Send one task, then several with **Select**. Each line
  gets an ID and each task appears once in Google.
- [ ] Change text, date and tick in the note, then in Google: each change arrives on the other side.
- [ ] Remove the date in Google, and in the note: it is removed on the other side.
- [ ] Untick a done task in the note: Google shows it as not done.
- [ ] **Conflict:** change the title on both sides before syncing. A question appears
  (*N question to answer*) with **Use note** / **Use Google**.
- [ ] Delete a linked task in Google: the text stays in the note; the ID goes.
- [ ] Delete a linked line from a note: you are asked whether to delete in Google or keep it.
- [ ] Copy a linked line so that two have the same ID: you are asked which is linked.
- [ ] **Stop syncing**: both tasks stay.
- [ ] Take only the ID off a linked line (as another computer sharing the notes would): you are
  offered **Link this line again** or **Stop syncing**, never a deletion.
- [ ] Leave two copies of a linked line, then delete one without answering: if the other says
  something different, you are asked before anything is copied.
- [ ] Give a task a title in Google with HTML or a picture, such as `<img src=…>`: the note is not
  changed and you are asked. **Add to note** refuses such a title.
- [ ] Make a task in Google: it is listed in Tasks. Tick it, change its date, **Add to note**, and
  delete another one (asks first).
- [ ] Rename and move a note with linked tasks: they stay linked.

**Events**
- [ ] Tick calendars in Settings. Events show in Month and Week, all-day ones in the *All day* row.
  Page to a month more than half a year ahead: it loads.
- [ ] Create, edit and delete a timed and an all-day event. Switch one event from timed to all-day
  and back.
- [ ] Change different fields of one event here and in Google before syncing: both are kept. Change
  the same field: you are asked.
- [ ] Delete an event in Google that has a waiting change here: you are asked.
- [ ] Repeating event: edit and delete **This event**, then **All events**. For all events, time
  and repetition are changed in Google Calendar (**Open in Google Calendar**).
- [ ] Guests: invite your second account in Google Calendar, then edit and delete here. Try **Yes**
  and **No** at *Email the guests about this change?* and check the second mailbox.
- [ ] As the second account, the event is read-only. So are birthdays and focus time, events of
  calendars you can only view, and events that another person or a shared calendar you don't own
  organises. New events can only go into calendars you own.
- [ ] Untick a calendar that has a waiting change: you are asked to send or drop it.
- [ ] Turn a one-off event into a repeating one in Google while a change of it waits: nothing is
  sent and you are told.
- [ ] Give an event a formatted description: it shows as plain text, with a warning when editing.

**Offline, restart, disconnect**
- [ ] Go offline. Change a linked task and an event: *changes waiting* shows. Go online, **Sync
  now**: each arrives once.
- [ ] Do the same, but close and reopen NoteDeck before going online.
- [ ] Restart: still signed in, no duplicates.
- [ ] Remove NoteDeck's access at <https://myaccount.google.com/permissions>: after a sync it says
  to sign in again; **Reconnect** carries on.
- [ ] While signed in, reconnect with a different account: it is refused and nothing changes.
- [ ] **Disconnect**: it names unsent changes, then forgets the account. Notes keep their text and
  IDs. Sign in again: tasks pair up again through their markers, without duplicates.
- [ ] On Linux without a keyring service (or if you refuse to unlock it): Settings says the sign-in
  lasts only until NoteDeck closes.

### Not yet confirmed against the real Google
The automated tests only show what NoteDeck sends to a fake. Check these and note the result:

- [ ] Sending `"due": null` clears a task's date.
- [ ] Sending `"status": "needsAction"` with `"completed": null` unticks a task.
- [ ] Sending `null` for `date` or `dateTime` (and `timeZone`) switches an event between all-day
  and timed.
- [ ] `If-Match` with the etag works on one occurrence of a repeating event, for change and delete.
- [ ] A calendar's default reminders apply to all-day events too. NoteDeck assumes so, counted from
  local midnight.
- [ ] With a missing client secret Google answers `invalid_request` naming `client_secret`, so
  NoteDeck says to check the ID and secret.
- [ ] The keyring keeps the sign-in over a restart on Windows (Credential Manager) and on Linux
  (GNOME Keyring, KWallet).
- [ ] Notifications appear on Windows (use an installed build) and on Linux (GNOME, KDE).

---

## 16. Meeting Notes

### What it does
An event's dialog has **Create meeting note**. The note goes to the daily notes library, by default
as `Meetings/YYYY-MM-DD Title.md`, with `google_event` in its front matter; afterwards the button
reads **Open meeting note**. Folder and template are under **Settings > Google**. A template can use
`{{title}}`, `{{date}}`, `{{time}}`, `{{start}}`, `{{end}}`, `{{location}}`, `{{attendees}}`,
`{{event_link}}` and `{{cursor}}`. Nothing is written to Google.

### How to test it
- [ ] Create a note from an event; open the event again: **Open meeting note** opens the same one.
- [ ] Rename and move the note: it is still found.
- [ ] Set a template with the placeholders and create a note for another event.
- [ ] With a different note already named like that, the new one gets a number; nothing is replaced.
- [ ] Put a note with the same `google_event` property into another library: the event asks
  before opening it, and offers to create your own.
- A meeting note holds the guests' names or emails and the calendar's ID: check the folder is not
  one you share with people who should not see them.

---

## 17. Reminders

### What it does
Desktop notifications while NoteDeck is running. **Event reminders** (Settings > Google, on once
Calendar is allowed) use the event's popup reminders or the calendar's defaults. **Daily task
summary** (Settings > Daily notes, off by default, 09:00) counts due and overdue tasks and needs no
Google account. Clicking a notification is not expected to do anything.

### How to test it
- [ ] **Test reminder** (Settings > Daily notes, or Settings > Google with Calendar connected) shows a
  notification.
- [ ] Make an event a few minutes ahead with a popup reminder: one notification, not repeated after
  a restart.
- [ ] An invitation you have not answered gives no reminder; accepted or "maybe" does.
- [ ] Let the computer sleep past a reminder: it shows on waking only if the event has not ended.
- [ ] Switch the summary on and set the time a minute ahead, with a task due today: one summary
  that day.
- [ ] Switch each kind off: it stops.

---

## Quick Troubleshooting

- **Changes to the UI or editor don't show up:** Restart `cargo tauri dev` (the UI is built into the app binary).
- **A feature looks empty after opening an old folder:** Give indexing a moment to finish on the first open, or run Reindex so metadata/links/props are populated.
- **Want to reset a test folder cleanly:** Close NoteDeck and delete `.notedeck/index.db`—your personal tags, favorites, notes, and PDF highlights stay safe in `.notedeck/meta.json` and `.notedeck/sidecars/`.
