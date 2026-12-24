# Testing NoteDeck on a Mac (beta)

Thank you for testing. The Mac version of NoteDeck is new and in its testing phase. Expect faults, and
report everything that looks wrong, however small.

**Use a copy of your notes.** Make a new folder, copy some files into it and test with that. Do not use
the only copy of anything: NoteDeck edits, renames and deletes the real files in the folder you open.

**Known limits of this beta:**

- **Open only LaTeX files you trust.** On a Mac, nothing stops a harmful `.tex` file from changing other files.
- **Quit with `Cmd+Q`, not from the Dock.** Quitting from the Dock, logging out and shutting down do not
  ask about unsaved text, so save first.
- Some texts still say `Ctrl` where a Mac uses `Cmd`.
- After installing a new build, macOS may ask again for access to a saved Google sign-in.

## 1. Choose the right file

You need macOS 13 or newer, with its updates installed (PDFs need Safari 17.4 or newer).


Open the **Apple menu** (top left) > **About This Mac**.

| You see | You need the file for |
|---|---|
| **Chip:** Apple M1, M2, M3 or newer | Apple Silicon (the name ends in `aarch64.dmg`) |
| **Processor:** Intel | Intel (the name ends in `x64.dmg`) |

The person who asked you to test can send you the `.dmg`. If you have a GitHub account you can also get
it yourself: open the [Mac beta builds](https://github.com/snehangshu2002/notedeck/actions/workflows/mac-beta.yml),
click the newest finished run, and at the bottom under **Artifacts** download
`NoteDeck-mac-beta-AppleSilicon` or `NoteDeck-mac-beta-Intel`. It arrives as a `.zip`: double-click it to
get the `.dmg`.

## 2. Install

1. Double-click the `.dmg`. If a license window appears, it is NoteDeck's MIT license: click **Agree**.
2. Drag **NoteDeck** onto the **Applications** folder.
3. Eject the NoteDeck disk in Finder.

## 3. Open it the first time

The beta is not notarized (checked) by Apple, so macOS stops it the first time. Go on only if you got the
file from the person who asked you to test, or from the page above.

**macOS 15 (Sequoia) and newer:**

1. Open NoteDeck from Applications. A warning appears. Click **Done**, not *Move to Trash*.
2. Open **Apple menu > System Settings > Privacy & Security** and scroll down to **Security**.
3. Next to the message about NoteDeck, click **Open Anyway**. The button is there for about an hour
   after step 1.
4. Confirm with **Open Anyway** and your Mac password or Touch ID.

**macOS 14 (Sonoma) and older:** in Applications, hold **Control** and click NoteDeck, choose **Open**,
then **Open** again.

You do this once for each new build. Apple's own page: [Open a Mac app from an unknown developer](https://support.apple.com/guide/mac-help/open-a-mac-app-from-an-unknown-developer-mh40616/mac).

If macOS says the app is **damaged**, or there is no *Open Anyway* button, stop and report it. On a work
Mac, your IT department may block such apps.

## 4. What to try

Tick what works and note what does not.

**Start and files**

- [ ] NoteDeck starts, and starts again after you quit it
- [ ] Add a folder (your copy). If macOS asks for access to it, allow it
- [ ] Markdown: open, edit, save, close and open again
- [ ] HTML: open and edit
- [ ] PDF: open, scroll, zoom, highlight some text
- [ ] Word (`.docx`): open
- [ ] Excel (`.xlsx`): open, change a cell, save
- [ ] PowerPoint (`.pptx`): open
- [ ] Pictures: open and zoom
- [ ] LaTeX (`.tex`): the preview appears (the first time needs internet and takes a while)
- [ ] Notebook (`.ipynb`): open, and run a cell (needs Python or [uv](https://docs.astral.sh/uv/))
- [ ] Search (`Cmd+K`) finds words inside different kinds of file

**Keyboard and mouse**

- [ ] `Cmd+C`, `Cmd+V` and `Cmd+Z` in an editor and in a text box
- [ ] `Cmd+S` saves
- [ ] `Cmd+F` finds in the open file
- [ ] `Cmd+W` closes the tab
- [ ] `Cmd+Q` quits
- [ ] `Option+D` and `Option+N` do what NoteDeck's list of shortcuts says
- [ ] `Cmd+Q` right after typing, without saving: is your text kept, or are you asked?
- [ ] Copy a picture (for example a screenshot with `Cmd+Ctrl+Shift+4`) and paste it into a Markdown note
- [ ] Drag a file from Finder into NoteDeck; drag a file onto a folder inside NoteDeck
- [ ] The menu bar at the top of the screen: the items do what they say

**The rest of the Mac**

- [ ] Dark mode (**System Settings > Appearance**): NoteDeck follows it when its theme is *Follow system*
- [ ] In Finder, right-click a file > **Open With > NoteDeck**, with NoteDeck closed and again with it open
- [ ] Reminders: in a note, write `- [ ] test 📅` with today's date, switch on the daily task summary in
      NoteDeck's settings for a time a few minutes ahead, and allow notifications if asked
- [ ] The NoteDeck icon in the menu bar: *Quick capture*, *Today's note*, *Show NoteDeck*
- [ ] Right-click a tab > **Move to new window**
- [ ] Close the last window with the red button: NoteDeck quits. Open it again from Applications
- [ ] Delete a test file in NoteDeck: it is in the Trash
- [ ] Only if you want to: sign in under **Settings > Google** and try Tasks or Calendar with test items

The beta does not update itself. For a new build, quit NoteDeck and replace it in Applications.

## 5. Report what you find

Open an [issue on GitHub](https://github.com/snehangshu2002/notedeck/issues), or send it to the person who
gave you the file. Please include:

- your macOS version and chip (from **About This Mac**)
- the steps you took
- what happened, and what you expected
- a screenshot (`Cmd+Shift+4`)

Check screenshots and messages for private information before you send them.

**Messages from the app.** This helps a lot when something crashes or does nothing. Quit NoteDeck, open
**Terminal** (in Applications > Utilities), paste this line and press Return:

```bash
/Applications/NoteDeck.app/Contents/MacOS/notedeck
```

NoteDeck starts. Do what went wrong, then copy the text in the Terminal window into your report.
