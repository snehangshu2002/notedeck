# Changelog

What changed in each version of NoteDeck, newest first.

## 0.6.1 (2026-12-31)

- **Windows setup:** when NoteDeck is already installed, the setup now offers to **update**, **repair** or **uninstall** it, instead of advising to uninstall it first. Notes, PDF highlights, tags and settings stay as they are.
- **Windows: updating and uninstalling no longer stop with "Insufficient permissions to close NoteDeck"** when an antivirus or another program is only reading NoteDeck's program file. If an update does fail, NoteDeck opens again.

## 0.6.0 (2026-12-29)

### The short version

- **Folders as a board, list, timeline or chart,** and tables that calculate.
- **New kinds of notes:** canvas drawings, flashcards and voice recordings.
- **Scanned PDFs** become searchable, on your own computer.
- **An AI assistant, a web clipper and an app lock,** all off until you switch them on.
- **For the Mac, in beta:** the disk images are now part of the release.

### Folders

- **Board:** a folder as columns by status or any other property. Dragging a card changes the property in the note.
- **List, Timeline and Chart** beside Files, Table and Gallery: files in groups, bars between two dates, and bar, line or donut charts.
- **Tables:** formulas, totals under each column, relations (`[[links]]` in a property open the note) and rollups of the linked notes.

### Pages and files

- **Icon, cover, font, small text, full width and lock** for each page. Icons also show in the sidebar, tabs and search.
- **Code blocks** have buttons for the language, copying and wrapping, and marks at the right edge lead to the headings of a long note.
- **Canvas:** a whiteboard file (`.canvas`) with pen, shapes, arrows, text and sticky notes. Search finds its words, and it can be saved as a picture.
- **Flashcards** from `Question :: Answer` lines, with spaced repetition. Your notes are not changed.
- **Voice recordings** saved beside the note, with a player in it.
- **Scanned PDFs:** **Recognize text** makes them searchable and selectable, offline.

### Optional, and off until you switch them on

- **AI assistant:** summarize, rework selected text and ask about your notes, with your own Anthropic key or a model on your computer.
- **Web clipper:** a browser extension that saves an article, a selection or a bookmark as a Markdown note. Tested in Chrome and Edge.
- **App lock:** a PIN or password for the NoteDeck window. It does not encrypt the files on disk.

### Mac (beta)

- One disk image for Apple Silicon and one for Intel, for macOS 13 or newer. Apple has not checked the app, so macOS warns you the first time; `docs/MAC_TESTING.md` shows how to open it.
- It is still in its testing phase: try it with a copy of your notes. It does not update itself.

### Fixed

- `Ctrl+F` in a PDF goes to the find box above the pages instead of opening a second one over it, and its count follows `Enter`.

## 0.5.0 (2026-12-29)

### The short version

- **Pages:** write without seeing Markdown signs, with a `/` menu, blocks you can drag, tables, toggles, columns, tabs, colours and comments. A page is still an ordinary `.md` file, and other notes keep their editor.
- **One File menu** for opening files and folders. **Open File** opens only that file.

### Pages

- **New Page** (the button at the top right, the File menu, Home, folder pages, a folder's menu and `Ctrl+K`) makes an `Untitled.md` page and puts the cursor in its title. The file then takes the title as its name. **New File** (`Ctrl+N`) still makes every other kind of file.
- **A page writes like a page:** the Markdown signs stay hidden, empty blocks show what to type, the front matter is out of the way, and Backspace and Enter work on blocks.
- **Open as page** and **Open as normal note** in a Markdown file's menu. The only change to the file is the line `editor: page` in its front matter.
- **Blocks can be handled like blocks:** **+** and **⋮⋮** beside each one, a menu to turn it into something else, duplicate, move or delete it, and dragging to move it or nest a list item.
- **Tables are edited in their cells:** `Tab`, `Enter` and the arrows move between them, rows and columns are added, moved, aligned and deleted with the mouse, and cells pasted from a spreadsheet fill the table. Untouched rows of the file stay as they were.
- **Toggles are edited where they stand,** with blocks inside that can be typed, dragged in and out and nested. Open or closed is never written into the file.
- **Columns:** `/2 columns` to `/5 columns`, or drag a block beside another. Widths are dragged, a narrow window stacks them, and each column is written in like the page.
- **Tabs:** `/tabs`, with adding, renaming, reordering and deleting; in other programs they are toggles.
- Columns and tabs in the reading view, print and HTML export; Word puts them one below another.
- **Synced blocks:** show a block of one note in other pages (`![[Note#^id]]`, as in Obsidian), with **Edit original** and **Unsync**; **Copy link to block** and `[[Note#^id]]` links that go to the block, also in the reading view. Block ids are hidden in pages, the reading view and search.
- **Buttons** that insert their saved Markdown with a click. They run nothing.
- **Comments** on words, blocks and pages, with replies and resolving, in a panel on the right. They are kept with the folder's data, never in the file, and follow the note when it is renamed, moved or trashed and restored. `Ctrl+Shift+M` comments on the selection.
- **Web bookmarks:** a card with a page's title and description. The website is visited only when you ask for the bookmark.
- **Colour** in a block's menu, and **Edit source** for tables, toggles, math and diagrams.
- **Select whole blocks** with `Escape`, then move, copy, duplicate or delete them. `Alt+Shift+Up` / `Down` moves the block you are in.
- In a page a picture always shows as a picture, and a pasted one gets a line of its own.
- **A grouped `/` menu** with recently used blocks: headings, lists, **sub-pages**, images, video, audio and files, table of contents, breadcrumb, toggle headings, dates, emoji, colours and block actions. `@` links pages and dates; `:smile` completes emoji.
- **A selection toolbar** with Turn into, underline, strikethrough, equation and **text and background colours**. New keys: `Ctrl+U`, `Ctrl+Shift+S`, `Ctrl+Shift+H`.
- Nested lists are indented a full step for each level, and `Tab` / `Shift+Tab` nest and un-nest items (numbered lists too).
- **Reading, search and export** know the new blocks: video and sound play in the note, search ignores the colour and underline tags, and exported files keep the colours (Word does not).

### Opening files and folders

- **One File menu** at the top left: New File, New Folder, Open File, Open Folder, Open Recent, Connect over SSH, Join Shared Folder and Manage Folders. NoteDeck says "folder" where it said "library".
- **Open File opens only that file.** Its folder is not added or indexed; **Open its folder** brings the rest.
- **Open Recent** also lists folders you have closed.
- **Close Folder** replaces "Remove from NoteDeck". Files on disk are not deleted.
- **Import** is now **Copy files here** in a folder's menu. Dragging files in works as before.
- With no folder open, dropped folders and files are opened.
- A very large folder is always asked about before it is added.

## 0.4.1 (2026-12-24)

Everything new since 0.3.1. Version 0.4.0 had the same features, but apt could not find its package.

### Fixed since 0.4.0

- `sudo apt install notedeck` and `sudo apt upgrade` find NoteDeck again. The Linux package has its name `notedeck` back, and replaces the `note-deck` package of 0.4.0.

### The short version

- **AI clients** such as Claude, Cursor and VS Code can work on the libraries you choose.
- **Shared folders** keep a folder the same for two people, through a private GitHub repository.
- **Updates** are announced in the app, and installed by it on Windows and with the AppImage.
- **LaTeX** has suggestions while you type, a file outline, and a PDF even when there are errors.
- **Open with NoteDeck** works from your file manager and the terminal.
- NoteDeck is faster and uses less memory in the background.

### Sharing

- **Share folder** puts a folder in a private GitHub repository, and **Join shared folder** gets it on another computer. In a shared folder NoteDeck commits and sends your saved edits by itself, joins changes from both people, and asks when you both changed the same words.
- **Settings > Help** opens the user guide, the steps for shared folders and the page to report a problem. An information button in the sharing windows opens the steps too.
- The settings are easier to read: pages in groups, clearer icons, and related settings in one box.

### Updates

- NoteDeck now tells you when a newer version is out. It checks shortly after it starts and every 12 hours, and sends nothing about you or your notes. **Settings > Updates** shows your version, has **Check now**, and can switch the checks off.
- With the Windows `-setup.exe` and the Linux AppImage, the update is downloaded in the background and its signature is checked. Then **Relaunch to update** appears at the bottom of the sidebar: one click saves your open notes, installs the update and opens NoteDeck again.
- With apt or the `.deb` on Linux, **Update available** at the bottom of the sidebar opens a page with the command to run.
- With the Windows `.msi` and packages of other distributions, you get a notice with a link to the release page.
- **What's new** at the top right shows the version and its changes.

### AI clients

- Claude Desktop, Claude Code, Cursor, VS Code and other AI clients can work on your libraries. This is off until you switch it on in **Settings > AI access**, where you choose what each library allows.
- They can search, read, create, edit, move and delete files, make Word, PowerPoint and PDF files from Markdown, edit spreadsheets and notebooks, and use your tasks, daily notes, tags and version history. Running notebook cells and LaTeX has a switch of its own.
- A client never writes over text you haven't saved. Changed files stay in the version history and deleted ones go to the system trash.
- They can change the parts of an existing Word document (headings, paragraphs, lists, tables, images) and the slides of a PowerPoint file, with the rest of the file left as it was.
- They can read, add and change highlights in a PDF, and see its pages as images, so scanned pages can be read too. Page images need `pdftoppm` or `mutool` on your computer.
- They can list and rename tags everywhere, copy files, and move them to another library with their tags, notes, highlights and history.
- They can use your Google Calendar once you switch that on. Events with guests are never changed or deleted by a client.
- **What clients changed** in **Settings > AI access** lists what each client did, without any file contents.

### LaTeX

- Suggestions while you type: commands, environments, labels, citations and your own macros. A `/` opens a menu of things to insert.
- A file outline that folds, with the abstract, and marks the section you are editing.
- With the source and PDF side by side, click a word in the PDF to go to it in the source.
- You can select and copy text from the PDF. With the source beside it, the source shows the same place.
- As on Overleaf, you now get a PDF with the errors listed when the engine can go on after them. When no PDF can be made, the last one stays.
- More room for the document: the tags of a LaTeX file are now beside the tabs.

### Open from outside

- Right-click a folder or file and open it in NoteDeck: **Open with NoteDeck** on Windows, **Open with** on Linux.
- `notedeck .` in a terminal opens the folder you are in, and `notedeck file.md` opens a file. A running NoteDeck opens them in its window.

### Shortcuts, Git and themes

- Change the keyboard shortcuts and add your own in Settings.
- The Git panel lists the commits, and finds repositories inside a library.
- An example theme file to save and start your own theme from.

### Also new

- NoteDeck starts and opens files faster, and does less in the background while you are not using it.
- Folders and files are easier to tell apart in the sidebar.
- PDF highlights keep the text dark. A note on a highlight has a small mark you can hover, and `Enter` or **Save** stores it.
- Pinch on a touchpad to zoom on Linux.

### Windows setup

- The Windows installer has a new design.

### Lighter and safer

- What an AI client replaces is always kept in the version history, also when you saved the file a moment ago, and the companion note on your screen follows a change made by a client.
- Files dragged to another folder keep their links up to date. A file moved out of a library that lies inside another one keeps its tags, notes and history, and the main file chosen for LaTeX follows a rename.
- NoteDeck rests while you don't use it: closed spreadsheets are freed from memory, SSH libraries are listed less often until you come back, and Google sync and reminders wake up only when something is due.
- The `.deb` is a smaller download.
- Programs that NoteDeck starts from the AppImage (Python, LibreOffice, TeX, Git) run with your own settings. On Windows they no longer flash a black window.
- PDF highlights whose text contains three backticks are no longer lost when the index is rebuilt.
- "Copied" is only shown when the text really is on the clipboard.

## 0.4.0 (2026-12-24)

- The features listed under 0.4.1. On Linux its package was called `note-deck` by mistake: use 0.4.1.

## 0.3.1 (2026-12-23)

### A new look

- A top bar holds your libraries, **New note** and **Search**, and a status bar shows where you are and whether your text is saved.
- A black dark theme, and file type icons in the file tree.
- A reworked sidebar, search, settings, dialogs and folder view.

### Planning and daily work

- **Tasks** and **Calendar** pages that collect the checkboxes and due dates from your notes.
- Optional Google Tasks and Google Calendar sync, with notes for meetings and reminders.
- Daily notes, templates and quick capture.

### Writing, searching and organizing

- Paste or drop pictures into notes.
- Export notes and notebooks to HTML or Word, print, and copy or save diagrams.
- Search for exact phrases and with `OR` and `NOT`, match case or whole words, and save searches.
- Find and replace in all files, and rename or merge a tag everywhere, both with a preview and Undo.

### Working with others and on servers

- Open a folder on another computer over SSH, and edit the same file together with named cursors.
- A Git panel for changes, commits, pull and push.

### Keeping your work safe

- Version history for the files you change in NoteDeck.
- Unsaved text is offered again after a crash.
- Many fixes for security and for cases where text or files could be lost.

### Other improvements

- Preview tabs, more tab actions, and moving a tab to its own window.
- PDFs open again at the same page and zoom.
- One PDF for each LaTeX project, also when you edit an included file.
- Better keyboard, mouse and column handling in spreadsheets, and a clearer link graph.
- Less memory use.
- A renamed file keeps its extension, and LaTeX on Windows no longer reports a harmless Fontconfig error.

### Removed and changed

- The Kanban board view was removed. Files, Table and Gallery views remain.
- On Linux there is now an apt repository, and the package is called `notedeck`.
