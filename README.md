<div align="center">

<img src="ui/icon.png" width="96" height="96" alt="NoteDeck icon">

# NoteDeck

**All your notes and documents in one window.**<br>
Markdown, PDF, LaTeX, Word, Excel, PowerPoint, HTML and Jupyter notebooks.<br>
Free, open source and offline by default, for Windows and Linux (macOS in beta).

[![Latest release](https://img.shields.io/github/v/release/snehangshu2002/notedeck?label=release)](https://github.com/snehangshu2002/notedeck/releases/latest)
[![Build installers](https://github.com/snehangshu2002/notedeck/actions/workflows/build.yml/badge.svg)](https://github.com/snehangshu2002/notedeck/actions/workflows/build.yml)
![Platforms](https://img.shields.io/badge/platform-Linux%20%7C%20Windows%20%7C%20macOS%20(beta)-informational)
[![License: MIT](https://img.shields.io/badge/license-MIT-green)](LICENSE)

[**Website**](https://snehangshu2002.github.io/notedeck/) · [**User guide**](https://snehangshu2002.github.io/notedeck/docs.html) · [**Download**](#download) · [Features](#features) · [Build from source](#building-from-source)

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/screenshots/guide/dark.png">
  <img src="docs/screenshots/guide/md-live.png" alt="A Markdown note open in NoteDeck's live-preview editor">
</picture>

</div>

## Why NoteDeck?

Study and work material is rarely in one format. It is a lecture PDF, a Word report, a budget
spreadsheet, a LaTeX paper and your own notes, spread over folders and apps. NoteDeck opens all of it
in one place, without importing or converting anything.

- **Your files stay your files.** A library is an ordinary folder. Keep using Git or other editors on
  it; changes appear live, and NoteDeck never overwrites a change it hasn't seen.
- **One search for everything.** `Ctrl+K` looks inside Markdown, PDF, Office files, spreadsheets, LaTeX
  and notebooks, and in your highlights.
- **Connected.** Link any file to any other with `[[links]]`, see what links back, and explore the graph.
- **Private.** No account and no cloud. The network is used only for features that need it, such as Git,
  SSH, LaTeX packages, or the optional Google sync and AI assistant.
- **Lightweight.** A native Rust app that uses the web engine already on your system, not Electron.
- **Careful with untrusted files.** HTML notes and notebook output run in a sandbox. Notebook code runs only
  when you press Run, with the same access as any Python program.

## Screenshots

<table>
<tr>
<td width="50%" valign="top">
<a href="https://snehangshu2002.github.io/notedeck/docs.html#build-your-first-knowledge-graph"><img src="docs/screenshots/guide/graph.png" alt="Link graph with notes, a PDF, a LaTeX paper and spreadsheets"></a>
<br><b>Knowledge graph</b><br>See how notes, PDFs, papers and spreadsheets are connected.
</td>
<td width="50%" valign="top">
<a href="https://snehangshu2002.github.io/notedeck/docs.html#pdf"><img src="docs/screenshots/guide/pdf-highlights.png" alt="PDF with highlighted sentences listed beside it"></a>
<br><b>PDF highlights</b><br>Mark text in four colours and add comments. The PDF itself never changes.
</td>
</tr>
<tr>
<td width="50%" valign="top">
<a href="https://snehangshu2002.github.io/notedeck/docs.html#8-search-and-commands"><img src="docs/screenshots/guide/search.png" alt="Search results from five file types"></a>
<br><b>Search inside every format</b><br>One search covers notes, PDF, Office files, notebooks and LaTeX.
</td>
<td width="50%" valign="top">
<a href="https://snehangshu2002.github.io/notedeck/docs.html#latex"><img src="docs/screenshots/guide/latex.png" alt="LaTeX source next to the compiled PDF"></a>
<br><b>LaTeX with live preview</b><br>Source and finished PDF side by side. The TeX engine is included.
</td>
</tr>
<tr>
<td width="50%" valign="top">
<a href="https://snehangshu2002.github.io/notedeck/docs.html#jupyter-notebooks"><img src="docs/screenshots/guide/notebook-run.png" alt="Jupyter notebook with results"></a>
<br><b>Jupyter notebooks</b><br>Open, edit and run <code>.ipynb</code> files.
</td>
<td width="50%" valign="top">
<a href="https://snehangshu2002.github.io/notedeck/docs.html#spreadsheets"><img src="docs/screenshots/guide/sheet.png" alt="Spreadsheet with a selected range"></a>
<br><b>Spreadsheets</b><br>View and edit Excel and CSV files, and copy a range as a LaTeX table.
</td>
</tr>
<tr>
<td width="50%" valign="top">
<a href="https://snehangshu2002.github.io/notedeck/docs.html#9-folders-as-a-table-or-gallery"><img src="docs/screenshots/guide/folder-table.png" alt="Project folder shown as a table"></a>
<br><b>Folders as tables</b><br>Sort and filter notes by status, priority or any property.
</td>
<td width="50%" valign="top">
<a href="https://snehangshu2002.github.io/notedeck/docs.html#11-tasks-and-calendar"><img src="docs/screenshots/guide/tasks.png" alt="Task list with due dates"></a>
<br><b>Tasks and calendar</b><br>Every checkbox from your notes in one list, and on a calendar.
</td>
</tr>
</table>

## Coming in the next version

These are on `main` and not in the 0.5.0 installers yet. To try them now, [build from source](#building-from-source).

<table>
<tr>
<td width="50%" valign="top">
<a href="https://snehangshu2002.github.io/notedeck/docs.html#board"><img src="docs/screenshots/guide/folder-board.png" alt="Projects on a board, grouped by status"></a>
<br><b>Board, List, Timeline and Chart</b><br>Drag a card and the property in the note changes. Tables get formulas, totals, relations and rollups.
</td>
<td width="50%" valign="top">
<a href="https://snehangshu2002.github.io/notedeck/docs.html#ai-assistant"><img src="docs/screenshots/guide/ai-ask.png" alt="An answer from the AI assistant with the notes it used"></a>
<br><b>AI assistant</b><br>Summarize, rewrite and ask your notes, with your own key or a model on your computer. Off until you set it up.
</td>
</tr>
<tr>
<td width="50%" valign="top">
<a href="https://snehangshu2002.github.io/notedeck/docs.html#canvas"><img src="docs/screenshots/guide/canvas.png" alt="A garden plan drawn on a canvas"></a>
<br><b>Canvas</b><br>A whiteboard with pen, shapes, arrows and sticky notes, found by search.
</td>
<td width="50%" valign="top">
<a href="https://snehangshu2002.github.io/notedeck/docs.html#scanned-pdfs"><img src="docs/screenshots/guide/pdf-recognized.png" alt="A word found in a scanned PDF"></a>
<br><b>Scanned PDFs</b><br>Text recognition on your own computer makes them searchable.
</td>
</tr>
<tr>
<td width="50%" valign="top">
<a href="https://snehangshu2002.github.io/notedeck/docs.html#flashcards"><img src="docs/screenshots/guide/flashcards.png" alt="A flashcard with its answer"></a>
<br><b>Flashcards</b><br>Write <code>Question :: Answer</code> in any note and learn with spaced repetition.
</td>
<td width="50%" valign="top">
<a href="https://snehangshu2002.github.io/notedeck/docs.html#web-clipper"><img src="docs/screenshots/guide/clipper.png" alt="The web clipper with an article ready to save"></a>
<br><b>Web clipper</b><br>Save an article, a selection or a bookmark from Chrome, Edge or Firefox as a note.
</td>
</tr>
</table>

Also new: page icons, covers, fonts and a page lock, buttons on code blocks, voice recordings, and an app lock with a PIN.

## New in 0.4

- **AI clients:** Claude, Cursor, VS Code and others can search, read and edit the libraries you open to them. Off until you switch it on.
- **Shared folders:** work on one folder with someone else through a private GitHub repository.
- **Updates in the app:** NoteDeck tells you about new versions; the Windows setup and the AppImage install them at a relaunch.
- **LaTeX:** suggestions as you type, a file outline that folds, a click in the PDF to find the source, and a PDF in spite of errors.
- **Open with NoteDeck:** from your file manager, or with `notedeck .` in a terminal.
- **Your own keyboard shortcuts**, a commit list in the Git panel, and an example theme file.
- **Faster and lighter:** quicker start, less memory and less work in the background.

Everything is listed in the [changelog](CHANGELOG.md).

## Download

**Latest version: [0.5.0](https://github.com/snehangshu2002/notedeck/releases/latest)** · [Release notes](https://github.com/snehangshu2002/notedeck/releases/tag/v0.5.0) · [All releases](https://github.com/snehangshu2002/notedeck/releases)

| Platform | Installer | Notes |
|---|---|---|
| **Linux** (Debian, Ubuntu, Mint) | [`sudo apt install notedeck`](#install-with-apt) | Recommended: updates arrive with your system updates |
| **Linux** (Debian, Ubuntu, Mint) | [notedeck_0.5.0_amd64.deb](https://github.com/snehangshu2002/notedeck/releases/download/v0.5.0/notedeck_0.5.0_amd64.deb) | Single file; you install new versions yourself |
| **Linux** (other distributions, from about 2024: glibc 2.38 or newer) | [notedeck_0.5.0_amd64.AppImage](https://github.com/snehangshu2002/notedeck/releases/download/v0.5.0/notedeck_0.5.0_amd64.AppImage) | Portable, no installation |
| **Windows 10/11** | [NoteDeck_0.5.0_x64-setup.exe](https://github.com/snehangshu2002/notedeck/releases/download/v0.5.0/NoteDeck_0.5.0_x64-setup.exe) | Recommended installer |
| **Windows 10/11** | [NoteDeck_0.5.0_x64_en-US.msi](https://github.com/snehangshu2002/notedeck/releases/download/v0.5.0/NoteDeck_0.5.0_x64_en-US.msi) | For managed / silent installs |
| **macOS 13+**, Apple Silicon (**beta**) | [NoteDeck_0.4.1_aarch64.dmg](https://github.com/snehangshu2002/notedeck/releases/download/mac-beta-1/NoteDeck_0.4.1_aarch64.dmg) | In testing: read [macOS (beta)](#macos-beta) first |
| **macOS 13+**, Intel (**beta**) | [NoteDeck_0.4.1_x64.dmg](https://github.com/snehangshu2002/notedeck/releases/download/mac-beta-1/NoteDeck_0.4.1_x64.dmg) | In testing: read [macOS (beta)](#macos-beta) first |

### macOS (beta)

The Mac version is in **beta** and in its testing phase. It may have faults, so try it with a copy of your
notes and keep a backup.

- It comes as a separate [test release](https://github.com/snehangshu2002/notedeck/releases/tag/mac-beta-1), with one file for Apple Silicon
  (M1 or newer) and one for Intel. It is not part of the normal releases yet.
- It is not signed or notarized by Apple, so macOS warns you the first time you open it.
- It does not update itself.

[How to install, test and report problems](docs/MAC_TESTING.md).

### Install with apt

For 64-bit (amd64) Ubuntu 24.04+, Linux Mint 22+ and Debian 13+. Add the signed NoteDeck repository
once, then install:

```bash
curl -fsSL https://snehangshu2002.github.io/notedeck/key.gpg | sudo tee /usr/share/keyrings/notedeck.gpg >/dev/null
echo "deb [arch=amd64 signed-by=/usr/share/keyrings/notedeck.gpg] https://snehangshu2002.github.io/notedeck stable main" | sudo tee /etc/apt/sources.list.d/notedeck.list
sudo apt update && sudo apt install notedeck
```

New versions then arrive with `sudo apt update && sudo apt upgrade`. If you installed 0.4.0, or 0.3.0
or older, from a `.deb`, apt replaces that package (`note-deck`) with `notedeck`.

### Updates

NoteDeck checks GitHub for a new release shortly after start and every 12 hours, without
sending anything about you or your notes. You can switch this off in **Settings > Updates**. The Windows
`-setup.exe` and the AppImage download the update and ask you to relaunch; an apt or `.deb` install shows
[the command to run](https://snehangshu2002.github.io/notedeck/update.html); the `.msi` and other packages
link to the release page. Update 0.3.1 and older once by hand. Changes are listed in the
[changelog](CHANGELOG.md).

### Other ways to install

**Downloaded `.deb`**

```bash
sudo apt install ./notedeck_0.5.0_amd64.deb
```

**AppImage**

```bash
chmod +x notedeck_0.5.0_amd64.AppImage
./notedeck_0.5.0_amd64.AppImage
```

**Windows:** run the `-setup.exe` (or the `.msi`). The installers are not code-signed yet, so
Windows SmartScreen may warn about an unknown publisher: choose *More info → Run anyway*.

**Optional extras:** [LibreOffice](https://www.libreoffice.org) for `.doc`, `.odt`, `.rtf`, `.ppt`,
`.odp` and the high-fidelity PowerPoint preview. LaTeX works out of the box through the bundled
Tectonic engine, which downloads the packages of your first document; an installed TeX Live or MiKTeX is used if you prefer it.

**New to NoteDeck?** The [user guide](https://snehangshu2002.github.io/notedeck/docs.html) explains every feature step by step, with pictures.

## Features

| Area | What you get |
|---|---|
| **Write** | Live-preview Markdown editor, `/` menu, math, Mermaid diagrams, templates, daily notes and quick capture |
| **Read and edit** | Markdown, HTML, LaTeX, notebooks, spreadsheets and text; read PDF, Word, PowerPoint and pictures |
| **Connect** | Links to any file, backlinks, link graph, and embedded spreadsheet ranges and PDF pages |
| **Annotate** | PDF highlights, a companion note for any file, tags and favorites |
| **Learn and draw** | Flashcards with spaced repetition, canvas whiteboards, voice recordings *(next version)* |
| **Organize** | Folder tables, galleries, boards, timelines and charts, tasks, calendar, saved searches, find and replace in all files |
| **Keep safe** | Version history, crash recovery, and a question instead of an overwrite when a file changed elsewhere |
| **Use AI** | Let Claude, Cursor, VS Code and other MCP clients work on the libraries you choose, or use the built-in assistant *(next version)* |
| **Work together** | Shared folders, Git panel, folders over SSH with live co-editing, optional Google Tasks and Calendar sync |

<details>
<summary><b>Full feature list</b></summary>

| | |
|---|---|
| **Pages** | **New Page** makes an ordinary `.md` file with `editor: page` in its front matter, and puts the cursor in the title. In a page the Markdown signs stay hidden while you write, empty blocks say what to type, and `[]`, `---` and three backticks make a to-do, a divider and a code block. A grouped `/` menu adds sub-pages, media, toggle headings, a table of contents, dates and emoji, and selected text can be underlined or coloured. Blocks can stand side by side in columns or behind tabs, be shown again in other pages as synced blocks, and there are buttons and web bookmarks (a website is visited only when you ask for its bookmark). Words, blocks and pages can be commented, with replies and resolving; comments are kept beside your files and never written into them. The file takes the name of its title. Any Markdown note can be opened as a page and switched back; its text is not changed. |
| **Folders** | Open one or more folders (`Ctrl+Shift+O`). Subfolders are your categories. *Open File* (`Ctrl+O`) opens a single file on its own, without adding its folder. |
| **Markdown** | CodeMirror 6 editor with Live, Split and Source modes, a `/` menu for blocks, `[[` link completion, callouts, toggles, tables, task lists, `$math$` and Mermaid diagrams, a toolbar on selected text, outline and word count. The reading view is rendered in Rust (comrak + syntect), with footnotes and highlighted code. |
| **Diagrams** | A ```` ```mermaid ```` block is drawn in the reading view, Live, Split, notebook Markdown cells and exports, in the light or dark theme. A diagram with a mistake shows a short message and its source. The `/` menu has starters. "Copy or save" on a diagram copies it as SVG or saves it as PNG. Diagrams run in the sandboxed note frames in Mermaid's strict mode; very large ones (over 20,000 characters or 300 edges) are not drawn. |
| **Export and print** | From a file's menu: Markdown and notebooks export to one self-contained HTML file (pictures, math, code, callouts, diagrams; always light; no scripts, no network requests), and Markdown to Word when [Pandoc](https://pandoc.org) is installed. Print, or save as PDF in the print dialog, for Markdown, notebooks, HTML and Word; PDF files open in your PDF program for printing. |
| **Links** | `[[note]]`, `[[file\|label]]`, `[[note#section]]` to any file type. Backlinks panel, link graph, and links that are rewritten when you rename or move files: wikilinks, and relative Markdown links, pictures and reference definitions (not in SSH libraries). |
| **Pictures** | Paste a picture, or drag picture files from your file manager onto a Markdown note or its companion note. They are saved in an `assets` folder next to the note, or beside it (*Settings, Editor*), and linked with a relative link. A file is never overwritten, and an identical picture is reused. PNG, JPEG, GIF, WebP, AVIF, BMP and SVG up to 25 MB. |
| **Embeds** | `![[data.xlsx#Sheet1!A1:C4]]`, `![[paper.tex#eq:euler]]`, `![[paper.pdf#page=2]]`, `![[widget.html]]`. |
| **`html-live` blocks** | A fenced block that runs as a small offline HTML/JavaScript widget in a sandbox. |
| **Daily notes** | *Today's note* (`Alt+D`, the clock button or the command) opens or creates `Daily/YYYY-MM-DD.md`, in local time. Library, folder, file name format and template are in Settings. |
| **Templates** | Files in a `Templates` folder can be picked in *New File* and with *Insert template…* (`Ctrl+K`) in the Markdown, text, HTML and LaTeX editors (not notebooks). `{{date}}`, `{{time}}`, `{{title}}` and `{{cursor}}` are filled in. |
| **Quick capture** | A small window that adds `- HH:MM text` to today's note or an inbox file, from the command palette, the tray icon or `notedeck --capture "text"`, whether the app is running or not. Text typed in an open note is kept too. |
| **Open from outside** | Right-click a folder or file, *Open with NoteDeck*, or type `notedeck .` or `notedeck file.md` in a terminal. A running NoteDeck opens it. |
| **AI assistant (optional)** | Summarize a note, improve, rewrite, continue or translate a selection, and ask questions about your notes, with your own Anthropic key or an OpenAI-compatible server such as Ollama. Off by default. Text is sent only when you press a button, the key stays in the system keyring, and *Ask my notes* reads only folders with AI access. |
| **Web clipper (optional)** | A browser extension ([`clipper/`](clipper/README.md)) that saves an article, a selection or a bookmark as a Markdown note. Off by default; it reaches NoteDeck only on this computer, with a pairing code. |
| **Canvas** | `.canvas` files: pen, highlighter, shapes, lines, arrows, text and sticky notes, with undo, zoom and export as SVG or PNG. Texts are found by search. |
| **Flashcards** | `Question :: Answer` lines and `Q:` / `A:` pairs in any Markdown note, with spaced repetition (SM-2). Folders are decks. The notes are not changed; the dates are in `.notedeck/flashcards.json`. |
| **Voice recordings** | Record in the app; the sound file is saved beside the note and gets a player in it. |
| **App lock** | A PIN or password for the window, also after a time without use. It does not encrypt files. |
| **Folder views** | Files, Table, Gallery, Board, List, Timeline and Chart, with sorting, filters and inline editing of tags and properties. Drag a card on the board to change its property. Tables have formulas, totals, relations (`[[links]]` in a property) and rollups. Markdown properties go in the note's frontmatter; other files keep theirs in `.notedeck/meta.json`. |
| **HTML notes** | Rendered exactly, with their own CSS, images and JavaScript, in a sandbox. |
| **LaTeX (.tex)** | Editor with live PDF preview, compiled by the bundled Tectonic or an installed pdflatex/xelatex/lualatex. SyncTeX, and tables filled from a spreadsheet range. |
| **Jupyter notebooks (.ipynb)** | View, edit and run. Uses the project's virtual environment or an installed kernel, or sets up a managed Python with [uv](https://docs.astral.sh/uv/). |
| **PDF** | pdf.js viewer with page navigation, zoom (also Ctrl+wheel, at the pointer), find, text selection, highlights with comments, and a Night Paper mode for dark theme. *Recognize text* makes scanned pages searchable and selectable, offline, with Tesseract or the text recognition of Windows; the PDF is not changed. |
| **Word (.docx)** | Rendered in Rust (headings, lists, tables, images, headers/footers, footnotes) with outline, word count and find. Read-only. |
| **Spreadsheets (.xlsx .xls .ods .csv .tsv)** | Sheet grid with tabs and a formula bar, spreadsheet keys, column widths you can drag, copy and paste, undo, and totals of the selection. Edit xlsx/xlsm/csv/tsv (formulas are kept), view xls/ods. *Copy as LaTeX* gives a `booktabs` table. |
| **Images** | Fit to the window or zoom at the pointer (Ctrl+wheel), drag to move. |
| **PowerPoint (.pptx)** | Scalable slides with find. Charts and SmartArt are not drawn; an optional *High-fidelity preview* uses LibreOffice. |
| **.doc .odt .rtf .ppt .odp** | Converted to PDF with LibreOffice (if installed), then shown inside the app. |
| **Organize** | New file/folder, copy files in (drag them from your file manager, or *Copy files here…*), rename (F2), drag onto a folder to move, move to system trash. |
| **Search** | Ranked search over names, contents, companion notes and highlights. `"exact phrase"`, `OR`, `-word` or `NOT` and brackets; filters `ext:`, `tag:`, `folder:`, `prop:key=value` and `in:note` (also negated: `-tag:old`); match case, whole word and saved searches. Picking a result jumps to the PDF page or the line. |
| **Find and replace in all files** | In the command palette. Markdown, HTML, LaTeX and text files, plain text only, with a preview and a tick box for every match, and one Undo. Earlier contents go to the version history first. Not for SSH libraries. |
| **Rename or merge a tag** | In the command palette. Changes front matter, inline `#tags` (not those in code, links, headings, HTML or math) and tags added in the app, with the same preview and Undo. Not for SSH libraries. |
| **Tasks & calendar** | Every `- [ ]` line of your Markdown notes in one list (Overdue, Today, Upcoming, No date, Done) with library, folder and tag filters, and a calendar (month, or a week hour by hour) with your daily notes. Reads `📅 2026-01-31`, `due:2026-01-31`, `⏳` and `✅` dates. Ticking or changing a date edits that one line; SSH libraries show tasks but don't change them. |
| **Google sync (optional)** | Send the tasks you choose to Google Tasks, and see, create, change and delete Google Calendar events. [Details below](#google-tasks-and-calendar). |
| **Meeting notes** | From a calendar event, create or open its Markdown note (by default `Meetings/YYYY-MM-DD Title.md` in the daily notes library), with a built-in layout or your own template. |
| **Reminders** | Desktop notifications, while NoteDeck is running: before Google Calendar events (at their popup times), and an optional daily summary of due and overdue tasks, which needs no Google account. |
| **Tags & favorites** | Manual and inline `#tags`, browse by tag, favorites and recent files. |
| **Companion notes** | A Markdown note attached to any file (the *Notes* button), saved in `.notedeck/sidecars/` and included in search. |
| **Live reload** | Changes made outside the app (other editors, Git) show up automatically. Saves never overwrite a change they haven't seen: you can compare, load the new version, keep yours, or save yours as a copy. |
| **Crash recovery** | Unsaved text, spreadsheet cells, notebooks and companion notes are set aside a few seconds after typing. After a crash, the next start offers to restore, compare or discard them; restoring keeps the replaced version in the version history. |
| **SSH libraries** | Open a folder on another computer (`user@host:/path`, *Connect over SSH…* in the File menu) over SSH/SFTP, with your keys, ssh-agent and `~/.ssh/config`, or a password kept in memory for the session. Files stay on the server; nothing is mirrored. |
| **Live co-editing** | In SSH libraries, everyone who opens the same Markdown, LaTeX or text file edits it together, with named cursors (from `git config user.name`). A small relay is copied to the server automatically (Linux x86_64/ARM64). |
| **Version history** | NoteDeck keeps earlier versions of what it changes, outside the library. *Version history…* in a file's menu (or the clock button in the notes drawer) lists them, shows the differences, restores one or saves it as a copy. 30 days and 1 GB by default, changeable in Settings. |
| **Shared folders** | *Share folder* puts a folder in a private GitHub repository and *Join shared folder* gets it on another computer. Saved edits are sent and joined by themselves; you choose when both changed the same words. Needs Git 2.38 or newer and a GitHub account ([step by step](https://snehangshu2002.github.io/notedeck/share.html)). |
| **Source control** | Git panel in the sidebar: changes, diffs, stage/unstage, discard, commit, pull, push, and optional automatic pull/push (commits by itself only where you switch that on, as in shared folders). Runs on the server for SSH libraries. |
| **Interface** | Tabs, activity rail, command palette (`Ctrl+K`), outline, light, dark, system and custom JSON themes. |

</details>

<details>
<summary><b>Keyboard shortcuts</b></summary>

Press `F1` in the app for this list.

| Keys | Action |
|---|---|
| Ctrl+K / Ctrl+P | Search and commands |
| Ctrl+N | New File in the current folder |
| Ctrl+O / Ctrl+Shift+O | Open File / Open Folder |
| F2 | Rename the open file |
| Alt+D | Today's note |
| Ctrl+Tab / Ctrl+Shift+Tab, Ctrl+PageDown / Ctrl+PageUp | Next / previous tab |
| Ctrl+1 to Ctrl+9 | Go to a tab (9: the last one) |
| Ctrl+W / Ctrl+Shift+T | Close the tab / reopen the last closed one |
| Alt+Left / Alt+Right | Back / forward |
| Ctrl+E | Toggle view / edit; in the Markdown editor, cycle Live / Split / Source |
| Ctrl+F | Find in the open document |
| Alt+N | Toggle the companion note |
| Ctrl+\\ | Toggle the sidebar (also Ctrl+B while not editing text) |
| F11 | Focus mode |
| Ctrl+S | Save |
| Ctrl+B / Ctrl+I | Bold / italic (Markdown and LaTeX editors) |
| Ctrl+K / Ctrl+` | Link / code (Markdown editor) |
| Ctrl+Enter | Full LaTeX compile; run the notebook cell |
| Shift+Enter | Run the notebook cell |
| Ctrl+J | Jump from LaTeX source to the PDF |
| F12, Ctrl+click | Open the file, label or citation of a LaTeX `\input`, `\ref` or `\cite` |
| Ctrl+Alt+1 / 2 / 3 | LaTeX: source only, both, PDF only |
| Ctrl+Alt+O | Contents and files of the LaTeX document |

</details>

## AI clients (MCP)

Optional, and off until you switch it on in **Settings > AI access**.

NoteDeck is an [MCP](https://modelcontextprotocol.io) server, so Claude Desktop, Claude Code, Cursor,
VS Code and other clients on your computer can search, read, create, edit, move and delete files in the
libraries you open to them. Each library is closed, read only, or open for writing. The client starts
`notedeck --mcp`; it works whether or not the app is open. Changed files stay in the version history and
deleted ones go to the system trash. Clients can also edit the
parts of Word documents and the slides of PowerPoint files, highlight text in PDFs, see PDF pages as images
(needs `pdftoppm` or `mutool`), rename tags, and copy or move files between libraries. Running notebook cells
and LaTeX has a separate switch, and so has your Google Calendar. **Settings > AI access** lists what each
client changed. See the [user guide](docs/USER_GUIDE.md#ai-access).

## Google Tasks and Calendar

Optional, and off until you sign in.

<details>
<summary><b>What it does, and what is sent to Google</b></summary>

Sign in under **Settings > Google** and choose Tasks, Calendar or
both. A build without its own Google client needs yours: see
[docs/GOOGLE_SETUP.md](docs/GOOGLE_SETUP.md).

* **Tasks:** *Send to Google* on a task (or *Select* several) adds a short ID such as `^gt-ab12cd`
  to the line and keeps the text, done state and due date the same on both sides. If both sides
  changed the same thing, you are asked. Deleting a task in Google never deletes note text. Tasks
  made in Google are listed too, and can be ticked, re-dated, deleted or added to a note.
  A title from Google that would run or load something in a note (HTML, a picture) is never
  written without asking. If a linked line loses its ID, for example because somebody sharing the
  notes stopped syncing it, you can link it again or stop syncing; nothing is deleted.
* **Calendar:** events of the calendars you tick show in the month and week views. You can change
  events that your account organises (in a calendar you can edit), and those a calendar you own
  organises; others are read-only. New events go into calendars you own. For events with guests you
  choose whether Google emails them. Changes made offline wait and are sent later.
* One Google account at a time: to use another, disconnect the first.
* Tasks in SSH libraries can't be sent.

**Meeting notes** made from an event hold the guests' names or emails and the calendar's ID, so
choose their folder with care if you share it. A note for an event found in another library than
your meeting notes is only opened after asking.

**What goes over the network.** Google is not contacted until you sign in. After that NoteDeck
exchanges the sign-in data with Google and downloads your task lists and tasks, your list of
calendars and the events of the calendars shown. What it uploads is:

* for the tasks you send: title, done state, due date and a marker (`NoteDeck ^gt-…`), and later
  changes of the first three;
* what you do to a task that is only in Google (tick, date, delete, and the marker when you add
  it to a note), and the deletion of a linked one if you ask for it;
* the events you create, change or delete (title, time, place, description) and whether to email
  guests.

The rest of your notes is never sent.

</details>

## Your data

Your notes stay in your own folders. Tags, companion notes and highlights are readable files in the hidden
`.notedeck` folder of each library. If you sync a library with Dropbox, OneDrive or Syncthing, exclude that folder.

<details>
<summary><b>Where everything is stored</b></summary>

* **Your notes**: wherever you put them. NoteDeck never moves files unless you ask it to.
* **Tags, favorites and properties of non-Markdown files**: `<library>/.notedeck/meta.json`.
* **Companion notes and PDF highlights**: readable files in `<library>/.notedeck/sidecars/`.
* **Search index**: `<library>/.notedeck/index.db` (SQLite). If you delete it, it is rebuilt and
  your tags, favorites, notes and highlights are restored from the files above.
* **Settings**: `~/.config/dev.notedeck.app/config.json` (Linux), `%APPDATA%\dev.notedeck.app\` (Windows).
* **macOS (beta)**: where the lines below name an app folder, it is
  `~/Library/Application Support/dev.notedeck.app/` for settings (`config.json`), version history, drafts
  and the other app data, and `~/Library/Caches/dev.notedeck.app/` for the cache.
* **Version history**: `~/.local/share/dev.notedeck.app/history/` (Linux),
  `%APPDATA%\dev.notedeck.app\history\` (Windows), one store for all libraries. It is not part of
  any library, so syncing or copying a library does not take it along.

* **SSH libraries**: the notes stay on the server. Your tags, companion notes and highlights for
  them are kept on this computer, in `~/.local/share/dev.notedeck.app/remote/` (Linux) or
  `%APPDATA%\dev.notedeck.app\remote\` (Windows), and come back when you open the same address again.
* **Unsaved drafts** (crash recovery): `drafts/` in `~/.local/share/dev.notedeck.app/` (Linux) or
  `%APPDATA%\dev.notedeck.app\` (Windows), readable only by you, never in a library. Removed when
  saved or discarded, or after 30 days once offered.
* **Quick captures not yet added** (for example while an SSH library is offline): one small file
  each in `~/.config/dev.notedeck.app/capture/` (`%APPDATA%\dev.notedeck.app\capture\`), removed
  once the line is in its note.
* **Google sync**: `google/sync.db` in the app data folder (`~/.local/share/dev.notedeck.app/`
  on Linux, `%APPDATA%\dev.notedeck.app\` on Windows), never in a library: the account, a copy of
  your tasks and events, and changes still to be sent. It is not encrypted. The lasting sign-in
  token and your own client secret are kept in the system keyring (without one, only until
  NoteDeck closes); your client ID is in `config.json`. *Disconnect* removes `sync.db` and the
  token; *Remove* under Advanced removes your client ID and secret. Which reminders were shown is
  in `reminders.json` in the app data folder.
* **Deleted files** go to the system trash (for SSH libraries, to `.notedeck/trash` on the server).
  Their tags, notes and highlights are kept, and come back if you restore the file.

Paths are stored relative to the library, so the folder can be moved. Renames made outside
NoteDeck keep their tags and notes when the file is clearly the same (same size and time).

**Syncing a library between computers** (Syncthing, Dropbox, OneDrive…) is safe for your note
files only. Don't sync the `.notedeck` folder: it holds a live SQLite database that sync tools can
corrupt, and tags, favorites, companion notes and highlights edited on two computers will
overwrite each other. Exclude `.notedeck` in your sync tool (for example `.stignore` in Syncthing).

</details>

## Building from source

NoteDeck is written in Rust with [Tauri 2](https://tauri.app) and [Leptos](https://leptos.dev). You need current Rust,
the Tauri CLI and [Trunk](https://trunkrs.dev).

<details>
<summary><b>Build instructions for Linux, Windows and macOS (beta)</b></summary>

### Linux

**1. Install the system packages**

```bash
# Debian / Ubuntu / Mint
sudo apt install git libwebkit2gtk-4.1-dev build-essential curl wget file libxdo-dev libssl-dev libayatana-appindicator3-dev librsvg2-dev

# Arch / Manjaro
sudo pacman -S --needed git base-devel curl webkit2gtk-4.1 gtk3 libsoup3 openssl
```

**2. Install Rust and Trunk.** Use [rustup](https://rustup.rs); the Rust of a distribution is
usually too old. If you already have it, run `rustup update stable` instead of the first two lines.

```bash
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
. "$HOME/.cargo/env"
rustup target add wasm32-unknown-unknown x86_64-unknown-linux-musl aarch64-unknown-linux-musl  # musl: collaboration relay
cargo install trunk --version 0.22.2 --locked
```

**3. Clone the repository**

```bash
git clone https://github.com/snehangshu2002/notedeck.git
cd notedeck
```

**4. Build and install**

On Debian, Ubuntu or Mint, build a `.deb` package:

```bash
cargo install tauri-cli --version "^2" --locked
./scripts/fetch-tectonic.sh    # bundled LaTeX engine (downloaded once, checksum verified)
cd src-tauri
cargo tauri build --bundles deb
sudo apt install --reinstall ./target/release/bundle/deb/notedeck_*.deb
```

On Arch or Manjaro, build a pacman package. It uses an installed TeX Live or `tectonic` for LaTeX:

```bash
cd packaging/arch
makepkg -si
```

On other distributions, `cargo tauri build --bundles appimage` makes a portable AppImage in
`src-tauri/target/release/bundle/appimage/`.

**Updating later:** run `git pull` in the `notedeck` folder and repeat step 4.

### Developing

The UI is a Leptos app compiled to WebAssembly by [Trunk](https://trunkrs.dev) (`ui-wasm/`).
`cargo tauri build` and `cargo tauri dev` run Trunk for you. The CodeMirror editor is a prebuilt
bundle in `ui/vendor`; only if you change `editor/src` do you need Node.js, to run
`npm install && npm run build` inside `editor/`.

```bash
cd src-tauri
cargo tauri dev    # development build (rebuilds the UI first)
# or, without the Tauri CLI: (cd ../ui-wasm && trunk build) && cargo run
```

### Windows

Install [Rust](https://rustup.rs) and the *Microsoft C++ Build Tools*. WebView2 is
already part of Windows 10/11. Then run `rustup target add wasm32-unknown-unknown x86_64-unknown-linux-musl aarch64-unknown-linux-musl`,
`cargo install tauri-cli --version "^2" --locked`, `cargo install trunk --version 0.22.2 --locked`
and `cargo tauri build` inside `src-tauri`. The `.msi` and `.exe` installers are in
`src-tauri\target\release\bundle\`.

### macOS (beta)

Install the Xcode Command Line Tools (`xcode-select --install`) and [Rust](https://rustup.rs). Then, in the
`notedeck` folder, add the same Rust targets as on Linux, install Trunk and the Tauri CLI, and run:

```bash
./scripts/fetch-tectonic.sh
cd src-tauri
cargo tauri build --bundles app,dmg
```

The `.app` and `.dmg` are in `src-tauri/target/release/bundle/`.

### Releases

`.github/workflows/build.yml` builds the Linux and Windows installers on GitHub Actions and runs the
tests on both. Pushing a `v*` tag (for example `git tag v0.5.0 && git push origin v0.5.0`) is all a
release takes: if the build and tests pass, the same run publishes a GitHub Release with all four
installers attached. A manual run from the *Actions* tab only builds and tests.

`.github/workflows/mac-beta.yml` builds and tests the Mac beta on pushes to the `mac-beta` branch. It
publishes nothing.

LibreOffice is optional. It's only used for the old/OpenDocument formats and the
high-fidelity PowerPoint preview.

</details>

<details>
<summary><b>Project layout</b></summary>

```
src-tauri/src/
  main.rs       app setup, custom `notefile://` protocol, command list
  commands.rs   everything the UI can ask for (files, tags, search, …)
  daily.rs      daily notes, templates, appending captured lines
  capture.rs    `notedeck --capture`
  open.rs       `notedeck <folder or file>` and "Open with"
  spool.rs      how captured text is handed to the running app
  desktop.rs    quick capture window, tray icon, daily note commands
  library.rs    folder tree, file types, file operations
  db.rs         SQLite: full-text index (FTS5), tags, favorites, recent
  history.rs    version history: earlier contents of files and companion notes
  meta_sync.rs  meta.json and sidecar files: backup and restore
  links.rs      wikilinks, backlinks, graph, rewriting links on rename
  mdlinks.rs    relative Markdown links and pictures: rewriting on rename
  images.rs     storing pasted and dropped pictures
  embeds.rs     cross-format embeds
  views.rs      folder table / gallery data
  tasks.rs      task lines: index, lists, safe line edits
  google/       optional Google Tasks and Calendar: sign-in, sync, offline queue
  meeting.rs    meeting notes for calendar events
  reminders.rs  desktop notifications for events and due tasks
  indexer.rs    text extraction (HTML, MD, PDF, DOCX, PPTX, XLSX, ODT, notebooks)
  notebook.rs   .ipynb load and save
  kernel.rs     Jupyter kernels
  pyenv.rs      managed Python environment (uv)
  watcher.rs    file-system watcher → re-index + refresh the UI
  protocol.rs   serves library files to the webview (path-checked)
  markdown.rs   Markdown → HTML, outline and word stats (comrak + syntect)
  docx.rs       Word → HTML (zip + quick-xml), images served via notefile://
  pptx.rs       PowerPoint → one HTML fragment per slide (same approach, shares docx.rs helpers)
  sheets.rs     spreadsheets: read (calamine), write back (umya-spreadsheet, csv/tsv)
  latex.rs      LaTeX compiles (Tectonic or installed TeX), log parsing
  synctex.rs    source ↔ PDF position mapping
  updates.rs    new versions: the check, the download, and the relaunch
  export.rs     HTML and Word export, the print page
  theme.rs      custom themes
  convert.rs    LibreOffice → PDF conversion (optional, cached)
editor/         CodeMirror 6 editor source, bundled into ui/vendor
ui-wasm/        Leptos (Rust -> WebAssembly) UI, built by Trunk
  src/          app shell: sidebar, tabs, toolbar, search, notes drawer, settings, …
  src/viewers/  one viewer/editor per file type (markdown, html, text, sheet, pdf, docx, pptx, LaTeX, …)
crates/notedeck-types/  serde types shared by the backend and the UI
ui/             static assets the UI shares: app.css, frame-bridge.js, frame-keys.js, print-frame.js, icon, vendor/ (pdf.js, KaTeX, Mermaid, editor)
```

</details>

## Contributing

Bug reports, ideas and pull requests are welcome. See [CONTRIBUTING.md](CONTRIBUTING.md) for the setup, tests and
project rules, or [open an issue](https://github.com/snehangshu2002/notedeck/issues).

## License

NoteDeck is released under the [MIT License](LICENSE). The bundled libraries keep their own licenses.

<details>
<summary><b>Third-party libraries</b></summary>

* [pdf.js](https://github.com/mozilla/pdf.js) 4.10.38, Apache-2.0
* [KaTeX](https://katex.org) 0.19.1, MIT (math in Markdown notes)
* [Mermaid](https://mermaid.js.org) 12.4.1, MIT (diagrams). `ui/vendor/mermaid/mermaid.min.js` is the file of that
  name in the npm package, SHA-256 `9b5293fd4b93ee841010d1089147c585d2a29a7f9605070d2a0d8d3c32f90820`; its bundled
  notices are in `THIRD_PARTY_NOTICES` next to it
* [CodeMirror](https://codemirror.net) 6, MIT (the editor)

</details>
