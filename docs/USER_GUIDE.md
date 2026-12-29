# NoteDeck user guide

NoteDeck is a desktop app for Windows and Linux, with a Mac version in beta, that opens all your notes and documents in one
window: Markdown, HTML, LaTeX, PDF, Word, Excel, PowerPoint, Jupyter notebooks, text and pictures.

This guide explains every feature, with pictures. You don't have to read it in order: do
[Part 1](#1-getting-started), then use the table
[Which feature do I need?](#which-feature-do-i-need) to jump to the right place.

> The pictures show the newest NoteDeck on Linux with an invented demo library. In the text, **bold** words are buttons or
> menu items, and `Ctrl+K` means "hold Ctrl and press K".

> This guide describes the newest NoteDeck. If something is missing in yours, [update it](#updates).

## Contents

1. [Getting started](#1-getting-started)
2. [The window](#2-the-window)
3. [Files, folders and tabs](#3-files-folders-and-tabs)
4. [Writing Markdown notes](#4-writing-markdown-notes)
   - [Pages](#pages)
5. [Links, backlinks and the graph](#5-links-backlinks-and-the-graph), with the step-by-step guide [Build your first knowledge graph](#build-your-first-knowledge-graph)
6. [Working with each file type](#6-working-with-each-file-type), with [Canvas](#canvas)
7. [Notes, tags and favorites on any file](#7-notes-tags-and-favorites-on-any-file), with [Flashcards](#flashcards) and [Voice recordings](#voice-recordings)
8. [Search and commands](#8-search-and-commands)
9. [Folders as a table or gallery](#9-folders-as-a-table-or-gallery)
10. [Daily notes, templates and quick capture](#10-daily-notes-templates-and-quick-capture)
11. [Tasks and calendar](#11-tasks-and-calendar)
12. [Google Tasks and Calendar](#12-google-tasks-and-calendar-optional)
13. [Changing many files at once](#13-changing-many-files-at-once)
14. [Export and print](#14-export-and-print)
15. [Keeping your work safe](#15-keeping-your-work-safe)
16. [Source control with Git](#16-source-control-with-git)
17. [Folders on another computer (SSH)](#17-folders-on-another-computer-ssh)
18. [Settings](#18-settings), with [AI assistant](#ai-assistant), [Web clipper](#web-clipper), [App lock](#app-lock) and [Updates](#updates)
19. [Keyboard shortcuts](#19-keyboard-shortcuts)
20. [Where your data is kept](#20-where-your-data-is-kept)
21. [Problems and answers](#21-problems-and-answers)

---

## Which feature do I need?

| You want to… | Use | Go to |
|---|---|---|
| see how your topics belong together | the knowledge graph | [Build your first knowledge graph](#build-your-first-knowledge-graph) |
| know which notes mention this file | backlinks | [Backlinks](#backlinks-who-links-here) |
| study a PDF and keep the key sentences | highlights and a companion note | [PDF](#pdf) |
| show numbers from Excel in a note, always up to date | embeds | [Embeds](#embeds-show-part-of-a-file-inside-a-note) |
| find a sentence when you forgot which file it is in | search | [Part 8](#8-search-and-commands) |
| follow the status of many projects | the folder table or the board | [Part 9](#9-folders-as-a-table-or-gallery) |
| plan with dates on a time line | the timeline | [Timeline](#timeline) |
| draw a sketch or a diagram by hand | a canvas | [Canvas](#canvas) |
| learn something by heart | flashcards | [Flashcards](#flashcards) |
| search inside a scanned PDF | text recognition | [Scanned PDFs](#scanned-pdfs) |
| save an article from the web | the web clipper | [Web clipper](#web-clipper) |
| get a summary, or ask your notes a question | the AI assistant | [AI assistant](#ai-assistant) |
| keep a diary or a work log | daily notes | [Part 10](#10-daily-notes-templates-and-quick-capture) |
| write the same kind of note again and again | templates | [Templates](#templates) |
| write down a thought in two seconds | quick capture | [Quick capture](#quick-capture) |
| see everything you have to do | the task list | [Part 11](#11-tasks-and-calendar) |
| have your tasks on your phone | Google Tasks | [Part 12](#12-google-tasks-and-calendar-optional) |
| write a paper or a thesis | LaTeX | [LaTeX](#latex) |
| calculate or make charts with Python | notebooks | [Jupyter notebooks](#jupyter-notebooks) |
| let Claude, Cursor or another AI client work on your files | AI access | [AI access](#ai-access) |
| get back something you changed | version history | [Part 15](#15-keeping-your-work-safe) |
| keep notes the same on two computers, or share them | Git | [Part 16](#16-source-control-with-git) |
| work on files that are on a server, or write together | SSH | [Part 17](#17-folders-on-another-computer-ssh) |

**What must be installed?** Most features need nothing more. These do:

| Feature | Needs |
|---|---|
| `.doc`, `.odt`, `.rtf`, `.ppt`, `.odp` files, exact PowerPoint preview | [LibreOffice](https://www.libreoffice.org) |
| Running notebooks | Python with `ipykernel`, or [uv](https://docs.astral.sh/uv/) |
| Export to Word | [Pandoc](https://pandoc.org) |
| Source control | [Git](https://git-scm.com) |
| Google sync | a Google account, and in some builds your own client ID |
| The first LaTeX document | the internet, once |
| Text recognition in scanned PDFs | nothing on Windows; [Tesseract](https://tesseract-ocr.github.io) on Linux and Mac |
| The AI assistant | an Anthropic API key, or a server such as [Ollama](https://ollama.com) |
| The web clipper | Chrome, Edge or Firefox |

---

## 1. Getting started

### Install

| System | What to do |
|---|---|
| Windows 10/11 | Run `NoteDeck_…_x64-setup.exe` from the [latest release](https://github.com/snehangshu2002/notedeck/releases/latest). If SmartScreen warns about an unknown publisher, choose **More info**, then **Run anyway**: the installers are not code-signed yet. |
| Ubuntu 24.04+, Mint 22+, Debian 13+ | Recommended: add the apt repository with the commands below. New versions then arrive with your system updates. |
| The same systems, without the repository | Download the `.deb` from the [latest release](https://github.com/snehangshu2002/notedeck/releases/latest) and run `sudo apt install ./notedeck_…_amd64.deb`. |
| Other Linux | Make the `.AppImage` executable and run it. |
| Mac (beta), macOS 13 or newer | Open the `aarch64.dmg` (Apple M1 or newer) or the `x64.dmg` (Intel) from the [latest release](https://github.com/snehangshu2002/notedeck/releases/latest) and drag NoteDeck to Applications. macOS stops it the first time: see [how to open it](MAC_TESTING.md#3-open-it-the-first-time). |

To install with apt on 64-bit (amd64) Linux:

```bash
curl -fsSL https://snehangshu2002.github.io/notedeck/key.gpg | sudo tee /usr/share/keyrings/notedeck.gpg >/dev/null
echo "deb [arch=amd64 signed-by=/usr/share/keyrings/notedeck.gpg] https://snehangshu2002.github.io/notedeck stable main" | sudo tee /etc/apt/sources.list.d/notedeck.list
sudo apt update && sudo apt install notedeck
```

The [README](../README.md#install-with-apt) has the full instructions, including the apt repository.

### Open your notes folder

![The first screen](screenshots/guide/welcome.png)

1. Press **Open Folder…** and pick any folder. You can also drag a folder onto the window.
2. NoteDeck lists its files and indexes them in the background, so that you can search them.
3. Click a file to open it.

A folder you open is an ordinary folder, and its subfolders are your categories. Your files stay
where they are and nothing is imported or converted, so you can go on using other programs with the
same files. You can have several folders open at once; they are all listed in the sidebar.

To look at a single file, press **Open File…**. Only that file is opened: its folder is not added to
the sidebar or indexed. Press **Open its folder** next to its name when you want the rest. While a
file is open on its own you cannot rename, move or delete it, give it tags or favorite it, and its
tab is not restored after a restart.

**More** on the same screen has **Connect over SSH…** and **Join Shared Folder…**.

### Open a folder or file from outside

**From your file manager:** right-click a folder or a file, then

- on Windows, choose **Open with NoteDeck** (on Windows 11 it is under **Show more options**). NoteDeck is also in the
  **Open with** list of the file types it can show. Right-click the empty space of a folder to open that folder.
- on Linux, choose **Open with…** and then **NoteDeck**.

**From a terminal:** go to a folder and open it, or name what you want to open:

```bash
notedeck .
notedeck notes/plan.md
```

If NoteDeck is running, its window opens them. A folder is added to the sidebar, unless an open folder already contains
it; NoteDeck asks first when it is very large, such as your whole home folder. A file that is in no open folder opens on
its own, without its folder.

This works with the Windows `-setup.exe` and with apt or the `.deb`. The AppImage and the `.msi` do not add NoteDeck to
these menus. On Windows, open a new terminal after the installation, so that it knows the command. If NoteDeck becomes the
standard program for a file type on Linux and you prefer another one, choose that one in the properties of the file.

### Your first note

1. Open a folder, then press **New File** at the top right (`Ctrl+N`).
2. Type a name, choose a type and press **Create**.
3. Write. Changes are saved automatically 1.5 seconds after you stop typing.

![The New File dialog](screenshots/guide/new-note.png)

The types are Markdown, HTML, plain text, Jupyter notebook, and LaTeX as an article, Beamer slides,
lecture notes or a letter. Your own [templates](#templates) are listed too.

---

## 2. The window

![The main window with a Markdown note open](screenshots/guide/md-live.png)

| Part | What it does |
|---|---|
| **Top bar** | The **File** menu, **Back** and **Forward**, where you are, **New Page** and **Search**. |
| **Icon rail** (far left) | One button for each area of the app; see below. |
| **Sidebar** | Recent files, the file tree of each open folder, and tags. |
| **Tabs** | The open files. |
| **File buttons** (right of the tabs) | **View** / **Edit**, **TOC** (headings), **Info** (notes about the file), star, open in the default program, and a menu with more. |
| **Tag row** | The tags of the file, with its type, size and date. LaTeX files have no tag row, so that the text gets more height: their tags are beside the tabs, and the type, size and date are in the status bar. |
| **Status bar** | The location, the word count, and whether your text is saved. |
| **What's new** and the update button | Only there when there is news: at the top right, and at the bottom of the sidebar. See [Updates](#updates). |

**The icon rail, from top to bottom:** Home, Files, Source control, Remote (SSH), Today's note, Folder as a
table, Link graph, Tasks, Calendar. Below the gap: Favorites, Recent files, Tags, *Show or hide
sidebar icons*, light/dark theme, User guide (the information icon; it opens this guide on the website) and
Settings. The sharing windows have the same icon, and there it opens the
[page about shared folders](https://snehangshu2002.github.io/notedeck/share.html).

**More room for your text**

- `Ctrl+\` hides or shows the sidebar.
- `F11` starts focus mode: full screen, with only the document. Press `F11` again to leave.
- The ↔ button in a Markdown note switches between a comfortable line length and the full width.

### Light and dark

The sun or moon in the icon rail switches the theme.

![The dark theme](screenshots/guide/dark.png)

### The home screen

Press **Home** (the house at the top of the icon rail) to see the files you used last.

![The home screen with recent files](screenshots/guide/home.png)

---

## 3. Files, folders and tabs

### The File menu

![The File menu](screenshots/guide/library-menu.png)

The **File** button at the top left has everything for making and opening:

| Item | What it does |
|---|---|
| **New Page** | An empty [page](#pages) in the folder you are in. |
| **New File…** (`Ctrl+N`), **New Folder…** | Made in the folder you are in. |
| **Open File…** (`Ctrl+O`) | Opens one file, without its folder. |
| **Open Folder…** (`Ctrl+Shift+O`) | Adds a folder to the sidebar. Folders already open stay. |
| **Open Recent…** | Folders and files you opened lately. One that is gone is greyed and can be removed from the list. |
| **Connect over SSH…**, **Join Shared Folder…** | A folder on another computer, or one someone shared with you. |
| **Manage Folders…** | Rename or close folders. |

### The file tree

![The file tree with folder icons, connecting lines and coloured file icons](screenshots/guide/file-tree.png)

- Click a file to open it, and a folder to open or close it.
- A folder has a folder icon, a bold name and an arrow at the right edge. The arrow points down when the folder is closed
  and up when it is open. A file has an icon in the colour of its type.
- A line runs from an open folder to everything in it and ends with a curve at the last item, so you can see where the
  folder ends.
- Each open folder starts with its name in capital letters and the number of its files. Click the name to open or close
  the whole folder. To take it out of NoteDeck, right-click the name and choose **Close Folder**: files on disk are not
  deleted.
- The buttons above the tree make a new file or folder, filter files by name, collapse all folders, and show more
  options.
- **Move:** drag a file onto a folder, also into another open folder.
- **Copy files in:** drag files from your file manager into the window, or right-click a folder and choose
  **Copy files here…**.
- Hidden files and tool folders such as `node_modules`, `target`, `build` and `venv` are not listed.

### The menu of a file

Right-click a file, or press **⋯** when it is open.

![The menu of a file](screenshots/guide/file-menu.png)

| Item | What it does |
|---|---|
| **Companion note** | Opens your private notes about this file ([Part 7](#7-notes-tags-and-favorites-on-any-file)). |
| **Version history…** | Shows and restores earlier versions ([Part 15](#15-keeping-your-work-safe)). |
| **Export as HTML…**, **Print…** | See [Part 14](#14-export-and-print). |
| **Open with default app**, **Show in file manager**, **Copy path** | Use the file outside NoteDeck. |
| **Rename…** (`F2`) | Renames it and updates the links to it in your notes. |
| **Duplicate** | Makes a copy. |
| **Move to trash…** | Moves it to the system trash. Its tags and notes come back if you restore it. |

### Rename a file, step by step

**When you need it:** a name no longer fits. Rename in NoteDeck and not in your file manager, because only NoteDeck
updates the links.

1. Open the file and press `F2`.
2. Type the new name. The ending, such as `.md`, is not selected, so it stays.
3. Press **Rename**.

![The Rename dialog](screenshots/guide/rename.png)

A message tells you in how many files the links were updated.

![The message after renaming](screenshots/guide/rename-done.png)

> **The ending is kept for you.** If you leave out `.md`, NoteDeck adds it again. If you type another ending, such as
> `.txt`, the file gets that one. In version 0.3.0 and older the ending is not added: if a note can't be shown after
> renaming, press `F2` and add `.md`.

### Tabs

- A single click opens a **preview tab** (name in *italics*). The next file you open replaces it.
- To keep a tab, double-click it, or start editing the file.
- Click with the middle mouse button on a file to open it in a tab in the background.
- `Ctrl+Tab` goes to the next tab, `Ctrl+W` closes one and `Ctrl+Shift+T` opens it again.

Right-click a tab for more, such as **Move to new window** to see two files side by side:

![The menu of a tab](screenshots/guide/tab-menu.png)

---

## 4. Writing Markdown notes

Markdown is plain text with simple signs for formatting: `# Heading`, `**bold**`, `- list`. Every
other Markdown program can read your notes.

### Reading and editing

**View** shows the finished page. **Edit** lets you write. `Ctrl+E` switches from View to Edit.

![A note in reading view, with a picture and a diagram](screenshots/guide/md-reading.png)

In reading view you can still tick task boxes and follow links.

### Three ways to edit

Choose one in the bar above the text, or press `Ctrl+E` to go from one to the next.

**Live** formats the text while you type. Only the line with the cursor shows its Markdown signs.
The picture in [Part 2](#2-the-window) shows it.

**Split** shows the Markdown on the left and the result on the right. Both sides can scroll together.

![Split mode](screenshots/guide/md-split.png)

**Source** shows only the Markdown text.

![Source mode](screenshots/guide/md-source.png)

### Insert blocks with `/`

Type `/` on an empty line or after a space, then pick a block with the arrow keys and `Enter`.

![The block menu](screenshots/guide/slash-menu.png)

The menu has headings, checklists, callouts, toggles, tables, math, code, `html-live` widgets, embeds
and Mermaid diagrams.

### What you can write

| You want | You type |
|---|---|
| Bold, italic, struck out, code | `**bold**`, `*italic*`, `~~gone~~`, `` `code` `` |
| A task with a due date | `- [ ] Call Sam 📅 2026-01-31` |
| A link to another file | `[[Garden experiment]]` |
| A coloured box (callout) | `> [!TIP]` and then `> your text` on the next line. Also `NOTE`, `IMPORTANT`, `WARNING`, `CAUTION`. |
| Math in a line | `$E = mc^2$` |
| Math on its own line | the formula between two lines with `$$` |
| A footnote | `text[^1]`, and further down `[^1]: the note` |
| A tag | `#garden` |
| Properties of the note | at the very top, between two lines with `---`: `status: todo` |

### Diagrams

A code block marked `mermaid` becomes a diagram:

````markdown
```mermaid
flowchart LR
    A[Plant seeds] --> B[Water daily]
    B --> C{Taller than 20 cm?}
```
````

The `/` menu has starters for flowchart, sequence, Gantt, class, state and mindmap. **Copy or save** at
the top right of a diagram copies it as SVG or saves it as PNG. If a diagram has a mistake, you see a
message and its text. Diagrams over 20,000 characters or 300 connections are not drawn.

### Pictures

Copy a picture and press `Ctrl+V` in the note, or drag picture files onto it. They are saved in an
`assets` folder next to the note. An existing file is never overwritten. Pictures up to 25 MB work:
PNG, JPEG, GIF, WebP, AVIF, BMP and SVG.

### Headings list and find

**TOC** lists the headings; click one to go there.

![The headings of a note](screenshots/guide/toc.png)

`Ctrl+F` finds text in the open document. `Enter` goes to the next match, `Shift+Enter` to the one before.

![Find in the document](screenshots/guide/find.png)

### Pages

A **page** is a note you write in without seeing Markdown signs. It is still an ordinary `.md` file that
every Markdown program can read; the only difference is this at its top:

```
---
editor: page
---
```

![A page with columns, a table, a tip and a toggle](screenshots/guide/page.png)

**New Page** (top right, the **File** menu, **Home**, a folder's page or menu, or `Ctrl+K`) makes an
`Untitled.md` file and puts the cursor in its title. When you leave the title (`Enter`, a click elsewhere
or `Ctrl+S`), the file takes the title as its name. Characters that file names can't hold are left out,
and a number is added if the name is taken. A file you named yourself is never renamed.

| You type at the start of a line | You get |
|---|---|
| `#`, `##`, `###` or `####` and a space | a heading |
| `-`, `*` or `+` and a space | a bulleted list |
| `1.` and a space | a numbered list |
| `[]` and a space | a to-do with a box |
| `>` and a space | a quote |
| `---` | a divider |
| three backticks | a code block |

- `Enter` goes on with a list; on an empty item it leaves the list. After a heading it starts a paragraph.
- `Backspace` at the start of a heading, list item, to-do or quote makes it plain text.
- `Ctrl+Z` takes an automatic change back.
- `/` opens the block menu of a page and selecting text shows its toolbar (both below).
- Tables and toggles are written in where they are (below). Math, code, diagrams and callouts show their
  Markdown while the cursor is in them.
- A picture always shows as a picture. The cursor stands before or after it, and `Backspace` or `Delete`
  beside it removes it. A pasted picture gets a line of its own.

**Blocks.** A heading, a paragraph, a list item with what is under it, a quote, a callout, code, maths, a
table, a toggle, a divider and a picture are each a block. Point at one and two buttons appear beside it:

- **+** adds an empty block below (`Alt`+click: above) and opens the `/` menu. In a list it adds an item.
- **⋮⋮** opens the block's menu: **Turn into**, **Colour** (text or background, the last used on top),
  **Duplicate**, **Move up**, **Move down** and **Delete**. For a table, a toggle, math or a diagram it also
  has **Edit source**, which shows the Markdown until the cursor leaves it.
- **Drag ⋮⋮** to move the block; a coloured line shows where it lands. In a list, drag right or left to
  nest the item or bring it out. `Escape` cancels.

The title stays at the top. Moving a heading moves only the heading, not the text under it.

**Toggles** open and close with the triangle, or `Ctrl+Enter`. The title and everything inside are
ordinary text and blocks, with their own **+**, **⋮⋮** and `/` menu. Open or closed is only how you are
looking at it: nothing is written into the file (a toggle written as `<details open>` starts open).

- `Enter` at the end of the title of an open toggle starts its first block; on a closed one it adds
  another toggle below.
- `Tab` puts a block into the toggle above it, `Shift+Tab` takes it out. Dragging does both: drop on the
  title, or between the blocks inside; below the last one, move the pointer left to drop after the toggle.
- `Backspace` at the start of the title turns the toggle into text and keeps what was in it.
- Deleting part of a toggle never leaves half of its tags behind.

A toggle written in another way (the title and text on one line, or indented inside a list) is shown as
a box; click **Edit** to see its Markdown.

**Tables.** `/table` makes one of three columns and rows. Click a cell and type.

| Keys (in a cell) | What they do |
|---|---|
| `Tab` / `Shift+Tab` | Next or previous cell; `Tab` in the last one adds a row |
| `Enter` | The cell below |
| `Shift+Enter` | A new line in the cell |
| Arrow keys | Within the text, then on to the next cell or out of the table |
| `Escape` | Selects the whole table as a block |

The toolbar and the formatting keys work on selected words in a cell. **+** at the right and bottom
edges adds a column or row. Point at a cell and use the handle at the top of its column or the left of
its row: click it to insert, duplicate, clear, delete, move or align, or drag it to reorder. The first
row is always the header. Cells copied from a spreadsheet paste as cells, and the table grows to fit.
Changing a cell rewrites only that part of the file; a `|` is saved as `\|` and a new line as `<br>`.

**Columns** put blocks side by side. Type `/2 columns` to `/5 columns` on an empty line, or drag a
block by **⋮⋮** to just inside the left or right edge of another block's text: a vertical line shows
that letting go puts the two side by side. Dropped just inside the edge of a column, it makes a new
column there (five at most).

- Write in a column as on the page: `/` menu, lists, toggles, tables, pictures, the toolbar.
- Drag the line between two columns to set their widths (with it focused, the arrow keys do the same);
  double-click it for equal columns.
- Point at a column for its **⋯** menu: add a column left or right, move, duplicate, delete, equal
  widths, or **Turn columns into plain blocks**, which keeps all the content. The button at the top
  right of the block has the menu of the whole block.
- `Escape` picks the block you are in; `Escape` again picks all the columns, to move, copy,
  duplicate or delete them. `Backspace` in an empty column removes it.
- Where the window is narrow, the columns stand one below another.

**Tabs** hold several pages of blocks, of which one shows at a time. Type `/tabs`. **+** adds a tab;
click a tab to see it, double-click it (or press `F2`) to rename it, and drag it to move it. A tab's
menu (right-click) also duplicates and deletes tabs and has **Turn tabs into plain blocks**, which
keeps the content and makes the names headings. With a tab focused, `Left` and `Right` go to the next
one and `Enter` or `Down` into its text. Which tab is shown is not saved. Find, the headings list and
undo open the tab they need. Columns and tabs can't be put inside one another.

| Keys | What they do |
|---|---|
| `Escape` | Selects the block the cursor is in; press it again to go back |
| `Up`, `Down` / with `Shift` | Selects the block above or below / selects more blocks |
| `Enter` | Back to the text, at the end of the block |
| `Delete` or `Backspace` | Deletes the selected blocks |
| `Ctrl+D` | Duplicates them |
| `Ctrl+C`, `Ctrl+X`, `Ctrl+V` | Copies or cuts their Markdown; pasting puts it under the selected blocks |
| `Alt+Shift+Up` / `Down` (or `Ctrl+Shift`) | Moves the block, also while typing |

Typing does nothing while blocks are selected. Each of these is one `Ctrl+Z` step.
- To change a link's address, or anything else a page hides, switch to **Source** (`Ctrl+E`). A page
  opens in **Live** again the next time.

**The `/` menu of a page** is grouped under **Basic**, **Media**, **Advanced**, **Inline**, **Turn
into**, **Colours** and **Actions**, with the ones you used last at the top. Type after the `/` to
filter (`/todo`, `/h2`, `/red`). In an empty block the choice takes its place; in a block with text it
goes below, keeping lists, quotes and indentation. One `Ctrl+Z` takes it back.

- **Page** makes a page inside this one: `Untitled.md` in a folder named after this page
  (`Trip plan/` for `Trip plan.md`), with a `[[link]]` here. Give it a title and the file and the link
  follow. (In an SSH folder links are not rewritten on renaming.)
- **Image**, **Video**, **Audio** and **File** ask for files and copy them beside the note or into its
  `assets` folder, as pasted pictures are (see Settings). Video and sound get a player, other files a
  card that opens them. Not offered for a file opened on its own.
- **Date** inserts a date such as `28 Dec 2026`; in a to-do it inserts the due date `📅 2026-12-28`.
- **Emoji** opens a picker; typing `:smile` also offers it.
- **Table of contents**, **Breadcrumb** and **Toggle heading 1-3** are blocks of their own (below).

Type `@` for today, tomorrow, another date or a link to a page.

**The toolbar** over selected text has **Turn into**, bold, italic, underline, strikethrough, code,
link, equation and **colour** (text and background, with the last used on top).

| Keys (in a page) | What they do |
|---|---|
| `Ctrl+B`, `Ctrl+I`, `Ctrl+U` | Bold, italic, underline |
| `Ctrl+Shift+S` | Strikethrough |
| ``Ctrl+` `` | Code (`Ctrl+E` still switches between Live, Split and Source) |
| `Ctrl+K` | Link |
| `Ctrl+Shift+H` | The last used colour |
| `Tab` / `Shift+Tab` | Nest a list item under the one above, or bring it out |

**How these are saved.** What Markdown has no sign for is written as a little HTML, which other
programs show or ignore:

| You see | In the file |
|---|---|
| Underline | `<u>text</u>` |
| Text or background colour | `<span class="nd-c-red">text</span>`, `<span class="nd-bg-red">text</span>`, both: `class="nd-c-red nd-bg-blue"` |
| A whole block in colour | `<div class="nd-c-red">`, a blank line, the block, a blank line, `</div>`. A list item is coloured with a `span` |
| Toggle heading | `<details><summary><h2>Title</h2></summary>`, a blank line, the content, a blank line, `</details>` |
| Table of contents, breadcrumb | `<nav class="nd-toc"></nav>`, `<nav class="nd-breadcrumb"></nav>` |
| Columns | `<div class="nd-columns">` holding a `<div class="nd-column">` for each, with blank lines inside; a set width is `class="nd-column nd-w-40"` (10 to 95 in fives) |
| Tabs | `<div class="nd-tabs">` holding a `<details>` with a `<summary>Name</summary>` for each; other programs show them as toggles |
| Video, sound, file | `![[folder/assets/clip.mp4]]` |
| A block with an id, and a synced copy of it | `The text ^k3f9a2` in the original (for tables, code, quotes, toggles and columns `^k3f9a2` on a line of its own below), `![[Note#^k3f9a2]]` for the copy, as in Obsidian |
| Button | A fenced `nd-button` block: `label:`, an optional `icon:` and `insert:`, a line `---`, then the Markdown to insert |
| Web bookmark | `<div class="nd-bookmark">`, a blank line, `[Title](https://…)`, the description, a blank line, `</div>` |

Colours are gray, brown, orange, yellow, green, blue, purple, pink and red; **Default** removes them.
Search looks at the words and not at these tags. **Export**: HTML and print keep them; video and sound
become links to the files; Word keeps underline but not colours. The reading view shows columns side
by side and tabs that work; in an exported HTML file and on paper the tabs come one below another,
with their names. Word files have columns and tabs one below another.

**Synced blocks** show one block in several places. Open a block's **⋮⋮** menu and choose **Copy as
synced block**, then paste in another page; or type `/synced`, choose a note and one of its blocks.
The copy is read-only. **Edit original** (on the copy) opens the note at the block; **Unsync** turns
the copy into ordinary text of this note (one `Ctrl+Z` undoes it). Copies are read again when the
original is saved or changes on disk. **Copy link to block** gives a `[[Note#^id]]` link that opens
the note at that block; the menu also says how many copies a block has.

- A copy reaches only notes of the **same folder**. For a file opened on its own, only its own blocks.
- A block that contains a copy of itself is cut off there, and copies more than four deep are not
  followed.
- Block ids are hidden in a page and in the reading view. Duplicating a block gives the copy no id.
- A task that is linked to Google ends in `^gt-…`. Copying a link to it gives the block its own id in
  front of that one, so unlinking the task later does not break the link.
- Links and pictures in a copy lead where they lead in the original note.
- In an SSH folder, copies are read again when the note is opened again.

**Buttons** (`/button`) hold some Markdown, for example a new to-do. A click puts it below the button,
above it or at the end of the page, as ordinary blocks; one `Ctrl+Z` takes it back. `{{date}}`,
`{{time}}`, `{{title}}` and `{{cursor}}` work as in templates. A button only inserts text: it never
runs anything or opens a link. Change it with the **⋯** beside it. In the reading view and in exported
files it shows as a label; on paper it is left out.

**Web bookmarks** (`/bookmark`, or **Create bookmark** after pasting an address on an empty line, or
**Turn into bookmark** on a link) make a card with the page's title, description and host name.
**NoteDeck visits the website only when you choose this (or Refresh details): the site then sees your
internet address and the address you asked for, with no cookies and nothing about you or your note.**
It is never visited when you paste or open a note, and no pictures are loaded. Addresses on your own
computer or network are not visited, and a system proxy is not used; when the page can't be read, the
card shows the address.

**Comments** are remarks about a note that stay out of it: the file never changes because of one.

- Select some words and press **Comment** in the toolbar over them, or `Ctrl+Shift+M`. Without a
  selection, `Ctrl+Shift+M` (or **Comment** in a block's **⋮⋮** menu) comments on the whole block.
  **Comment on this page** is in the comments panel.
- Commented words are underlined, a commented block has a mark at its right. A click opens the thread.
- The **comments button** beside **Info** shows the number of open comments and opens the panel: threads
  in the order of the text, **Reply**, **Edit**, **Delete**, **Resolve**, and a list of the resolved
  ones. It takes the place of the companion note while it is open. `Ctrl+Enter` sends what you type.
- A comment finds its words again after the text around them changed, also outside NoteDeck. When the
  words are gone, the comment is kept under **Text removed** with what it was about.
- Comments are stored with the folder's data (`.notedeck`, like tags), so they are in a shared or
  synced folder too, and follow the note when you rename or move it in NoteDeck. There are no names:
  NoteDeck has no accounts. A copy of a note starts without comments.
- They are not in exports or on paper, and AI clients connected to NoteDeck cannot read them. Search
  finds their words.
- Other Markdown notes show comments too, in the reading view and in Live and Source mode, and
  `Ctrl+Shift+M` adds one there.
- When two computers changed the same comment, the newer change wins, part by part (text, resolved,
  place). A deleted comment stays deleted. A version of NoteDeck without comments leaves them out of
  `meta.json` when it writes it; computers that have them put them back the next time they write.

**Icon, cover and look of a page.** Point at the space above the title:

- **Add icon** picks an emoji. It also shows in the file list, the tabs and the search results.
- **Add cover** puts a colour, a gradient or a picture of yours across the top. **Reposition** moves the picture.
- **⋯ (Page settings)** has the font (**Sans**, **Serif** or **Mono**), **Small text**, **Full width** and **Lock page**.

![The settings of a page, with an icon and a cover](screenshots/guide/page-settings.png)

A **locked** page can be read, selected and copied, but not changed by accident. **Unlock** is at the top of the page.
All of this is kept in the front matter, so it moves with the file: `icon`, `cover`, `font`, `small_text`,
`full_width` and `locked`.

**Code blocks.** Point at a code block for its buttons: choose the language, copy the code, wrap long lines, and under
**⋯** show line numbers, duplicate or delete the block.

![The buttons of a code block](screenshots/guide/code-block.png)

**The marks at the right edge** stand for the headings of a long note. Point at them to see the names, and click
one to go there.

**Make an existing note a page:** right-click it, or press **⋯**, and choose **Open as page**. **Open as
normal note** switches it back. Only the line in the front matter changes. This is not offered for a file
opened on its own, without its folder.

---

## 5. Links, backlinks and the graph

Folders put each file in *one* place. Links connect files across folders: a note can belong to a lecture, a project and an
idea at the same time. Backlinks and the knowledge graph are made from these links, automatically.

### Link to any file

**When you need it:** whenever you write something that another file explains better.

1. Open a Markdown note and press **Edit**.
2. Type `[[`. A list opens.
3. Type a part of the file name and choose the file with the arrow keys and `Enter`. You can link to every file type, not
   only notes.
4. Click the link to open the file.

![Suggestions while typing a link](screenshots/guide/link-menu.png)

| Link | Goes to |
|---|---|
| `[[Garden experiment]]` | a note |
| `[[Budget.xlsx]]` | any other file |
| `[[Budget.xlsx\|the numbers]]` | the same file, shown as "the numbers" |
| `[[Garden experiment#Steps]]` | a section of a note |

- You don't need the ending `.md` for notes. For other files write it: `[[Budget.xlsx]]`.
- If two files have the same name, the one in the same folder is used. To choose, write the folder: `[[Study/Notes]]`.
- If you rename or move a file in NoteDeck, the links to it are updated. (Not in SSH libraries.)
- If you click a link to a note that doesn't exist, NoteDeck offers to create it.

### Backlinks: who links here?

**When you need it:** you open a file and want to know where you used it, or you want to check what depends on it before
you delete it.

1. Open the file. This can also be a PDF or a spreadsheet.
2. Press **Info** (`Alt+N`).
3. Press **Backlinks**. You see every file that links here, with the sentence around the link.
4. Click one to open it.

![The backlinks of a note](screenshots/guide/backlinks.png)

### Embeds: show part of a file inside a note

**When you need it:** a report needs a table that is kept in Excel. An embed shows the numbers saved in the file, so you never
copy them by hand.

1. Write a normal link: `[[Budget.xlsx]]`.
2. Put `!` in front of it.
3. Add `#` and the part you want, such as the sheet and the cells.

| Embed | Shows |
|---|---|
| `![[Budget.xlsx#Budget!A1:D5]]` | these cells of the sheet "Budget" |
| `![[Neural networks.pdf#page=2]]` | a card that opens the PDF on page 2 |
| `![[paper.tex#eq:loss]]` | the LaTeX source at that label |
| `![[Study guide.html]]` | the web page, in a sandbox |

![Cells of a spreadsheet and a PDF page inside a note](screenshots/guide/embeds.png)

### Small widgets

**When you need it:** a calculator, a quiz or a small demonstration inside a note.

1. Type `/` and choose **HTML Live Block**.
2. Write HTML and JavaScript between the two lines.
3. Move the cursor out of the block. The widget runs. **Edit** takes you back to the code.

The widget works offline and can't reach your files.

![A widget with a button inside a note](screenshots/guide/htmllive.png)

### Build your first knowledge graph

A knowledge graph is a map of your files. Each **dot** is a file and each **line** is a link between two files. You don't
draw it: NoteDeck makes it from the `[[links]]` in your notes.

**When you need it**

- **Studying:** see which topics belong together, and which one everything depends on.
- **Research:** connect papers (PDF), your notes and your data.
- **Projects:** see which plans, reports and spreadsheets belong to a project.
- **Tidying up:** find topics that are hardly connected to anything.

You don't need it for a few files that have nothing to do with each other. It becomes useful from about ten linked notes.

**The example.** We build a graph for a biology course. The library has two files at the start: a lecture (PDF) and a
table (CSV). You can do the same with your own files.

#### Step 1: make a main note

Press `Ctrl+N`, type the name of your subject and press **Create**. This note will be the centre of the map.

![Creating the note Biology](screenshots/guide/kg1-create.png)

#### Step 2: link the files you already have

Write a sentence. Where you want a link, type `[[` and a part of the file name, then choose the file.

![Typing part of a name and choosing the lecture](screenshots/guide/kg2-link.png)

#### Step 3: link the topics you want to write about

Write the names of your topics as links too, even if these notes don't exist yet:

```markdown
# Biology

This course explains how plants live and grow.

See [[Lectures/Lecture 1.pdf]] and the numbers in [[Leaf counts.csv]].

Main topics: [[Photosynthesis]], [[Plant cells]] and [[Water]].
```

![The finished main note](screenshots/guide/kg3-note.png)

#### Step 4: open the graph

Press the graph button in the icon rail (three connected dots), or `Ctrl+K` and choose **Open link graph**.

![The first graph with three files](screenshots/guide/kg4-first-graph.png)

You see three dots: the note, the lecture and the table. The three topics are not there yet, because **a file must exist
before it can be in the graph**.

#### Step 5: create the missing notes from the links

Go back to the main note and click **Photosynthesis**. NoteDeck asks whether to create the note. Press **Create**.

![NoteDeck offers to create the note](screenshots/guide/kg5-create-from-link.png)

#### Step 6: link the topics to each other

This is the most important step. If only the main note has links, the graph is just a star. Write in each topic how it is
connected to the others:

![The note Photosynthesis links to two other topics](screenshots/guide/kg6-second-note.png)

Do the same for your other topics. In the example:

| Note | Links to |
|---|---|
| Photosynthesis | Plant cells, Water |
| Plant cells | Photosynthesis, Lecture 1.pdf |
| Water | Roots |
| Roots | Water, Soil |
| Exam plan | Photosynthesis, Roots, Lecture 1.pdf |

#### Step 7: look at the finished graph

![The finished graph with nine files](screenshots/guide/kg7-full-graph.png)

**How to read it**

| You see | It means |
|---|---|
| A bigger dot | More files are linked to it. Here "Biology" is the most connected. |
| The colour | The type of file; the list at the bottom explains it. |
| A ring around a dot | The file you had open last. |
| Files close together | They share many links, so they are probably one subject. |
| A dot with one line at the edge ("Soil") | A topic you have hardly connected yet. |
| The numbers at the top right | How many files and links are shown. |

The library also has a note "Shopping". It is not in the graph, because nothing links to it and it links to nothing.

### Use the graph

**See what belongs to one file.** Point at a dot. Its neighbours stay bright, and a box shows the name, the folder and the
number of linked files. Click the dot to open the file.

![Pointing at Photosynthesis](screenshots/guide/kg10-hover.png)

**Show only one subject.** Open a file, go to the graph and press **Around last file**. You see only the files within two
links of it. This helps in a big library. **All files** shows everything again.

![Only the files around Photosynthesis](screenshots/guide/kg8-around.png)

**Find a file in the graph.** Type a part of its name or folder. If there is one match, `Enter` opens it. If there are
several, `Enter` brings them all into view.

![Finding the file Roots](screenshots/guide/kg9-find.png)

| To do this | Mouse | Keyboard |
|---|---|---|
| Move the map | drag an empty place | arrow keys |
| Zoom | wheel, or `+` and `−` at the bottom right | `+` and `-` |
| Show everything | the button below `−` | `0` |
| Move one file | drag its dot | |
| Open a file | click its dot | |

A bigger library looks like this. Notes, a LaTeX paper, a PDF, slides and tables are connected:

![The graph of a library with many file types](screenshots/guide/graph.png)

### What counts as a link in the graph?

| In the graph | Not in the graph |
|---|---|
| `[[links]]` and `![[embeds]]` in Markdown notes, to any file type | Ordinary Markdown links such as `[text](file.md)` |
| `\input`, `\include` and `\includegraphics` in LaTeX files | `\cite` in LaTeX files |
| | Web addresses, and links inside code |
| | Links to files that don't exist |
| | Links to files in another library: each library has its own graph |

PDF, Word, Excel and other files can't contain such links themselves, but your notes can link *to* them.

### If the graph is empty or a file is missing

1. **"No linked files yet":** no note has a link. Write one with `[[`.
2. **A file is missing:** link it from a note, or write a link in it.
3. **A link doesn't work:** click it in the note. If NoteDeck offers to create a note, the name is wrong. Correct it, or
   choose the file from the list.
4. **The wrong library is shown:** choose the right one in the list above the graph. The list is there if you have more than
   one library.
5. **You just added many files:** wait until they are indexed, or use `Ctrl+K` > **Rebuild the search index**.

### Tips for a useful graph

- Make one main note for each subject and link the topics from it.
- Write *why* files are connected: "It happens in `[[Plant cells]]` and needs `[[Water]]`". You will see this sentence in the
  backlinks.
- One note for one idea gives a clearer map than one long note.
- Link your PDFs and spreadsheets too, not only notes.
- Look at the graph now and then, and connect the dots at the edge.

---

## 6. Working with each file type

| Files | View | Edit |
|---|:---:|:---:|
| Markdown `.md` | ✔ | ✔ |
| Web pages `.html` | ✔ | ✔ |
| LaTeX `.tex` | ✔ | ✔ |
| Jupyter notebooks `.ipynb` | ✔ | ✔ and run |
| Spreadsheets `.xlsx .xlsm .csv .tsv` | ✔ | ✔ |
| Spreadsheets `.xls .ods` | ✔ | – |
| Text and code (`.txt .json .py .rs .js` and more) | ✔ | ✔ |
| PDF | ✔ | highlights |
| Canvas `.canvas` | ✔ | ✔ |
| Word `.docx`, PowerPoint `.pptx` | ✔ | – |
| `.doc .odt .rtf .ppt .odp` | ✔ with LibreOffice installed | – |
| Pictures | ✔ | – |

For anything you can't edit here, use **Open with default app**.

### PDF

You can go to a page, zoom, search and select text. In the dark theme, **Night Paper** dims bright pages.

**When you need highlights:** you read a paper or a script and want to find the important sentences again.

1. Open the PDF and select text with the mouse.
2. A small bar opens. Type a note if you like and press `Enter`, or click **Save**. It uses the colour you used last.
3. Or click a colour: this saves the highlight, and the note, in that colour.

A highlight with a note has a small orange mark at its end. Hold the mouse on it to read the note.

![A note shown while the mouse is on the mark of a highlight](screenshots/guide/pdf-note.png)

The text under a highlight stays dark and easy to read. On Linux you can pinch on a touchpad to zoom.

**Tip:** give each colour a meaning, such as yellow for definitions and pink for questions.

![The highlight colours above selected text](screenshots/guide/pdf-highlight-bar.png)

**Info**, then **PDF Highlights**, lists all highlights. There you can go to the page, change the colour,
add a comment or delete one. The PDF file itself is never changed.

![The list of highlights](screenshots/guide/pdf-highlights.png)

### Scanned PDFs

**When you need it:** a PDF is only pictures of pages, so you can't select or find its words.

1. Open the PDF. A bar says **Some pages are pictures without searchable text**.
2. Choose the language if there is more than one, and press **Recognize text**.
3. Wait: NoteDeck reads one page after another. **Stop** keeps the pages that are done; press the button again later
   to go on from there.

![The bar above a scanned PDF](screenshots/guide/pdf-recognize.png)

Now you can select the text, highlight it, find it with `Ctrl+F`, and find the PDF with `Ctrl+K`.

![A word found in the recognized text](screenshots/guide/pdf-recognized.png)

- **Everything happens on your computer.** Nothing is sent anywhere, and the PDF itself is not changed.
- **If the PDF changes or is deleted,** its recognized text is kept for 90 days, in case the file comes back, and then removed.
- **What reads the text:** Tesseract if it is installed, otherwise what Windows has built in. On Linux install it with
  `sudo apt install tesseract-ocr`, on a Mac with `brew install tesseract`.
- **More languages:** add a language in the Windows settings, or a Tesseract language package.
- Handwriting and poor scans give mistakes. The result is kept in `.notedeck/ocr` and follows the file when you move it.
- Not for PDFs in SSH folders or opened on their own, and not for files over 300 MB.

### Spreadsheets

![A spreadsheet with selected cells](screenshots/guide/sheet.png)

- Press **Edit**, then type to replace a cell, or press `F2` or double-click to change it.
- The line above the grid shows the content or formula of the cell. The tabs below are the sheets.
- Select several cells to see their count, sum and average at the bottom.
- `Ctrl+C`, `Ctrl+X`, `Ctrl+V`, `Ctrl+Z` and `Ctrl+Y` work as usual. Drag a column border to change its width.
- **Copy as LaTeX** copies the selected cells as a LaTeX table.

**Change a value, step by step**

1. Open the file and press **Edit**.
2. Click the cell and type the new value, then press `Enter`.
3. Wait a moment. "Saved" appears at the bottom right, or press `Ctrl+S`.

> **NoteDeck doesn't calculate formulas.** It shows the results that were saved in the file and keeps the formulas. If you
> change a number, totals that depend on it stay the same until you open and save the file in Excel or LibreOffice. A new
> formula, such as `=SUM(B2:B5)`, is shown as text until then.

### LaTeX

![LaTeX source on the left and the PDF on the right](screenshots/guide/latex.png)

Your text is on the left and the finished PDF on the right. It is compiled again while you type. You
don't need to install LaTeX: NoteDeck includes the Tectonic engine.

**When you need it:** papers, a thesis, or anything with many formulas and references.

**The bar above the text**, from left to right: the outline button, the main file of the project, buttons for bold, italic,
headings, lists, math, pictures, tables, citations and links, the state of the PDF (such as **Up to date** or **1 error**),
**Compile**, the three layout buttons and **⋯**.

**Your first document, step by step**

1. Press `Ctrl+N` and choose **LaTeX — article (.tex)** as the type.
2. Press **Create**. The PDF appears on the right when the first build is ready.
3. Write. The PDF is updated when you stop typing.
4. Choose **⋯ > Save the PDF next to the source** when you are finished.

> **The first time takes longer.** The engine downloads the packages it needs from the internet. After
> that they are kept on your computer.

**Suggestions while you type**

![Commands suggested after typing \sec](screenshots/guide/latex-suggest.png)

- Type `\` and the first letters of a command, such as `\sec`. The list has commands, whole environments such as
  `\figure`, and the macros you defined in this file.
- Inside `\ref{` you get your labels, and inside `\cite{` your citation keys. `\begin{` lists the environments.
- Type `/` at the start of a line or after a space for a menu of things to insert, such as a section, figure, table,
  equation or list. Go on typing to narrow it: `/tab` finds the table.
- `Enter` or `Tab` accepts a suggestion. `Tab` then goes to the next place to fill in, and `Esc` closes the list.

![The menu that opens after typing a slash](screenshots/guide/latex-insert.png)

![The labels of the document, suggested inside \ref](screenshots/guide/latex-labels.png)

> Labels and citation keys come only from the open file: `\label`, `\bibitem` and keys you have already cited there. Those in
> other chapters or in a `.bib` file are not suggested, but you can type them and they work as usual.

**Between the source and the PDF**

![After a click on the word "slow" in the PDF, the cursor is on it in the source and the outline marks the section](screenshots/guide/latex-click.png)

- `Ctrl+J` shows the current line in the PDF.
- With the source and the PDF side by side, click a word in the PDF. The cursor goes to that word in the source, also when
  it is in another file of the project.
- When only the PDF is shown, use `Ctrl+click`. It works in both layouts.
- To copy text from the PDF, drag over it or double-click a word, then press `Ctrl+C`. With the source beside it, the
  source also shows the place of the selected text.
- The three layout buttons show the source, both, or the PDF (`Ctrl+Alt+1`, `2`, `3`).

**The file outline**

The panel to the left of the text lists the abstract and the sections of the whole document, also those in other files.

- Click a section to go to it. Click its arrow to fold or unfold what is under it.
- The section you are writing in is marked.
- The **Files** tab lists the files of the project.
- `Ctrl+Alt+O` shows or hides the panel. It is open at first, except in a narrow window, where it would cover the text.

**More**

- `Ctrl+Enter` or **Compile** makes a full build, with bibliography.
- `F12` goes to the file, label or citation under the cursor.
- **Projects with many files:** open any chapter and you still see the whole document. The menu with the
  file name chooses the main file.
- **⋯** has **Save the PDF next to the source**, the compiler log and more. Until you save the PDF,
  nothing is written into your folder.

**When there is a mistake**

![One error is listed under the text, the line is underlined, and the PDF is still there](screenshots/guide/latex-errors.png)

- The state at the top shows the number of errors. They are listed under the text; click one to go to its line.
  **Show log** opens the full compiler log.
- As on Overleaf, NoteDeck goes on after an error when it can. You get a new PDF, also while you type, but parts of it can
  be wrong until you correct the error.
- When no PDF can be made, the last one stays.

**Tables from a spreadsheet.** Put these two lines in the source, then choose **⋯ > Update linked tables**.
NoteDeck writes the table between them, and you can update it whenever the spreadsheet changes.

```latex
% notedeck:table Data/Budget.xlsx#Budget!A1:D6
% notedeck:end
```

Write the path from the folder of the `.tex` file or from the top of the library. `../` is not allowed.

### Jupyter notebooks

![A notebook with code, output and a chart](screenshots/guide/notebook.png)

Notebooks open with their saved results. Nothing runs until you press **Run**.

**When you need them:** to calculate, analyse data or draw charts with Python, and keep the explanation next to the code.

**Run your first cell, step by step**

1. Press `Ctrl+N`, choose **Jupyter notebook (.ipynb)** and press **Create**.
2. Look at the list at the top right. If it says **No kernel**, press **Set up Python (uv)** and wait.
3. Click into a cell and type `1 + 1`.
4. Press `Shift+Enter`. The result appears under the cell, and the state at the top right says **Ready**.

![A notebook after running all cells](screenshots/guide/notebook-run.png)

- `Shift+Enter` runs a cell and goes to the next. `Ctrl+Enter` runs it and stays. `Alt+Enter` runs it and adds a cell.
- **Run all**, **Interrupt**, **Restart** and **Clear outputs** are in the bar. **+ Code** and **+ Markdown** add cells.
- Point at a cell to move it, change its type or delete it.

**Python.** NoteDeck uses the virtual environment of your project (a folder `.venv` that has `ipykernel`, as in the
picture) or an installed Jupyter kernel. If it finds
none, press **Set up Python (uv)** and it makes its own environment. This needs the free tool
[uv](https://docs.astral.sh/uv/) and the internet.

> ⚠️ Code in a notebook can do everything a program on your computer can do. Run only notebooks you trust.

### Web pages (HTML)

![A saved web page](screenshots/guide/html.png)

Pages look as they were made, with their own styles and scripts. They run in a sandbox, so they can't
reach the app or your other files. **Edit** shows the source next to the result.

### Word

![A Word document](screenshots/guide/word.png)

Text, lists, tables, pictures, headers and footnotes are shown. **TOC** lists the headings. Word files are
read-only here.

### PowerPoint

![A PowerPoint file](screenshots/guide/powerpoint.png)

Scroll through the slides. Charts and SmartArt are not drawn; if LibreOffice is installed, press
**High-fidelity preview** to see them.

### Pictures

![A picture in the viewer](screenshots/guide/image.png)

Zoom with `Ctrl` and the mouse wheel, and drag to move the picture. **Fit** fits it to the window.

### Canvas

**When you need it:** you want to draw something: a plan, a diagram or an idea.

Press **Canvas** in the bar at the bottom of the window. This makes a `.canvas` file in the open folder.

![A garden plan drawn on a canvas](screenshots/guide/canvas.png)

| Tool | Key | | Tool | Key |
|---|---|---|---|---|
| Select and move | `V` | | Line | `L` |
| Move the view | `H`, or hold `Space` and drag | | Arrow | `A` |
| Pen | `P` | | Text | `T` |
| Highlighter | `M` | | Sticky note | `N` |
| Rectangle | `R` | | Eraser | `E` |
| Ellipse | `O` | | Delete what is selected | `Delete` |

- Choose the colour, the line width and the background (dots, a grid or plain) at the top.
- `Ctrl+Z` undoes, `Ctrl` with `+`, `-` or `0` zooms.
- **SVG** and **PNG** save the drawing as a picture, and **Copy SVG** copies it.
- Search finds the words in texts and sticky notes.

### Text and code

![A text file with coloured code](screenshots/guide/text.png)

Text files have line numbers and colours. Files that are not UTF-8 text open read-only.

---

## 7. Notes, tags and favorites on any file

### Companion notes

**When you need it:** you want to write something about a file that you can't or don't want to change, such as a PDF from
your teacher.

1. Open any file.
2. Press **Info** or `Alt+N`. A drawer opens on the right.
3. Write. The note is saved automatically.
4. To find it later, search with `in:note`.

The file itself is not changed.

![A companion note next to a PDF](screenshots/guide/companion-note.png)

A dot on **Info** shows that the file has a note. The pencil and the eye switch between writing and the
finished text. The clock shows earlier versions.

### Tags

**When you need them:** to group files that are in different folders, such as everything for one exam.

- Press **+ tag** under the tabs (for LaTeX files: at the right end of the tabs) and type a tag. This works for every file type.
- In Markdown you can also write `#garden` in the text, or `tags: [garden, science]` at the top.
- Click a tag in the sidebar to see all files with it.

### Favorites and recent files

Press the star to add a file to **Favorites**. The star, the clock and the tag in the icon rail open these
lists, also while the sidebar is hidden.

### Flashcards

**When you need them:** you want to remember words, facts or formulas.

**Write a card** in any Markdown note, on one line, with two colons between question and answer:

```markdown
What gas do plants release? :: Oxygen #biology
```

or on several lines:

```markdown
Q: What do plants need for photosynthesis?
A: Light, water and carbon dioxide.
```

**Learn, step by step**

1. Press **Cards** in the bar at the bottom of the window.
2. Read the question, answer it in your head, and press **Show answer**.
3. Say how well you knew it: **Again**, **Hard**, **Good** or **Easy**. The button shows when the card comes back.
4. Go on until **All caught up!** appears. Come back tomorrow.

![A flashcard with its answer](screenshots/guide/flashcards.png)

Cards you know well come back after days, then weeks and months; cards you forget come back at once. Each folder at the top
of your library is a deck. Your notes are never changed: the dates are kept in `.notedeck/flashcards.json`. If you change
the text of a question, it counts as a new card.

### Voice recordings

Open a note and press **Record** in the bar at the bottom. Speak, press **Stop**, listen to it, and press
**Save & Insert into note**. The sound file goes into the `assets` folder beside the note (or where pasted pictures go), and
a player appears in the note.

![The window for recording](screenshots/guide/recorder.png)

The first time, your system may ask whether NoteDeck may use the microphone. Nothing leaves your computer, and speech is not
turned into text.

---

## 8. Search and commands

Press `Ctrl+K`. Search looks at file names and also *inside* Markdown, PDF, Word, PowerPoint, spreadsheets,
notebooks, LaTeX and web pages, and in your companion notes and highlights.

![Results for the word "loss" in five file types](screenshots/guide/search.png)

Choose a result with the arrow keys and press `Enter`. NoteDeck opens the file at the right page or line.
`Ctrl+Enter` opens it for editing.

### Search more exactly

Click the buttons under the search box, or type:

| Type this | To find |
|---|---|
| `"learning rate"` | exactly these words together |
| `basil OR mint` | one or the other |
| `basil -lamp` | basil, but without lamp |
| `(basil OR mint) sun` | groups |
| `ext:pdf` | only PDF files |
| `tag:garden` | only files with this tag |
| `folder:Study` | only files in this folder |
| `prop:status=todo` | only files with this property |
| `in:note` | only companion notes and highlights |
| `-tag:old` | everything without this tag |

![Notes with the status "todo"](screenshots/guide/search-filter.png)

**Match case** and **Whole word** narrow the search.

### Save a search, step by step

**When you need it:** you look for the same thing every week, such as all open projects.

1. Press `Ctrl+K` and type your search, for example `ext:md prop:status=todo`.
2. Press **Save search**, type a name and press **OK**.
3. From now on it is at the top of the list when you press `Ctrl+K`. **Delete** removes it.

![A saved search at the top of the list](screenshots/guide/saved-search.png)

### Commands

Type `>` to list only commands. Almost everything in the app can be started from here.

![The list of commands](screenshots/guide/commands.png)

---

## 9. Folders as a table or gallery

**When you need it:** you have many notes of the same kind, such as projects, books or experiments, and want to compare and
sort them.

Click a folder. The buttons next to its name change how you see it.

**Files** is a simple list.

![A folder as a list of files](screenshots/guide/folder-files.png)

**Table** shows the properties of your notes as columns, like a small database.

![A folder as a table](screenshots/guide/folder-table.png)

**Make a project table, step by step**

1. Put your project notes in one folder.
2. Write the lines below at the very top of each note. You can use any names, not only these.
3. Click the folder and press **Table**. Each name becomes a column.
4. Click the title **Priority** or **Due** to sort.
5. Click a cell, type a new value and press `Enter`. The note is changed too.

```markdown
---
status: in progress
priority: 1
due: 2026-12-28
tags: [garden, science]
---
```

- Click a column title to sort.
- Click a cell to change it. In a Markdown note this changes the lines at the top of the note. For other files the
  value is kept beside the file, which is not changed.
- Filter by type, tag or text, and tick **Include subfolders** to see everything below.

**Gallery** shows a card for each file.

![A folder as cards](screenshots/guide/folder-gallery.png)

### Board

The board puts the files in columns by one property, such as `status`.

![Projects on a board, grouped by status](screenshots/guide/folder-board.png)

- **Drag a card** to another column, or use the menu on the card. The property in the note changes with it.
- **Group by** chooses the property.
- **Add column** makes a column for a new value, and **New** makes a page that already has the column's value.
- A locked page, or a property with several values, can't be moved.

**List** shows the same groups as short rows that fold.

![The same projects as a list](screenshots/guide/folder-list.png)

### Timeline

Each file is a bar from one date to another. Choose the two properties under **Start** and **End**. Write dates like
`2026-12-28`.

![Projects on a timeline](screenshots/guide/folder-timeline.png)

**Week**, **Month** and **Quarter** zoom, and **Today** goes to the red line. Files without a date are listed below.

### Chart

A chart counts the files for each value of a property, or shows the sum or average of a number. It can be a bar, a line
or a ring.

![Hours for each status](screenshots/guide/folder-chart.png)

### Calculate in a table

The last row of the table can calculate: point at it, press **Calculate** and choose sum, average, count and more.

**Add a column that calculates**

1. Press **Formula** at the end of the title row.
2. Give it a name and write the formula with the names of your properties, such as `round(hours / 8, 1)`.
3. Check the preview and press **Save**.

![The window for a formula column](screenshots/guide/folder-formula.png)

You can use `+ - * / %`, comparisons such as `>=`, `&&` and `||`, and `if`, `round`, `abs`, `min`, `max`, `concat`, `len`,
`lower`, `upper` and `coalesce`. For a name with spaces or dashes write `prop("due-date")`.

### Link tables together

Write a link in a property to connect a note to another one:

```markdown
---
hours: 12
goal: "[[Healthy garden]]"
---
```

The table shows the link as a button that opens the note. **Rollup**, next to **Formula**, then adds a column with values
from the linked notes, such as their `budget`.

![A table with links, a formula, a rollup and totals](screenshots/guide/folder-rollup.png)

In the picture, **Days of work** is a formula and **Goal budget** a rollup.

Formulas, rollups and columns you add are remembered for each folder on this computer.

---

## 10. Daily notes, templates and quick capture

### Today's note

**When you need it:** a diary, a work log, or one place for everything that happens today.

Press `Alt+D`. NoteDeck opens the note of today, `Daily/2026-12-23.md` for example, and makes it if it
doesn't exist yet. The folder, the file name and a template can be chosen in **Settings > Daily notes**.

### Templates

**When you need them:** you write the same kind of note often, such as meetings, books or experiments.

**Make and use a template, step by step**

1. Make a folder `Templates` in your library.
2. In it, make a note `Meeting` with the text below.
3. Go to the folder for the new note and press `Ctrl+N`.
4. Type a name and choose **Template: Meeting** as the type.
5. Press **Create**. The name, the date and the time are filled in and the cursor is in the right place.

```markdown
# {{title}}

{{date}} {{time}}

## Agenda

- {{cursor}}

## Decisions
```

![Choosing a template for a new note](screenshots/guide/template-choose.png)

![The note made from the template](screenshots/guide/template-result.png)

> **More than one library?** Choose the library first in **Settings > Daily notes > Library**. Until then your templates
> are not in the list.

These words are filled in:

| Write | You get |
|---|---|
| `{{date}}` | the date |
| `{{time}}` | the time |
| `{{title}}` | the name of the note |
| `{{cursor}}` | where the cursor is placed |

Choose a template in **New File**, or add one to the open note with `Ctrl+K` > **Insert template…**

### Quick capture

For a thought you don't want to lose. Open it with `Ctrl+K` > **Quick capture…** or from the tray icon. Type and press
`Enter` (`Shift+Enter` makes a new line).

![The quick capture window](screenshots/guide/capture.png)

The text is added to today's note with the time, such as `- 12:16 Ask Sam about the lamp timer`. In the settings you
can send it to an inbox file instead. It also works from a terminal, even when NoteDeck is closed:

```bash
notedeck --capture "Ask Sam about the lamp timer"
```

---

## 11. Tasks and calendar

**When you need it:** your tasks are written in many notes, and you want to see all of them in one place.

**Your first task, step by step**

1. In any Markdown note, write `- [ ] ` and what you have to do.
2. Add a date, such as `due:2026-12-28`.
3. Press the check button in the icon rail. The task is in the list under **Today**, **Upcoming** or **Overdue**.
4. Tick it when it is done.

A task is a line that starts with `- [ ]`:

```markdown
- [ ] Measure all pots 📅 2026-12-23 #garden
- [ ] Order more soil due:2026-12-21
- [x] Label the pots
```

`📅 date` and `due:date` are due dates, `⏳ date` is a planned date and `✅ date` is when it was done.

### The task list

The check button in the icon rail collects the tasks of all your notes.

![The task list](screenshots/guide/tasks.png)

- The tabs are **Overdue**, **Today**, **Upcoming**, **No date** and **Done**.
- Tick a task here and its line in the note is ticked too.
- Click the date to change it, or the text to open the note at that line.
- Filter by library, folder or tag.

![Changing the date of a task](screenshots/guide/task-date.png)

Write the date as year-month-day. Leave the box empty to remove the date.

### The calendar

The calendar shows your tasks on their due dates and a link to each daily note. Switch between **Month** and
**Week**. (The coloured events in this picture come from Google; see Part 12.)

![The calendar, month view](screenshots/guide/calendar-month.png)

### Reminders

In **Settings > Daily notes** you can switch on a **Daily task summary**: one notification a day with the tasks that
are due or overdue. It needs no Google account, but NoteDeck must be running.

---

## 12. Google Tasks and Calendar (optional)

**When you need it:** you want your tasks on your phone, or your appointments next to your notes. You don't need it to use
NoteDeck. Nothing goes to Google until you sign in.

### Sign in

1. Open **Settings > Google**.
2. Tick **Tasks**, **Calendar** or both.
3. Press **Sign in with Google** and finish in your browser.

If the page says that this build has no Google client of its own, follow [GOOGLE_SETUP.md](GOOGLE_SETUP.md) first.

![Google settings after signing in](screenshots/guide/google-connected.png)

Then choose which list gets your tasks (**Send tasks to**), and which lists and calendars are shown.

### Tasks

![Tasks from notes and from Google](screenshots/guide/tasks-google.png)

**Send your first task, step by step**

1. In **Settings > Google**, choose a list under **Send tasks to**.
2. Open the task list, point at a task and press **Send to Google**.
3. The task is in Google Tasks after the next sync. Press **Sync now** if you don't want to wait.

Good to know:

- **Send to Google** copies a task to Google Tasks. From then on the text, the date and the tick are kept the same on
  both sides. A short ID such as `^gt-ab12cd` is added to the line; leave it there.
- Press **Select** to send several tasks.
- Tasks made in Google are marked with a **G**. **Add to note** writes one into a note.
- If both sides changed, NoteDeck asks which to keep. Deleting a task in Google never deletes text in your notes.

### Events

![The calendar, week view](screenshots/guide/calendar-week.png)

Press **New event**, the **+** of a day, or click or drag on an empty time in the week view.

![The form for a new event](screenshots/guide/new-event.png)

Click an event for its details, to change or delete it.

![The details of an event](screenshots/guide/event.png)

- For an event with guests, you choose whether Google emails them about a change.
- Events organised by other people are usually read-only.
- Changes made offline wait and are sent later.
- **Create meeting note** makes a note for the event, by default in the folder `Meetings`. The button then becomes
  **Open meeting note**. The note contains the names or emails of the guests, so be careful with shared folders.
- **Event reminders** show a notification before an event, while NoteDeck is running.

### When and what is synced

NoteDeck syncs after it starts, every 5 minutes, shortly after you change a linked task, and when you press **Sync now**.
Only the tasks you send and the events you change are uploaded, never the rest of your notes. **Disconnect** in the
settings signs you out; your notes stay as they are.

---

## 13. Changing many files at once

**When you need it:** a name, a word or a tag changed, and it is in many notes.

Both tools are in the command list (`Ctrl+K`, then `>`). Nothing changes until you press the last button.

### Find and replace in all files

![Preview of a replacement in two files](screenshots/guide/bulk-replace.png)

1. Type the text to find and the new text.
2. Press **Preview**. Remove the tick from every match you want to keep as it is.
3. Press **Replace**.

It works in Markdown, HTML, LaTeX and text files; spreadsheets, companion notes and SSH libraries are not included.

### Rename or merge a tag

![Preview of renaming a tag](screenshots/guide/bulk-tag.png)

This changes the tag everywhere. If the new name is already a tag, the two are merged. Tags below it, such as
`#work/ideas`, are renamed too.

**Undo** takes back the last change of this kind, until the next one or until you close NoteDeck. After that, use the
version history.

---

## 14. Export and print

**When you need it:** you want to give a note to somebody who doesn't have NoteDeck, or print it.

**Make a PDF of a note, step by step**

1. Open the note and choose **⋯ > Print…**
2. In the print dialog, choose "Save as PDF" (or "Print to File") instead of a printer.
3. Choose where to save it.

Open the menu of a file (**⋯** or right-click):

| Item | For | Result |
|---|---|---|
| **Export as HTML…** | Markdown, notebooks | one file with all pictures inside, for any browser |
| **Export as Word…** | Markdown | a `.docx` file; shown only if [Pandoc](https://pandoc.org) is installed |
| **Print…** | Markdown, notebooks, HTML, Word, PDF | the print dialog, where you can also save as PDF |

A PDF file opens in your PDF program for printing.

---

## 15. Keeping your work safe

### Version history

NoteDeck keeps earlier versions of the files it changes: one before the first save, then at most one every 5 minutes, and
always before something bigger such as a restore.

**When you need it:** you deleted a paragraph yesterday and want it back.

**Get back an earlier version, step by step**

1. Open the file and choose **⋯ > Version history…**
2. Click a version on the left. **Changes** shows the differences and **Full text** the whole text.
3. Press **Restore**, or **Save as a copy** if you want to keep both.

![Comparing an earlier version](screenshots/guide/version-history.png)

Red lines are only in the old version and green lines only in the current file. **Restore** brings the old version back and
keeps the current one in the history. **Save as a copy** writes it to a new file.

Versions are kept for 30 days and up to 1 GB, which you can change in **Settings > History**. Changes made by other
programs are not recorded.

### When another program changes the same file

If you have no unsaved text, NoteDeck simply shows the new version. If you do, it asks:

![The question when a file changed on disk](screenshots/guide/conflict.png)

| Button | What happens |
|---|---|
| **Compare** | Shows the differences first. |
| **Load theirs** | Takes the version on disk and drops your text. |
| **Keep mine** | Saves your text over the version on disk. |
| **Save mine as a copy** | Keeps both. Choose this if you are not sure. |

### After a crash

Unsaved text is stored a few seconds after you type. If the app or the computer stops, the next start shows this window:

![Unsaved changes after a crash](screenshots/guide/recovery.png)

1. Press **Compare** to see what is different.
2. Press **Restore** to put your text back into the file. The version that was there is kept in the version history.
3. Press **Discard** only if you are sure that you don't need the text. It is deleted for good.

---

## 16. Source control with Git

**When you need it:** you want a full history of your notes, a copy on a server, or the same notes on two computers. If you
only want to undo a mistake, the [version history](#15-keeping-your-work-safe) is enough.

The branch button in the icon rail opens the Source control panel. You need [Git](https://git-scm.com) on your
computer.

**Which repository you see.** Your library can be a repository, or it can have repositories in its folders. The panel
shows the repository of the file or folder that you have open. If there is more than one, you can also choose one from
the list at the top. If there is no repository at all, the panel offers **Create repository**. It makes the repository
in the library folder.

![The source control panel](screenshots/guide/git.png)

**Save your changes with Git, step by step**

1. Click a file to see its changes.
2. Point at a file to stage it or discard its changes. If you stage nothing, everything is committed.
3. Type a message and press **Commit all changes**.
4. **Pull** gets commits from the server and **Push** sends yours. The number on a button, such as **Pull 2**, says how
   many commits wait.

![The changes in one file](screenshots/guide/git-diff.png)

**Check for new commits.** Press the refresh button at the top of the panel. NoteDeck then asks the server, and the
numbers are up to date. It does not ask the server by itself. If it cannot reach the server, the panel says so and
still shows what is on your computer.

**See the history.** The list under your changes shows the commits, newest first. **Load more** shows older ones.
**Not pushed** marks a commit that is only on your computer. Commits that wait on the server are in the group
**To pull**. Click a commit to see its full message, author, date and files. Click a file to see what that commit
changed in it.

![A commit with its author, date and changed files](screenshots/guide/git-commit.png)

**Pull and push automatically** does step 4 on a timer. NoteDeck never commits for you, except in a shared folder (see below). This setting is only for the
repository of the library folder, not for repositories in folders inside it.

**Connect a server (once).** NoteDeck can't make the repository on the server for you. Make an empty one, for example on
GitHub, then type this in a terminal in your library folder, with your own address:

```bash
git remote add origin https://github.com/you/my-notes.git
```

**On two computers:** press **Pull** before you start and **Push** when you finish.

**Share a folder with another person**

New to Git or GitHub? [Share a folder, step by step](https://snehangshu2002.github.io/notedeck/share.html) has the full
setup. The information button in the sharing windows opens the same page.

1. On GitHub, make a new private repository. Leave it empty.
2. In NoteDeck, right-click a folder in the sidebar and choose **Share folder**.
3. Paste the address of the repository and press **Share**. NoteDeck shows a link.
4. On GitHub, add the other person under **Settings > Collaborators**.
5. The other person accepts the invitation, chooses **Join Shared Folder**, pastes the link and picks a place on their
   computer.

Git on each computer must already be signed in to GitHub, and must know your name and email.

![The Share folder window](screenshots/guide/share-dialog.png)

**What happens then.** In a shared folder NoteDeck commits your saved edits by itself, then pulls and pushes them. You
do not press anything. Everyone who has access can also see old versions of the files. To stop it, untick **Commit my
changes automatically** in the Source control panel (or **Pull and push automatically**).

**When two people change the same thing.** Changes in different places, also different words of one line, are joined.
If you both changed the same words, NoteDeck shows a message with a **Choose** button. For each file pick **Keep
mine**, **Keep theirs** or **Keep both**. Until you choose, your files stay as they are and nothing is sent. Joining
needs Git 2.38 or newer.

![Choosing what to keep when both changed the same words](screenshots/guide/share-choose.png)

The `.notedeck` folder (tags and companion notes) is not sent. Libraries opened over SSH, folders that are already in a
Git repository, and files over 100 MB cannot be shared.

---

## 17. Folders on another computer (SSH)

**When you need it:** your files are on a server at work or at university, or you want to write in a file together with other
people. The other computer must allow SSH connections, and you need an account on it.

![The SSH panel](screenshots/guide/ssh.png)

1. Press the server button in the icon rail.
2. Type the address, such as `user@host:/path/to/folder`. Hosts from your `~/.ssh/config` work too.
3. Leave the password empty if you use an SSH key, and press **Connect**.

The files stay on the other computer. The password is forgotten when you close NoteDeck.

**Writing together.** When several people open the same Markdown, LaTeX or text file of an SSH library, they edit it
together and see each other's cursors. Their pictures appear at the top right; click one to go to that person's
cursor. This needs a Linux server (x86_64 or ARM64).

**Not available in SSH libraries:** updating links after a rename, changing tasks from the task list, sending tasks to
Google, and find and replace in all files.

---

## 18. Settings

Open the settings with the gear at the bottom of the icon rail. Changes apply at once, except on the History page, where you
press **Apply**.

### Appearance

![Appearance settings](screenshots/guide/settings-appearance.png)

Choose light, dark or the theme of your system, and whether document pages are dimmed in the dark theme. **Import
theme…** loads your own colours and fonts from a JSON file.

#### Make your own theme

1. Under **Custom themes**, click **What the JSON file looks like**.
2. Click **Save example file…** and choose where to save it.
3. Open the file in any text editor. Change `name` and the colours, then save.
4. Click **Import theme…** and choose your file. NoteDeck starts to use it at once.

![The help for theme files in the settings](screenshots/guide/settings-theme-file.png)

To change a theme later, edit the file and import it again. A theme with the same `name` is replaced. NoteDeck keeps its
own copy, so you can move or delete the file afterwards.

This is the example:

```json
{
  "name": "My theme",
  "base": "light",
  "colors": {
    "bg": "#f6f1e7",
    "sidebar": "#efe8da",
    "surface": "#fcf9f2",
    "sunken": "#e9e1d0",
    "hover": "rgba(80, 55, 30, 0.06)",
    "active": "rgba(80, 55, 30, 0.12)",
    "selected": "rgba(80, 55, 30, 0.09)",
    "text": "#2b2520",
    "textMuted": "#5c5248",
    "textFaint": "#7d7266",
    "border": "#e2d9c8",
    "borderStrong": "#cdc0a9",
    "accent": "#8a4b2a",
    "accentText": "#ffffff",
    "accentSoft": "rgba(138, 75, 42, 0.14)",
    "danger": "#b42318",
    "warn": "#a15c07",
    "ok": "#3f7d32",
    "highlight": "#f6dd8b",
    "highlightText": "#2b2520",
    "highlightActive": "#e9a23b"
  },
  "fonts": {
    "ui": "IBM Plex Sans, Inter, sans-serif",
    "mono": "IBM Plex Mono, JetBrains Mono, monospace"
  },
  "radius": 8
}
```

Keep the quotes, commas and brackets. JSON files cannot hold comments.

| Key | Meaning |
|---|---|
| `name` | Needed. The name shown in Settings, up to 48 characters |
| `base` | `"light"` or `"dark"`: the built-in theme that yours starts from. Without it, dark |
| `colors` | The colours in the table below. Leave one out to keep the colour of the base theme |
| `fonts.ui` | Font of menus and buttons: names separated by commas. The font must be installed |
| `fonts.mono` | Font of code, where all letters are equally wide |
| `radius` | How round the corners are: a number from 0 (square) to 16. Without it, 8 |

| Key in `colors` | What it colours |
|---|---|
| `bg` | Page background |
| `sidebar` | Sidebar, top bar and status bar |
| `surface` | Menus, windows and text boxes |
| `sunken` | Area behind PDF pages and slides, and code boxes |
| `hover` | Row or button under the mouse |
| `active` | Chosen search result or task tab |
| `selected` | The open file in the sidebar, and buttons that are switched on |
| `text` | Main text |
| `textMuted` | Less important text |
| `textFaint` | Faint text, such as hints |
| `border` | Thin lines |
| `borderStrong` | Stronger lines, such as box edges |
| `accent` | Main buttons and the outline of the active box |
| `accentText` | Text on main buttons |
| `accentSoft` | Light tint of the accent colour |
| `danger` | Errors and delete buttons |
| `warn` | Warnings, such as unsaved changes |
| `ok` | Success messages, such as saved |
| `highlight` | Search results |
| `highlightText` | Text of search results |
| `highlightActive` | The search result you are on |

A colour can be written as `#rgb`, `#rgba`, `#rrggbb`, `#rrggbbaa`, `rgb()`, `rgba()`, `hsl()` or `hsla()` with numbers, or as
one of these words: `transparent`, `black`, `white`, `gray`, `grey`, `silver`, `red`, `maroon`, `orange`, `gold`,
`yellow`, `green`, `olive`, `teal`, `navy`, `blue`, `purple`, `brown`, `tan`, `beige`, `ivory`, `linen`, `wheat`. A wrong
value stops the import, and the message says which key is wrong.

### Editor

![Editor settings](screenshots/guide/settings-editor.png)

The text size, whether files open for reading or editing, where pasted pictures go, and automatic saving. If you switch
automatic saving off, press `Ctrl+S`.

### LaTeX

![LaTeX settings](screenshots/guide/settings-latex.png)

Use the included Tectonic, or pdfLaTeX, XeLaTeX or LuaLaTeX if installed. **Show build files** lists files such as `.aux`.

### Daily notes

![Daily notes settings](screenshots/guide/settings-daily.png)

The folder and name of daily notes, the templates folder, where quick capture writes, and the daily task summary.

### Folders

![Folder settings](screenshots/guide/settings-libraries.png)

Open, rename or close folders. Closing one only takes it out of NoteDeck: the files on disk are not deleted.

### History

![History settings](screenshots/guide/settings-history.png)

How long versions are kept and how much space they may use. Lower limits delete older versions for good.

### Google

![Google settings before signing in](screenshots/guide/settings-google.png)

See [Part 12](#12-google-tasks-and-calendar-optional).

### AI access

AI clients such as Claude Desktop, Claude Code, Cursor and VS Code can work on your libraries through NoteDeck. They use the
Model Context Protocol (MCP). This is off until you switch it on.

1. Open **Settings > AI access** and switch on **Let AI clients use NoteDeck**.
2. Choose for each library: **No access**, **Read only** or **Read and write**. A new library starts with no access.
3. Under **Connect a client**, copy the configuration into the client's MCP settings, or run the Claude Code command in a
   terminal. In VS Code, write `servers` instead of `mcpServers`.
4. Restart the client. Ask it, for example, "What is in my NoteDeck libraries?"

![AI access, with one library open for reading](screenshots/guide/settings-ai.png)

![The configuration to copy into an AI client](screenshots/guide/settings-ai-connect.png)

**What a client can do.** List, search and read all files. With write access also create, change, move and delete them: text
files of any type, spreadsheets, notebooks, and Word, PowerPoint and PDF files made from Markdown. In an existing Word or
PowerPoint file it can replace text; an existing PDF can only be replaced as a whole. It can also use tags, companion notes,
tasks, daily notes and the version history. Creating PDFs needs LaTeX, like LaTeX documents.

**What protects your files**

- Changed files keep their earlier version in the [version history](#version-history). Deleted files go to the system trash;
  a client can't restore them from there, but you can.
- A client can only change a file that it has read as it is now, so it can't overwrite a change it hasn't seen.
- A file with unsaved text in a NoteDeck window is not changed.
- Hidden folders such as `.git` and `.notedeck` are closed.

**Good to know**

- NoteDeck doesn't have to be open, except for libraries on another computer (SSH).
- What a client reads goes to the AI service it uses. Open only the libraries you want to share with it.
- **Let AI clients run code** is a switch of its own. It lets a client run notebook cells and compile LaTeX. Both can read and
  change files outside your libraries, so leave it off unless you trust the client. Without it, formulas in PDFs made from
  Markdown appear as text.

### AI assistant

The assistant is inside NoteDeck. (**AI access**, above, is for AI programs outside it.) It can summarize a note,
improve, rewrite, continue or translate selected text, and answer questions about your notes. It is off until you set it up.

**Set it up**

1. Open **Settings > AI assistant** and switch it on.
2. Choose the provider. **Anthropic** uses Claude and needs an API key from <https://platform.claude.com>, which is billed by
   Anthropic. **OpenAI-compatible server** can be a program on your own computer, such as Ollama:
   `http://localhost:11434/v1`, with the name of your model.
3. Paste the key and press **Save key**. It is stored in the keyring of your system, not in a file.

![The settings of the assistant](screenshots/guide/settings-assistant.png)

**Use it**

1. Open a note and press the star-shaped **AI assistant** button at the top right, or choose it with `Ctrl+K`.
2. Press **Summarize**, or select text in the editor and press **Improve**, **Rewrite**, **Continue** or **Translate**.
3. Read the answer. **Insert below**, **Replace selection** or **Copy** uses it; otherwise nothing changes.

![A summary of the open note](screenshots/guide/ai-summarize.png)

**Ask my notes** looks for matching passages, sends them with your question, and lists the notes it used. It only reads
folders you allow: under **Folders that Ask my notes may search**, choose at least **Read only**.

![A question, its answer and the notes used](screenshots/guide/ai-ask.png)

**What is sent**

- Nothing until you press a button. The first time, NoteDeck asks and names the address.
- **Summarize** sends the open note, the buttons for selected text send only that text, and **Ask** sends your question with
  at most 8 passages.
- With a server on your own computer, nothing leaves it.
- The assistant can't change files or start anything. AI makes mistakes, so check what matters.
- The folder access is the same setting as under **AI access**: AI programs outside NoteDeck get it too if you have switched
  them on.

### Web clipper

A browser extension that saves the page you are reading as a Markdown note: the article, the selected text, or a bookmark.

**Set it up**

1. Open **Settings > Web clipper**, switch it on and copy the pairing code.
2. Download the source code of NoteDeck from [GitHub](https://github.com/snehangshu2002/notedeck) (**Code > Download ZIP**) and unpack it. The extension is the
   folder `clipper`; keep it where it can stay.
3. **Chrome or Edge:** open `chrome://extensions` or `edge://extensions`, switch on **Developer mode**, press **Load
   unpacked** and choose the folder `clipper`.<br>**Firefox:** open `about:debugging`, choose **This Firefox**, then **Load
   Temporary Add-on**, and pick `manifest.json` in that folder. Firefox forgets it when it closes, and the clipper has not been tested there yet.
4. Click the extension's button, paste the code and press **Pair**.

![The web clipper settings with the pairing code](screenshots/guide/settings-clipper.png)

**Save a page:** click the button, choose the folder, add tags if you like, and press **Save**.

![The clipper with an article ready to save](screenshots/guide/clipper.png)

- NoteDeck must be running, and not locked.
- The note keeps the address of the page and the date. Pictures stay links to the web; they are not downloaded.
- The extension reads a page only when you click its button, and talks only to NoteDeck on your computer.
- **New pairing code**, or switching the clipper off, ends the connection.

### App lock

**When you need it:** other people can reach your computer while you are away from it.

Open **Settings > Security**, type a PIN or password twice (at least 4 characters) and press **Enable App Lock**. NoteDeck then asks for it
when it starts, after the time you choose without use, and when you press `Ctrl+Alt+L` or **Lock** at the bottom.

![NoteDeck while it is locked](screenshots/guide/lock-screen.png)

> **This hides the window; it does not encrypt your files.** Anyone who can open the folder in another program can still read
> them. To protect the files, use the encryption of your system, such as BitLocker, FileVault or LUKS.

If you forget the PIN, close NoteDeck and delete `applock.json` in the folder for version history and drafts listed in
[Part 20](#20-where-your-data-is-kept). Your notes are not affected.

### Updates

NoteDeck asks GitHub shortly after it starts, and then every 12 hours, whether there is a newer version. It sends nothing
about you or your notes, and when you are offline nothing happens. **Settings > Updates** shows your version, has
**Check now**, and has a switch that turns the automatic checks off.

![The Updates page in the settings](screenshots/guide/settings-updates.png)

What you do next depends on how you installed NoteDeck:

| Installed with | What happens |
|---|---|
| Windows `-setup.exe`, or the Linux AppImage | The update is downloaded in the background and its signature is checked. Then **Relaunch to update** appears at the bottom of the sidebar. Click it: your open notes are saved, the update is installed and NoteDeck opens again. |
| apt or the `.deb` on Linux | **Update available** appears at the bottom of the sidebar. It opens [a page with the command](https://snehangshu2002.github.io/notedeck/update.html). Once you have run it, the button becomes **Relaunch**. |
| Windows `.msi`, or a package of another distribution | You see a notice with a link to the release page. |
| Mac (beta) | It does not look for updates. Download the new disk image, quit NoteDeck and replace it in Applications. |

!["Relaunch to update" at the bottom of the sidebar](screenshots/guide/update-ready.png)

The **What's new** button at the top right shows the version and its changes.

![What's new, with the changes of the version](screenshots/guide/whats-new.png)

The version numbers in these pictures are examples.

> Version 0.3.1 and older have no update check. Update them once by hand: install the newest version as described in
> [Install](#install).

---

## 19. Keyboard shortcuts

Press `F1` in the app to see your shortcuts. The tables below show the keys you start with.

![The shortcuts window](screenshots/guide/shortcuts.png)

### Change or create a shortcut

1. Open **Settings > Keyboard shortcuts**. You can also press `F1` and then **Change shortcuts…**.
2. Find the command. Type a name or a key in the filter box to make the list shorter.
3. Press **Change**, or **Set key** if the command says **Not set**.
4. Press the new keys. Press `Escape` if you want to cancel.

![The page with all shortcuts](screenshots/guide/settings-shortcuts.png)

![Setting a key for "Open tasks"](screenshots/guide/shortcut-record.png)

The new key works at once, in every open window, and buttons and menus show it.

- **Add** gives the command one more key. A command can have up to four.
- **Remove** leaves the command without a key.
- **Reset** gives the command its first key again. **Reset all…** does this for every command.

Commands under **More commands**, such as **Open tasks** or **Open calendar**, have no key until you set one.

### Which keys you can use

- Use `Ctrl` or `Alt` with another key, or one of `F1` to `F12`.
- `Escape`, and `Tab` or `Enter` on their own, can't be used.
- `Ctrl+C`, `Ctrl+X`, `Ctrl+V`, `Ctrl+A`, `Ctrl+Z` and `Ctrl+1` to `Ctrl+9` keep their normal use.
- If another command already has the key, NoteDeck asks whether to move it. Two commands never share a key.
- Some keys belong to the editor and the viewers, such as `Ctrl+B` for bold. You can't change those. NoteDeck warns
  you if you pick one of them for a command.
- In the text editor, `Ctrl+S`, `Ctrl+F` and `Ctrl+E` keep working even if you give these commands other keys.

![NoteDeck asks before it moves a key that is in use](screenshots/guide/shortcut-in-use.png)

**General**

| Keys | Action |
|---|---|
| `Ctrl+K` or `Ctrl+P` | Search and commands |
| `Ctrl+N` | New File |
| `Ctrl+O` | Open File |
| `Ctrl+Shift+O` | Open Folder |
| `Alt+D` | Today's note |
| `F2` | Rename the open file |
| `F1` or `Ctrl+/` | Keyboard shortcuts |

**Tabs and history**

| Keys | Action |
|---|---|
| `Ctrl+Tab` or `Ctrl+PageDown` | Next tab |
| `Ctrl+Shift+Tab` or `Ctrl+PageUp` | Previous tab |
| `Ctrl+1` to `Ctrl+9` | Go to a tab (9 is the last one) |
| `Ctrl+W` | Close the tab |
| `Ctrl+Shift+T` | Reopen the last closed tab |
| `Alt+Left`, `Alt+Right` | Back, forward |

**View**

| Keys | Action |
|---|---|
| `Ctrl+E` | Switch between view and edit; in the Markdown editor, between Live, Split and Source |
| `Ctrl+F` | Find in the document |
| `Alt+N` | Companion note |
| `Ctrl+\` | Show or hide the sidebar (also `Ctrl+B` while not editing) |
| `F11` | Focus mode |
| `Ctrl+Plus`, `Ctrl+Minus`, `Ctrl+0` | Zoom a PDF or picture in, out, to fit |

**Editing**

| Keys | Action |
|---|---|
| `Ctrl+S` | Save |
| `Ctrl+B`, `Ctrl+I` | Bold, italic (Markdown, LaTeX) |
| `Ctrl+K` | Link (while writing Markdown) |
| `` Ctrl+` `` | Code (Markdown) |
| `Ctrl+Enter` | Markdown: tick a task. LaTeX: compile. Notebook: run the cell |
| `Ctrl+M` | LaTeX: math in the line |
| `Ctrl+J` | LaTeX: show this line in the PDF |
| `F12` | LaTeX: go to the file, label or citation |
| `Ctrl+Alt+1`, `2`, `3` | LaTeX: source, both, PDF |
| `Ctrl+Alt+O` | LaTeX: show or hide the file outline |
| Click in the PDF | LaTeX, source and PDF side by side: go to that word in the source |
| `Ctrl+click` in the PDF | LaTeX: go to that word in the source, in both layouts |
| `Shift+Enter` | Notebook: run the cell and go to the next |
| `Alt+Enter` | Notebook: run the cell and add one below |
| `F2` or `Enter` | Spreadsheet: edit the cell |
| `Ctrl+Z`, `Ctrl+Y` | Spreadsheet: undo, redo |

---

## 20. Where your data is kept

| What | Where |
|---|---|
| Your files | in your own folders |
| Tags, favorites, properties of files that are not Markdown | `.notedeck/meta.json` in the library |
| Companion notes and PDF highlights | `.notedeck/sidecars/` in the library, as readable text |
| Text recognized in scanned PDFs | `.notedeck/ocr/` in the library |
| Dates of your flashcards | `.notedeck/flashcards.json` in the library |
| Search index | `.notedeck/index.db` in the library; made again if you delete it |
| Settings | Windows: `%APPDATA%\dev.notedeck.app\`, Linux: `~/.config/dev.notedeck.app/`, Mac: `~/Library/Application Support/dev.notedeck.app/` |
| Version history, unsaved drafts, Google data | Windows: `%APPDATA%\dev.notedeck.app\`, Linux: `~/.local/share/dev.notedeck.app/`, Mac: `~/Library/Application Support/dev.notedeck.app/` |

**Backup:** copy the whole library folder, including the hidden folder `.notedeck`. The version history is not part of it.

**Syncing with Dropbox, OneDrive or Syncthing:** sync your files, but exclude the folder `.notedeck`. It holds a database that
sync programs can damage. Tags and companion notes then stay on each computer.

**Internet:** NoteDeck works offline. It checks for new versions, which you can switch off in [Updates](#updates) (with
the Windows `-setup.exe` and the AppImage it also downloads them). Otherwise it goes online only for something you use:
LaTeX packages, setting up Python, Git, SSH, Google, or a web page that loads something from the internet. The [AI assistant](#ai-assistant) sends text only when you
press one of its buttons. AI clients that you connect have their own connection: see [AI access](#ai-access).

---

## 21. Problems and answers

**Search doesn't find a file I just added.**
Wait a moment: new files are indexed in the background. If it still isn't found, use `Ctrl+K` > **Rebuild the search index**.
Very large files are found by name only: spreadsheets over 20 MB and PDFs over 25 MB. For PDFs that are scanned pictures,
use [Recognize text](#scanned-pdfs) first.

**A note is not in the graph.**
Only files with a `[[link]]` are shown. See [If the graph is empty or a file is missing](#if-the-graph-is-empty-or-a-file-is-missing).

**My templates are not in the list of types.**
With more than one library, choose one in **Settings > Daily notes > Library**. The files must be in its `Templates` folder.

**A note opens with "NoteDeck can't preview this file type".**
It has no ending, for example because it was renamed in version 0.3.0 or older or in another program. Press `F2` and add
`.md` to its name.

**A total in my spreadsheet didn't change.**
NoteDeck doesn't calculate formulas. Open and save the file in Excel or LibreOffice.

**A folder is missing in the file tree.**
Hidden folders and tool folders (`node_modules`, `target`, `dist`, `build`, `venv`) are left out on purpose.

**LaTeX lists errors, but there is a PDF.**
As on Overleaf, NoteDeck goes on after an error when it can, and shows the PDF with the errors listed under the text.
Parts of the PDF can be wrong until you correct them. When no PDF can be made, the last one stays.

**LaTeX says "Compiling…" for a long time.**
The first build downloads packages and needs the internet. Later builds are much faster.

**LaTeX shows "1 error: Fontconfig error: Cannot load default config file", but the PDF looks right.**
This happens on Windows in version 0.3.0 and older. The message is harmless and has nothing to do with your document.
Newer versions don't show it.

**A notebook says "Python kernel required".**
Press **Set up Python (uv)**, or install `ipykernel` in the environment of your project.

**A `.doc`, `.odt`, `.rtf`, `.ppt` or `.odp` file doesn't open.**
Install [LibreOffice](https://www.libreoffice.org). NoteDeck uses it to show these formats.

**I can't edit a Word or PowerPoint file.**
They are read-only here. Use **Open with default app**; NoteDeck shows your changes when you save there.

**I deleted a file by mistake.**
Restore it from the system trash. Its tags, notes and highlights come back with it. For SSH libraries, look in
`.notedeck/trash` on the server.

**I saved something I didn't want.**
Open **Version history…** in the menu of the file and restore an earlier version.

**"No text recognition is available."**
Install Tesseract, or on Windows add a language with text recognition in the language settings. See [Scanned PDFs](#scanned-pdfs).

**The web clipper says that NoteDeck is not running.**
Start NoteDeck, unlock it, and look in **Settings > Web clipper** whether the switch is on. If the code doesn't match, copy it again.

**Recording says that the microphone can't be used.**
Allow NoteDeck to use the microphone in the privacy settings of your system, and close other programs that use it.

**Something else is wrong.**
Report it at <https://github.com/snehangshu2002/notedeck/issues>, with the steps that lead to the problem.
