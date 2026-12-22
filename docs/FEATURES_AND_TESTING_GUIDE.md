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
- Any folder can be viewed in 3 ways: **Files | Table | Gallery**.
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

## 7. Exact Search, Find and Replace, Tag Renaming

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

## Quick Troubleshooting

- **Changes to the UI or editor don't show up:** Restart `cargo tauri dev` (the UI is built into the app binary).
- **A feature looks empty after opening an old folder:** Give indexing a moment to finish on the first open, or run Reindex so metadata/links/props are populated.
- **Want to reset a test folder cleanly:** Close NoteDeck and delete `.notedeck/index.db`—your personal tags, favorites, notes, and PDF highlights stay safe in `.notedeck/meta.json` and `.notedeck/sidecars/`.
