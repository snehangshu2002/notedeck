# Contributing to NoteDeck

Thanks for your interest in NoteDeck! Bug reports, ideas and pull requests are all welcome.
This guide explains how to set up the project, how the code is organized, and the few rules
that keep NoteDeck safe, offline and easy to maintain.

## Ways to contribute

* **Report a bug.** Open an issue with your OS (Linux distribution or Windows version), the
  NoteDeck version, what you did, what you expected and what happened. If a specific file
  misbehaves (a .docx that renders wrong, a sheet that won't open), attach a small sample that
  reproduces it, with nothing private in it.
* **Suggest a feature.** Open an issue describing the problem you want solved before writing a
  large change, so we can agree on the approach first.
* **Send a pull request.** Small, focused PRs are reviewed fastest. Fixes for rendering of
  real-world Word, PowerPoint and spreadsheet files are especially welcome.

## Development setup

You need current Rust (via [rustup](https://rustup.rs); distribution Rust is usually too old for
Tauri 2), the WebAssembly target, the Tauri CLI and Trunk.

**Linux (Debian / Ubuntu / Mint)**

```bash
sudo apt install libwebkit2gtk-4.1-dev build-essential curl wget file libxdo-dev libssl-dev libayatana-appindicator3-dev librsvg2-dev
rustup target add wasm32-unknown-unknown x86_64-unknown-linux-musl aarch64-unknown-linux-musl  # musl: collaboration relay
cargo install tauri-cli --version "^2" --locked
cargo install trunk --version 0.22.2 --locked
```

**Windows:** install Rust and the *Microsoft C++ Build Tools*, then run the last three commands
above.

**Optional:** LibreOffice (old Office and OpenDocument formats) and a TeX distribution. LaTeX
also works with the bundled Tectonic engine: run `./scripts/fetch-tectonic.sh` (or
`scripts\fetch-tectonic.ps1` on Windows) once to download and verify it.

## Running and testing

All commands run from `src-tauri/`:

```bash
cargo tauri dev                 # build the UI with Trunk, then run the app
cargo test                      # all backend unit tests
cargo test db::tests            # one module's tests
cargo tauri build --bundles deb,appimage   # Linux installers in target/release/bundle/
```

Also run the tests of the shared types crate and check the UI compiles:

```bash
(cd ../crates/notedeck-types && cargo test)
(cd ../ui-wasm && cargo test)    # the logic of the user interface, without a browser
(cd ../ui-wasm && trunk build)
```

`cargo test` runs the Google sync against a fake Google on this computer
(`src-tauri/src/google/fake.rs`) with secrets in memory, so it needs no account, client or
keyring.

To try the screens by hand, run the pretend Google in `scripts/fake-google.py` (Python 3, standard
library only, listens on 127.0.0.1) and point a **debug** build at it:

```bash
python3 ../scripts/fake-google.py &        # prints NOTEDECK_GOOGLE_FAKE=http://127.0.0.1:8642
NOTEDECK_GOOGLE_FAKE=http://127.0.0.1:8642 cargo tauri dev
```

It serves sign-in, Tasks and Calendar with a few invented entries, and `/ctl` changes them as
somebody using Google would (see the top of the script). It is far simpler than Google and says
nothing about how Google behaves. See the testing guide in `docs/`.

The UI is compiled into the app binary, so after changing anything in `ui-wasm/` or `ui/`,
rebuild and restart the app (reloading the window is not enough).

**Debug hook:** in debug builds, `NOTEDECK_EVAL_FILE=/path/to/probe.js cargo run` evaluates that
file in the main window every time it changes, and `window.__ndw` exposes the UI state. Use it
to inspect or drive the UI from a terminal. Neither exists in release builds.

## How the code is organized

| Folder | What it is |
|---|---|
| `src-tauri/src/` | Rust backend: Tauri commands (`commands.rs`), library and file operations, SQLite index and search (`db.rs`, `indexer.rs`), file watcher, the `notefile://` protocol (`protocol.rs`), and the renderers for Markdown, Word, PowerPoint, spreadsheets and LaTeX. |
| `ui-wasm/` | The user interface, written in Rust with [Leptos](https://leptos.dev) and compiled to WebAssembly by Trunk. App shell in `src/*.rs`, one viewer/editor per file type in `src/viewers/`. |
| `crates/notedeck-types/` | Serde types shared by the backend and the UI. Every value that crosses the IPC boundary is defined here once. |
| `ui/` | Static assets: `app.css`, `frame-bridge.js` (injected into note previews), the icon, and vendored pdf.js and KaTeX. |

The README's *Project layout* section lists each backend module.

## Ground rules

These protect users' notes and keep the app working offline. Pull requests that break them
can't be merged.

1. **Offline by default.** NoteDeck must never load fonts, scripts or anything else from the
   network. Third-party code is vendored under `ui/vendor/` with its version and license noted in
   the README. NoteDeck itself calls a web service for three things only, all from Rust: Google
   sync, which is optional (the UI never sees a token, and nothing is contacted until the user
   connects), the update check, which reads `latest.json` of the newest GitHub release, sends
   nothing about the user, and can be turned off, and a web bookmark (`bookmark.rs`), which visits
   the page once when the user asks for it.
2. **Path safety.** Paths from the UI are always `(root, relative path)`. Turn them into
   filesystem paths only through `AppState::resolve` / `state::safe_join`, which reject `..`
   and symlinks that escape the library. Never `root.join(rel)` directly.
3. **Note sandboxing.** HTML and Markdown notes render in sandboxed iframes without
   `allow-same-origin`, and their content security policy (`NOTE_CSP`) must never allow
   `ipc:`. The tests in `protocol.rs` pin these properties; keep them passing.
4. **Renames go through the database.** Moving or renaming files must use `db::rename_path` so
   tags, favorites and companion notes follow the file.
5. **Old configs keep loading.** New fields in `Config` need `#[serde(default)]`.
6. **Prefer what's already there.** Reuse crates already in `Cargo.toml` before adding a new
   dependency, and explain any new one in the PR.

### Common changes

* **New Tauri command:** add it to `commands.rs`, put its argument/result types in
  `notedeck-types`, and register it in the `generate_handler!` list in `main.rs`.
* **New file format:** update `library::kind_of`, the viewer dispatcher in
  `ui-wasm/src/viewers/mod.rs`, and `indexer::extract_text` so it is searchable.
* **Leptos `view!` gotcha:** wrap attribute closures that contain `<` or `>` in braces,
  e.g. `disabled={move || a >= b}`. Without braces the `>` ends the tag and the rest of the
  expression is rendered as text.

## Pull request checklist

- [ ] `cargo test` passes in `src-tauri/`, `crates/notedeck-types/` and `ui-wasm/`
- [ ] `trunk build` in `ui-wasm/` succeeds with no warnings
- [ ] New behaviour has unit tests where practical (parsers and renderers especially)
- [ ] You tried the change in the running app
- [ ] No network access added beyond what ground rule 1 allows; no new dependency without a
      reason in the PR
- [ ] README updated if you changed features, shortcuts or build steps

Write commit messages in the imperative mood with a short summary line
("Render PowerPoint tables in Rust", "Fix toolbar back/forward"), and keep one logical change
per commit.

## Releases

Maintainers release by bumping the version in `src-tauri/tauri.conf.json`,
`src-tauri/Cargo.toml` and `ui-wasm/Cargo.toml`, then pushing a `v*` tag. GitHub Actions builds
the Linux, Windows and Mac installers and publishes the GitHub Release automatically. The download
links in the README point at a specific version and should be updated at the same time.

In `CHANGELOG.md`, rename `## Unreleased` to `## 1.2.3 (2027-01-31)` in the same commit: the app
shows that text in "What's new", and the release page uses it. The workflow stops at once if the
section, the version or the update key is missing.

Installed copies find a release through its `latest.json`, and install a Windows setup or an
AppImage only if it was signed with the key whose public half is in `src-tauri/tauri.conf.json`.
The owner of the repository makes that key once with `scripts/setup-update-key.sh`. Without the
private key no installed copy ever accepts another update, so keep a backup. The pictures of the
Windows setup come from `scripts/build-installer-art.py`.

## License

By contributing, you agree that your contributions are licensed under the project's
[MIT License](LICENSE).
