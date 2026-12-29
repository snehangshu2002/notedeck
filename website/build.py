#!/usr/bin/env python3
"""Builds the NoteDeck website into website/dist (plain files, open dist/index.html).

    pip install markdown
    python website/build.py                      # the site
    python website/build.py --standalone OUT.html  # also the guide as one self-contained file
    python website/build.py --release release.json # download buttons that name the files of the
                                                 # newest release (gh release view --json assets)

The documentation comes from docs/USER_GUIDE.md and docs/screenshots/guide, and the changes on the
update page from CHANGELOG.md: edit those, not dist.
"""
import argparse
import base64
import html
import json
import re
import shutil
import struct
from pathlib import Path

import markdown

HERE = Path(__file__).resolve().parent
SRC, DIST, DOCS = HERE / "src", HERE / "dist", HERE.parent / "docs"
REPO = "https://github.com/snehangshu2002/notedeck"

FORMATS = ["Markdown", "PDF", "Word", "Excel", "PowerPoint", "LaTeX", "Jupyter notebooks", "HTML",
           "CSV", "OpenDocument", "Images", "Text and code"]

# What is on main but not in a release yet: its tab says so. Empty this set when the version is out.
SOON = set()

# (tab, heading, text, picture, picture description, guide section or page of the site)
TOUR = [
    ("PDF", "Highlight in four colours", "Mark a sentence and add a comment. Highlights are kept beside the PDF, so the file itself never changes.",
     "pdf-highlights", "A PDF with highlighted sentences, listed in a panel on the right", "pdf"),
    ("LaTeX", "Source and PDF, side by side", "The bundled engine compiles while you write. Jump from a line to its place in the PDF, and back. You get suggestions as you type, a file outline that folds, one click on a word in the PDF to find it in the source, and a PDF even when there are errors.",
     "latex", "LaTeX source on the left and the finished PDF on the right", "latex"),
    ("Notebooks", "Run Python cells", "Open a notebook with its saved results. Code runs only when you press Run.",
     "notebook", "A Jupyter notebook with code, output and a chart", "jupyter-notebooks"),
    ("Spreadsheets", "Edit cells, keep formulas", "Work in Excel and CSV files, see totals of a selection, and copy a range as a LaTeX table.",
     "sheet", "A budget spreadsheet with a selected range", "spreadsheets"),
    ("Folder tables", "Any folder as a table", "Sort and filter your notes by status, priority or any property you add.",
     "folder-table", "A project folder shown as a table with status and priority", "9-folders-as-a-table-or-gallery"),
    ("Board", "Drag your projects along", "See a folder as columns by status or any other property. Drag a card, and the property in the note changes. There are a list and charts too.",
     "folder-board", "Projects on a board with the columns done, in progress and todo", "board"),
    ("Timeline", "From start to due date", "Each note is a bar between two dates, by week, month or quarter.",
     "folder-timeline", "Projects as bars on a timeline with a line for today", "timeline"),
    ("Canvas", "Draw it by hand", "A whiteboard for plans and diagrams, with a pen, shapes, arrows and sticky notes. Save it as a picture, and find its words with the search.",
     "canvas", "A garden plan with two beds, a rain barrel and sticky notes", "canvas"),
    ("Flashcards", "Learn from your own notes", "Write a question and its answer on one line. NoteDeck asks you again after days, weeks and months, just before you forget.",
     "flashcards", "A flashcard about plants with its answer and four buttons", "flashcards"),
    ("Scanned PDFs", "Find words in a picture", "NoteDeck reads the text of scanned pages on your own computer. Then you can select it, highlight it and search it. The PDF stays as it was.",
     "pdf-recognized", "A scanned handout with a found word marked", "scanned-pdfs"),
    ("Tasks", "Every checkbox in one list", "Tasks from all your notes, grouped by overdue, today and upcoming.",
     "tasks", "The task list with due dates", "11-tasks-and-calendar"),
    ("Calendar", "Your days and deadlines", "See tasks and daily notes by month or week. Google Tasks and Calendar sync is optional.",
     "calendar-month", "The month view of the calendar", "the-calendar"),
    ("Git", "Your history, commit by commit", "See all commits, what is not pushed yet and what waits on the server, and open any commit with its changes.",
     "git", "The source control panel with changes and commits", "16-source-control-with-git"),
    ("Sharing", "One folder, two people", "Share a folder through a private GitHub repository. NoteDeck sends and joins your saved edits, and asks when you both changed the same words.",
     "share-link", "The link of a shared folder, ready to copy", "share.html"),
    ("Shortcuts", "Keys that suit you", "Change the keys of every command, or add keys to commands that have none.",
     "settings-shortcuts", "The settings page with all keyboard shortcuts", "change-or-create-a-shortcut"),
    ("AI assistant", "Ask your own notes", "Summarize a note, improve a sentence, or ask a question and see which notes the answer came from. Use your own Anthropic key or a model on your computer. Off until you set it up.",
     "ai-ask", "An answer in the assistant with the two notes it used", "ai-assistant"),
    ("Web clipper", "Keep the article, lose the clutter", "A browser extension saves a page, a selection or a bookmark as a Markdown note in the folder you choose.",
     "clipper", "The clipper with the title, folder, tags and preview of an article", "web-clipper"),
    ("AI access", "Let your AI client help", "Claude, Cursor, VS Code and others can work on the libraries you choose. It is off until you switch it on.",
     "settings-ai", "The AI access settings with one library open for reading", "ai-access"),
    ("Updates", "New versions find you", "NoteDeck tells you about updates. The Windows setup and the AppImage install them at a relaunch.",
     "update-ready", "The button Relaunch to update in the sidebar", "updates"),
]

FAQ = [
    ("Is NoteDeck really free?", "Yes. It is open source under the MIT license, with no paid version and no account."),
    ("Where are my notes stored?", "In your own folders, as ordinary files. NoteDeck adds a hidden <code>.notedeck</code> folder to each library for its search index, companion notes and highlights."),
    ("Does it work offline?", "Yes. NoteDeck checks for a new version now and then, which you can turn off in <b>Settings &gt; Updates</b>. Otherwise NoteDeck goes online only for something you use: Git, SSH, Google sync, the AI assistant, setting up Python, a LaTeX package, or a web page that loads something from the internet."),
    ("How do I get updates?", 'NoteDeck tells you when there is one, except on a Mac. Version 0.3.1 and older have no update check, so update those once by hand. See <a href="update.html">how to update</a>.'),
    ("Do I need to install LaTeX or Python?", "LaTeX works without a separate installation; the first document downloads the packages it needs. To run notebooks you need Python with <code>ipykernel</code>, or NoteDeck can set it up through uv."),
    ("Can I edit Word and PowerPoint files?", "No, these open read-only. You can read, search, tag and annotate them, and open them in your usual program to edit. An AI client that you allow can change them for you."),
    ("Can I work on a folder with someone else?", 'Yes. You share the folder through a private repository on GitHub, and NoteDeck sends and joins your saved edits. It is not live typing. See <a href="share.html">how to share a folder</a>.'),
    ("What can an AI client do?", 'Nothing until you switch it on in <b>Settings &gt; AI access</b> and open a library to it, for reading only or also for writing. What it changes stays in the version history, and what it deletes goes to the system trash. See <a href="docs.html#ai-access">AI access</a>.'),
    ("Does NoteDeck send my notes to an AI?", 'No, not by itself. The <a href="docs.html#ai-assistant">AI assistant</a> is off until you set it up, and sends text only when you press one of its buttons. With a model on your own computer, nothing leaves it.'),
    ("Is there a macOS version?", 'Yes, as a <a href="#download">beta</a> for Apple Silicon and Intel, on macOS 13 or newer. It is still being tested, so try it with a copy of your notes. Apple has not checked it, so macOS warns you the first time: see <a href="https://github.com/snehangshu2002/notedeck/blob/main/docs/MAC_TESTING.md">how to open it</a>.'),
    ("Can I sync my notes between computers?", 'Yes, with Git, Syncthing, Dropbox or a similar tool. Leave the <code>.notedeck</code> folder out of file sync, because sync tools can damage its database. The guide explains <a href="docs.html#20-where-your-data-is-kept">what is stored where</a>.'),
]


def read(path):
    return path.read_text(encoding="utf-8")


def png_size(path):
    head = path.read_bytes()[:24]
    return struct.unpack(">II", head[16:24])


def shot_img(name, alt, lazy=True):
    w, h = png_size(DOCS / "screenshots/guide" / f"{name}.png")
    load = ' loading="lazy"' if lazy else ""
    return f'<img src="img/guide/{name}.png" alt="{html.escape(alt, quote=True)}" width="{w}" height="{h}"{load}>'


def shell(page, *, home="", docs=False):
    """Puts the shared parts into a page. `home` is the home page as seen from this one."""
    for part in ("theme", "icons", "nav", "foot", "count"):
        text = read(SRC / "parts" / f"{part}.html")
        if part in ("nav", "foot"):
            text = text.replace('href="{home}"', 'href="index.html"').replace("{home}", home)
            text = text.replace("{docs}", ' aria-current="page"' if docs else "")
        page = page.replace(f"<!--{part.upper()}-->", text.strip())
    return page


def downloads(release):
    """The address of each installer: the file itself, or the release page if it isn't known."""
    names = {"EXE": "_x64-setup.exe", "MSI": "_x64_en-US.msi", "DEB": "_amd64.deb", "APPIMAGE": "_amd64.AppImage",
             "DMGARM": "_aarch64.dmg", "DMGINTEL": "_x64.dmg"}
    if not release:
        return dict.fromkeys(names, f"{REPO}/releases/latest")
    urls = [a["url"] for a in json.loads(read(release))["assets"]]
    found = {}
    for mark, end in names.items():
        match = [u for u in urls if u.startswith(f"{REPO}/releases/download/") and u.endswith(end)]
        assert len(match) == 1, f"the release has {len(match)} files ending in {end}, not one"
        found[mark] = html.escape(match[0], quote=True)
    return found


def home_page(release):
    assert SOON <= {t[0] for t in TOUR}, "SOON names a tab that is not in TOUR"
    strip = "<ul>" + "".join(f"<li>{f}</li>" for f in FORMATS) + "</ul>"
    tabs, panels = [], []
    for i, (tab, title, text, pic, alt, link) in enumerate(TOUR):
        tabs.append(f'<button type="button" role="tab" id="tab-{i}" aria-controls="panel-{i}" '
                    f'aria-selected="{"false" if i else "true"}"{" tabindex=-1" if i else ""}>{tab}</button>')
        href, more = (link, "See how to set it up") if link.endswith(".html") else (f"docs.html#{link}", "Read more in the guide")
        soon = '<p class="fine">Comes with the next version.</p>' if tab in SOON else ""
        panels.append(f'<div class="card tour-panel" role="tabpanel" id="panel-{i}" aria-labelledby="tab-{i}"{" hidden" if i else ""}>'
                      f'<div><p class="num">{tab}</p><h3>{title}</h3><p>{text}</p>{soon}<a href="{href}">{more}</a></div>'
                      f'{shot_img(pic, alt)}</div>')
    faq = "\n".join(f'<details class="card reveal"><summary>{q}</summary><p>{a}</p></details>' for q, a in FAQ)
    page = read(SRC / "index.html")
    for mark, text in {"HERO": read(SRC / "parts/hero.html"), "MARQUEE": strip + strip.replace("<ul>", '<ul aria-hidden="true">'),
                       "TABS": "".join(tabs), "PANELS": "\n".join(panels), "FAQ": faq, **downloads(release)}.items():
        page = page.replace(f"<!--{mark}-->", text)
    return shell(page.replace("<!--APT-->", read(SRC / "parts/apt.html").strip()))


def inline(text):
    """The Markdown that CHANGELOG.md uses inside a line: **bold** and `code`."""
    text = re.sub(r"`([^`]+)`", r"<code>\1</code>", html.escape(text, quote=False))
    return re.sub(r"\*\*(.+?)\*\*", r"<b>\1</b>", text)


def latest_changes():
    """The newest released version in CHANGELOG.md as HTML. "Unreleased" has no number, so it is passed over."""
    m = re.search(r"^## (\d\S*) \((\d{4}-\d\d-\d\d)\)\n(.*?)(?=^## |\Z)", read(HERE.parent / "CHANGELOG.md"), re.M | re.S)
    assert m, "no released version was found in CHANGELOG.md"
    version, date, text = m.groups()
    out, items = [f'<h2>New in {version}</h2><p class="fine"><time datetime="{date}">{date}</time></p>'], []
    for line in [*text.splitlines(), ""]:
        if line.startswith("- "):
            items.append(f"<li>{inline(line[2:])}</li>")
            continue
        if items:
            out.append("<ul>" + "".join(items) + "</ul>")
            items = []
        if line.startswith("### "):
            out.append(f"<h3>{inline(line[4:])}</h3>")
        elif line.strip():
            out.append(f"<p>{inline(line)}</p>")
    return "\n".join(out)


def update_page():
    page = read(SRC / "update.html")
    page = page.replace("<!--APT-->", read(SRC / "parts/apt.html").strip()).replace("<!--CHANGES-->", latest_changes())
    return shell(page, home="index.html")


# The pictures of share.html, which names them as <!--PIC name-->.
SHARE_PICS = {
    "share-menu": "The menu of a folder, with the entry Share folder",
    "share-dialog": "The Share folder window with a repository address filled in and the button Share",
    "share-link": "The window Folder shared, with the link and the button Copy link",
    "share-join-menu": "The File menu, with the entry Join Shared Folder",
    "share-join": "The Join shared folder window with a link filled in and the button Choose place and join",
    "share-message": "A message that you both changed the same text, with a Choose button",
    "share-choose": "The window Choose what to keep, showing my text, their text and the choice Keep both",
}


def share_page():
    def picture(m):
        return f'<a class="shot" href="img/guide/{m[1]}.png">{shot_img(m[1], SHARE_PICS[m[1]])}</a>'
    return shell(re.sub(r"<!--PIC ([a-z-]+)-->", picture, read(SRC / "share.html")), home="index.html")


def guide(apt_online):
    """The user guide as (contents, body)."""
    # Heading ids as GitHub makes them, so that links work both there and here.
    def slug(text, sep):
        return re.sub(r"[^\w\- ]", "", text.strip().lower()).replace(" ", sep)
    md = markdown.Markdown(extensions=["tables", "fenced_code", "toc", "sane_lists"],
                           extension_configs={"toc": {"slugify": slug}})
    body = md.convert(read(DOCS / "USER_GUIDE.md"))
    # "\\|" is how Markdown writes a pipe inside a table cell.
    body = re.sub(r"(<td[^>]*>)(.*?)(</td>)", lambda m: m[1] + m[2].replace("\\|", "|") + m[3], body, flags=re.S)

    # The sidebar replaces the written table of contents.
    body, n = re.subn(r'<h2 id="contents">.*?(?=<hr />)', "", body, count=1, flags=re.S)
    assert n == 1, "the Contents part of USER_GUIDE.md was not found"
    body = body.replace("<hr />", "")

    # Links that only work inside the repository.
    def link(m):
        url = m[1]
        if re.match(r"(https?:|#|mailto:)", url):
            return m[0]
        path, _, frag = url.partition("#")
        full = (DOCS / path).resolve()
        assert full.exists(), f"broken link in USER_GUIDE.md: {url}"
        rel = full.relative_to(HERE.parent.resolve()).as_posix()
        return f'href="{REPO}/blob/main/{rel}{"#" + frag if frag else ""}"'
    body = re.sub(r'href="([^"]+)"', link, body)

    def picture(m):
        alt = html.unescape(m[1])
        name = Path(m[2]).stem
        return f'<button type="button" class="shot" aria-label="Enlarge picture: {html.escape(alt, quote=True)}">{shot_img(name, alt)}</button>'
    body, n = re.subn(r'<p>\s*<img alt="([^"]*)" src="screenshots/guide/([^"]+)" />\s*</p>', picture, body)
    assert "<img alt" not in body, "a picture in USER_GUIDE.md is not on a line of its own"

    body = body.replace("<table>", '<div class="tw" tabindex="0" role="region" aria-label="Table"><table>').replace("</table>", "</table></div>")
    # pages.yml passes --apt-online once a release with the right package name exists.
    apt = "including the apt repository.</p>"
    assert apt in body, "the sentence about the apt repository changed; check the note below it"
    if not apt_online:
        body = body.replace(apt, apt + "\n<blockquote><p><strong>The apt repository isn't online yet.</strong> Until it is, "
                                       "download the <code>.deb</code> from the release page.</p></blockquote>")

    parts = []

    def heading(m):
        level, hid, inner = m[1], m[2], m[3]
        plain = html.unescape(re.sub(r"<[^>]+>", "", inner))
        num = re.match(r"(\d+)\.\s+", inner) if level == "2" else None
        text = inner[num.end():] if num else inner
        short = re.sub(r"^\d+\.\s+", "", plain) if num else plain
        if level == "2":
            parts.append((hid, plain, []))
        else:
            parts[-1][2].append((hid, plain))
        stamp = f'<span class="stamp part">Part {num[1]}</span>' if num else ""
        return (f'<h{level} id="{hid}" data-title="{html.escape(plain, quote=True)}">{stamp}{text}'
                f'<a class="hl" href="#{hid}" aria-label="Link to: {html.escape(short, quote=True)}">#</a></h{level}>')
    body = re.sub(r'<h([23]) id="([^"]+)">(.*?)</h\1>', heading, body, flags=re.S)

    # Previous and next at the end of each part.
    chunks = re.split(r"(?=<h2 )", body)
    assert len(chunks) == len(parts) + 1
    for i in range(len(parts)):
        prev = f'<a href="#{parts[i-1][0]}"><small>Previous</small>{html.escape(parts[i-1][1])}</a>' if i else ""
        nxt = f'<a href="#{parts[i+1][0]}"><small>Next</small>{html.escape(parts[i+1][1])}</a>' if i + 1 < len(parts) else ""
        chunks[i + 1] += f'<nav class="turn" aria-label="Previous and next part">{prev}{nxt}</nav>\n'

    toc = "<ol>" + "".join(
        f'<li><a href="#{h}">{html.escape(t)}</a>'
        + ("<ul>" + "".join(f'<li><a href="#{a}">{html.escape(b)}</a></li>' for a, b in subs) + "</ul>" if subs else "") + "</li>"
        for h, t, subs in parts) + "</ol>"
    return toc, "".join(chunks)


def docs_page(apt_online):
    toc, body = guide(apt_online)
    return shell(read(SRC / "docs.html"), home="index.html", docs=True).replace("<!--TOC-->", toc).replace("<!--CONTENT-->", body)


def data_uri(path):
    kind = {".png": "image/png", ".woff2": "font/woff2"}[path.suffix]
    return f"data:{kind};base64," + base64.b64encode(path.read_bytes()).decode()


def standalone(page):
    """The guide as one file: styles, scripts, fonts and pictures inside, no links to other pages."""
    def css(m):
        text = read(DIST / m[1])
        return "<style>" + re.sub(r"url\(\.\./(fonts/[^)]+)\)", lambda u: f"url({data_uri(DIST / u[1])})", text) + "</style>"
    page = page.replace(read(SRC / "parts/count.html").strip(), "")  # a saved copy counts no visits
    page = re.sub(r'<link rel="stylesheet" href="([^"]+)">', css, page)
    page = re.sub(r'<script src="([^"]+)"></script>', lambda m: "<script>" + read(DIST / m[1]) + "</script>", page)
    page = re.sub(r'(src|href)="(img/[^"]+)"', lambda m: f'{m[1]}="{data_uri(DIST / m[2])}"', page)
    page = re.sub(r'<nav class="nav-links".*?</nav>', "", page, flags=re.S)
    page = re.sub(r'<button class="icon-btn menu-btn".*?</button>', "", page, flags=re.S)
    page = re.sub(r'<footer class="foot">.*?</footer>', "", page, flags=re.S)
    page = page.replace('href="index.html#download"', f'href="{REPO}/releases/latest"').replace('href="index.html"', 'href="#main"')
    assert "index.html" not in page and "goatcounter" not in page
    return page


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--standalone", type=Path, metavar="OUT.html", help="also write the guide as one file")
    ap.add_argument("--apt-online", action="store_true", help="leave out the note that the apt repository isn't online yet")
    ap.add_argument("--release", type=Path, metavar="release.json", help="link the download buttons to the files of this release")
    args = ap.parse_args()
    pages = {"index.html": home_page(args.release), "docs.html": docs_page(args.apt_online),
             "update.html": update_page(), "share.html": share_page()}  # fail before touching dist
    if DIST.exists():
        shutil.rmtree(DIST)
    for d in ("css", "js", "fonts", "img"):
        shutil.copytree(SRC / d, DIST / d)
    shutil.copytree(DOCS / "screenshots/guide", DIST / "img/guide")
    for name, page in pages.items():
        assert not re.search(r"<!--[A-Z]+-->", page), f"{name}: a placeholder was left"
        (DIST / name).write_text(page, encoding="utf-8", newline="\n")
    print(f"built {DIST}")
    if args.standalone:
        args.standalone.write_text(standalone(pages["docs.html"]), encoding="utf-8", newline="\n")
        print(f"built {args.standalone}")


if __name__ == "__main__":
    main()
