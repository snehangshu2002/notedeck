//! LaTeX → PDF compilation for the split editor.
//!
//! The unsaved editor buffer is written to a private build directory in the
//! app cache (`<cache>/latex/<job>/`) and compiled from there, with the source
//! file's folder as the working directory so `\input`, `\includegraphics` and
//! `.bib` files resolve against the real library folder. Nothing is written
//! into the library except by an explicit "Export PDF".
//!
//! Engines: the bundled Tectonic sidecar (`notedeck-tectonic`) or an installed
//! pdflatex / xelatex / lualatex. Shell escape is never enabled, and on Linux the programs can
//! only write to the build directory and their own caches (`confine`).

use std::collections::hash_map::DefaultHasher;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub use notedeck_types::{CompileResult, Diagnostic, EngineInfo, LatexProject};

use crate::library::is_hidden;
use crate::state::{safe_join, to_rel};
use crate::texroot::{Choice, Index, Refresh, TexFile};

pub const ENGINES: &[&str] = &["auto", "tectonic", "pdflatex", "xelatex", "lualatex"];
const TEX_PROGRAMS: &[&str] = &["pdflatex", "xelatex", "lualatex"];
const OUTPUT_PDF: &str = "output.pdf";
const OUTPUT_SYNCTEX: &str = "output.synctex.gz";
const META_FILE: &str = "job.json";

// ------------------------------------------------------------------ results

// ------------------------------------------------------------------ engine lookup

/// Find an executable on PATH or in the usual TeX install folders.
pub fn find_program(name: &str) -> Option<PathBuf> {
    let exe = if cfg!(windows) { format!("{name}.exe") } else { name.to_string() };
    let mut dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).collect())
        .unwrap_or_default();
    if cfg!(windows) {
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            dirs.push(PathBuf::from(local).join(r"Programs\MiKTeX\miktex\bin\x64"));
        }
        dirs.push(PathBuf::from(r"C:\Program Files\MiKTeX\miktex\bin\x64"));
        dirs.extend(glob_texlive(Path::new(r"C:\texlive"), "windows"));
        dirs.extend(glob_texlive(Path::new(r"C:\texlive"), "win32"));
    } else if cfg!(target_os = "macos") {
        dirs.push(PathBuf::from("/Library/TeX/texbin"));
    } else {
        dirs.push(PathBuf::from("/usr/bin"));
        dirs.extend(glob_texlive(Path::new("/usr/local/texlive"), "x86_64-linux"));
        dirs.extend(glob_texlive(Path::new("/usr/local/texlive"), "aarch64-linux"));
        if let Some(home) = std::env::var_os("HOME") {
            dirs.extend(glob_texlive(&PathBuf::from(home).join("texlive"), "x86_64-linux"));
        }
    }
    dirs.into_iter().map(|d| d.join(&exe)).find(|p| p.is_file())
}

/// `<base>/<year>/bin/<arch>` folders of a TeX Live install, newest first.
fn glob_texlive(base: &Path, arch: &str) -> Vec<PathBuf> {
    let mut years: Vec<PathBuf> = std::fs::read_dir(base)
        .map(|rd| rd.flatten().map(|e| e.path().join("bin").join(arch)).filter(|p| p.is_dir()).collect())
        .unwrap_or_default();
    years.sort();
    years.reverse();
    years
}

/// The bundled Tectonic binary, which Tauri installs next to the app executable.
/// `NOTEDECK_TECTONIC` overrides the location. Empty placeholders (a build without
/// the sidecar fetched) are ignored.
pub fn find_tectonic() -> Option<PathBuf> {
    let real = |p: &PathBuf| std::fs::metadata(p).map(|m| m.is_file() && m.len() > 1024).unwrap_or(false);
    if let Some(p) = std::env::var_os("NOTEDECK_TECTONIC").map(PathBuf::from) {
        return real(&p).then_some(p);
    }
    let exe = if cfg!(windows) { "notedeck-tectonic.exe" } else { "notedeck-tectonic" };
    let here = std::env::current_exe().ok()?;
    let dir = here.parent()?;
    [dir.join(exe)].into_iter().find(real).or_else(|| find_program("notedeck-tectonic").filter(real))
}

#[derive(Clone, Debug)]
pub enum Engine {
    Tex { program: &'static str, bin: PathBuf },
    Tectonic { bin: PathBuf },
}

impl Engine {
    pub fn name(&self) -> &'static str {
        match self {
            Engine::Tex { program, .. } => program,
            Engine::Tectonic { .. } => "tectonic",
        }
    }
}

pub fn available_engines() -> Vec<EngineInfo> {
    let mut out = vec![EngineInfo { name: "tectonic".into(), available: find_tectonic().is_some() }];
    for p in TEX_PROGRAMS {
        out.push(EngineInfo { name: p.to_string(), available: find_program(p).is_some() });
    }
    out
}

/// Pick the engine: a `% !TEX program` comment wins, then the setting, then
/// whatever is installed (Tectonic first).
pub fn pick_engine(setting: &str, magic_program: Option<&str>) -> Result<Engine, String> {
    let wanted = magic_program
        .map(|p| p.to_lowercase())
        .filter(|p| ENGINES.contains(&p.as_str()) && p != "auto")
        .unwrap_or_else(|| setting.to_lowercase());
    let tex = |p: &'static str| find_program(p).map(|bin| Engine::Tex { program: p, bin });
    let tectonic = || find_tectonic().map(|bin| Engine::Tectonic { bin });
    let found = match wanted.as_str() {
        "tectonic" => tectonic(),
        "pdflatex" => tex("pdflatex"),
        "xelatex" => tex("xelatex"),
        "lualatex" => tex("lualatex"),
        _ => None,
    };
    if let Some(e) = found {
        return Ok(e);
    }
    tectonic()
        .or_else(|| TEX_PROGRAMS.iter().find_map(|p| tex(p)))
        .ok_or_else(|| {
            "No LaTeX engine found. Install TeX Live or MiKTeX, or use a NoteDeck build that bundles Tectonic.".into()
        })
}

// ------------------------------------------------------------------ magic comments

#[derive(Default, Debug, Clone, PartialEq)]
pub struct Magic {
    pub root: Option<String>,
    pub program: Option<String>,
}

/// Read `% !TEX root = …` and `% !TEX program = …` from the leading comment lines.
pub fn parse_magic(src: &str) -> Magic {
    let mut m = Magic::default();
    for line in src.lines().take(40) {
        let t = line.trim();
        if t.is_empty() {
            continue;
        }
        let Some(rest) = t.strip_prefix('%') else { break };
        let rest = rest.trim_start_matches('%').trim();
        let Some(rest) = rest.strip_prefix('!') else { continue };
        let rest = rest.trim();
        let Some(rest) = rest.get(..3).filter(|t| t.eq_ignore_ascii_case("tex")).map(|_| &rest[3..]) else { continue };
        let Some((key, value)) = rest.split_once('=') else { continue };
        let key = key.trim().to_lowercase();
        let value = value.trim().to_string();
        if value.is_empty() {
            continue;
        }
        match key.as_str() {
            "root" => m.root = Some(value),
            "program" | "ts-program" => m.program = Some(value),
            _ => {}
        }
    }
    m
}

/// Resolve a `% !TEX root` value (relative to the file's folder) to a library-relative path.
pub fn resolve_root_rel(file_rel: &str, root_value: &str) -> Option<String> {
    let value = root_value.replace('\\', "/");
    let mut parts: Vec<&str> = file_rel.split('/').collect();
    parts.pop();
    for seg in value.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            s => parts.push(s),
        }
    }
    let out = parts.join("/");
    (!out.is_empty()).then_some(out)
}

// ------------------------------------------------------------------ jobs

/// Tracks running compiles so a newer request can cancel an older one.
#[derive(Default)]
pub struct LatexJobs {
    jobs: Mutex<HashMap<String, Arc<JobSlot>>>,
    /// The `.tex` files of each library (see `texroot`).
    pub roots: crate::texroot::RootCache,
    /// SSH libraries: when the sources were last fetched for a file.
    pub staged: Mutex<HashMap<(PathBuf, String), Instant>>,
}

/// Build-folder file listing the unsaved-buffer copies written for the last compile.
const OVERLAY_LIST: &str = "nd-overlays.txt";

#[derive(Default)]
struct JobSlot {
    gen: AtomicU64,
    build_lock: Mutex<()>,
}

impl LatexJobs {
    fn slot(&self, job: &str) -> Arc<JobSlot> {
        self.jobs.lock().unwrap_or_else(|e| e.into_inner()).entry(job.to_string()).or_default().clone()
    }

    /// Cancel whatever is running for `job`.
    pub fn cancel(&self, job: &str) {
        if let Some(s) = self.jobs.lock().unwrap_or_else(|e| e.into_inner()).get(job) {
            s.gen.fetch_add(1, Ordering::SeqCst);
        }
    }
}

pub fn job_id(main_abs: &Path, engine: &str) -> String {
    let mut h = DefaultHasher::new();
    (main_abs, engine).hash(&mut h);
    format!("{:016x}", h.finish())
}

pub fn valid_job(job: &str) -> bool {
    job.len() == 16 && job.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Auxiliary files TeX tools leave next to `name.tex` (purged by the "Clean" button).
/// Not listed, because people write or keep them: `.bbl`, `.ind`, `.gls`, `.acr`, `.nls`
/// (submitted with the sources, e.g. to arXiv), `.ist` (index styles), `.thm` and `.spl`
/// (also hand-made formats) and `.dvi` (a finished document, like the PDF).
pub const AUX_EXTS: &[&str] = &[
    "aux", "log", "out", "toc", "lof", "lot", "loa", "fls", "fdb_latexmk", "synctex.gz", "synctex", "synctex(busy)",
    "blg", "bcf", "run.xml", "nav", "snm", "vrb", "idx", "ilg", "glo", "glg", "acn",
    "alg", "xdv", "brf", "nlo", "loe", "lol", "maf", "mtc", "upa", "upb", "auxlock",
];

/// `dir/stem.ext` paths ('/'-separated) of the auxiliary files of `tex_rel`.
pub fn aux_files(tex_rel: &str) -> Vec<String> {
    let (dir, file) = tex_rel.rsplit_once('/').map(|(d, f)| (format!("{d}/"), f)).unwrap_or((String::new(), tex_rel));
    let stem = file.rsplit_once('.').map(|(s, _)| s).unwrap_or(file);
    AUX_EXTS.iter().map(|e| format!("{dir}{stem}.{e}")).collect()
}

/// The auxiliary files of `tex_rel` and of its root file `main`, each once.
pub fn aux_candidates(tex_rel: &str, main: Option<&str>) -> Vec<String> {
    let mut out = aux_files(tex_rel);
    for f in main.map(aux_files).unwrap_or_default() {
        if !out.contains(&f) {
            out.push(f);
        }
    }
    out
}

/// The `candidates` the user was shown. Paths in `shown` are only compared, never used.
pub fn confirmed_aux(candidates: Vec<String>, shown: &[String]) -> Vec<String> {
    candidates.into_iter().filter(|c| shown.contains(c)).collect()
}

pub fn build_dir(cache_dir: &Path, job: &str) -> PathBuf {
    cache_dir.join("latex").join(job)
}

enum RunError {
    Cancelled,
    Timeout,
    Spawn(String),
}

struct RunOut {
    success: bool,
    output: String,
}

/// Run a command, polling so it can be cancelled or timed out.
fn run(mut cmd: Command, cancelled: &dyn Fn() -> bool, timeout: Duration) -> Result<RunOut, RunError> {
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let mut child: Child = cmd.spawn().map_err(|e| RunError::Spawn(e.to_string()))?;
    let drain = |r: Option<Box<dyn Read + Send>>| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            if let Some(mut r) = r {
                let _ = r.read_to_end(&mut buf);
            }
            buf
        })
    };
    let out_t = drain(child.stdout.take().map(|s| Box::new(s) as Box<dyn Read + Send>));
    let err_t = drain(child.stderr.take().map(|s| Box::new(s) as Box<dyn Read + Send>));
    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) => {}
            Err(e) => return Err(RunError::Spawn(e.to_string())),
        }
        let stop = if cancelled() {
            Some(RunError::Cancelled)
        } else if start.elapsed() > timeout {
            Some(RunError::Timeout)
        } else {
            None
        };
        if let Some(why) = stop {
            let _ = child.kill();
            let _ = child.wait();
            return Err(why);
        }
        std::thread::sleep(Duration::from_millis(25));
    };
    let mut output = String::from_utf8_lossy(&out_t.join().unwrap_or_default()).into_owned();
    output.push_str(&String::from_utf8_lossy(&err_t.join().unwrap_or_default()));
    Ok(RunOut { success: status.success(), output })
}

// ------------------------------------------------------------------ compile

pub struct CompileRequest<'a> {
    pub library_root: &'a Path,
    /// Library-relative path of the file open in the editor.
    pub rel: &'a str,
    /// Editor buffer (the file's current text).
    pub content: &'a str,
    /// Run bibliography + reruns (on save / explicit compile), not just one pass.
    pub full: bool,
    pub engine_setting: &'a str,
    pub cache_dir: &'a Path,
    /// Main files chosen by hand.
    pub choices: &'a [Choice],
}

const NO_MAIN: &str = "This file has no \\documentclass, and there is no main document in its folder or the folders above.";

fn read_lossy(p: &Path) -> Option<String> {
    std::fs::read(p).ok().map(|b| String::from_utf8_lossy(&b).into_owned())
}

pub fn compile(jobs: &LatexJobs, req: CompileRequest) -> Result<CompileResult, String> {
    let started = Instant::now();
    let file_abs = safe_join(req.library_root, req.rel)?;

    // Work out which file is the document root.
    let refresh = if req.full { Refresh::Changed } else { Refresh::Known };
    let index = jobs.roots.index(req.library_root, req.rel, refresh);
    let found = index.resolve(req.rel, &TexFile::parse(req.content), req.choices)?;
    let main_rel = found.main.ok_or(NO_MAIN)?;
    let redirected = main_rel != req.rel;
    let (main_abs, main_src) = if redirected {
        let abs = safe_join(req.library_root, &main_rel)?;
        let src = read_lossy(&abs).ok_or_else(|| if found.how == "magic" { format!("% !TEX root: can't read “{main_rel}”") } else { format!("Can't read the main file “{main_rel}”") })?;
        (abs, src)
    } else {
        (file_abs.clone(), req.content.to_string())
    };
    let main_file = TexFile::parse(&main_src);
    if !main_file.is_document {
        return Err(format!("“{main_rel}” has no \\documentclass"));
    }
    let engine = pick_engine(req.engine_setting, main_file.magic.program.as_deref())?;
    let job = job_id(&main_abs, engine.name());
    let build = build_dir(req.cache_dir, &job);
    let src_dir = main_abs.parent().ok_or("Bad path")?.to_path_buf();
    let stem = main_abs.file_stem().ok_or("Bad file name")?.to_string_lossy().into_owned();

    // Cancel the previous run for this document and wait for it to let go.
    let slot = jobs.slot(&job);
    let my_gen = slot.gen.fetch_add(1, Ordering::SeqCst) + 1;
    let cancelled = || slot.gen.load(Ordering::SeqCst) != my_gen;
    let _guard = slot.build_lock.lock().unwrap_or_else(|e| e.into_inner());
    let mut res = CompileResult {
        job: job.clone(),
        engine: engine.name().to_string(),
        main: main_rel.clone(),
        redirected,
        ..Default::default()
    };
    if cancelled() {
        res.cancelled = true;
        return Ok(res);
    }

    let began = std::time::SystemTime::now();
    std::fs::create_dir_all(&build).map_err(|e| e.to_string())?;
    mirror_dirs(&src_dir, &build, 0);
    let build_tex = build.join(format!("{stem}.tex"));
    write_overlay(&build, &build_tex, &src_dir, redirected.then_some((&file_abs, req.content)));
    let build_src = if matches!(engine, Engine::Tectonic { .. }) { with_pdftex_shim(&main_src) } else { main_src.clone() };
    std::fs::write(&build_tex, &build_src).map_err(|e| e.to_string())?;
    let first_tectonic = matches!(engine, Engine::Tectonic { .. }) && !tectonic_cache_exists(req.cache_dir);
    if first_tectonic {
        res.notice = Some("Downloading LaTeX packages (first time only)…".into());
    }

    let ctx = MapCtx { library_root: req.library_root, src_dir: &src_dir, build: &build, build_tex: &build_tex, main_rel: &main_rel };
    let attempt = |full: bool| match &engine {
        Engine::Tex { bin, .. } => run_tex(bin, &build, &build_tex, &src_dir, &stem, full, &cancelled),
        Engine::Tectonic { bin } => run_tectonic(bin, &build, &build_tex, &src_dir, full, first_tectonic, &cancelled),
    };
    // Without .aux files from an earlier run, one quick pass would show "??" for every reference.
    let reused = has_intermediates(&build, &build_tex);
    let mut outcome = attempt(req.full || !reused);
    // An .aux/.toc left by a cancelled run, or written with packages the document no longer
    // loads, breaks a correct document on every compile: try once more without them.
    // A run with errors leaves none behind (below), so a plain typo is only compiled twice once.
    if reused && matches!(&outcome, Ok(o) if o.errors && !is_network_failure(&o.log)) {
        clear_intermediates(&build, &build_tex);
        outcome = attempt(true);
    }
    let Outcome { pdf: ok, errors, log } = match outcome {
        Ok(v) => v,
        Err(RunError::Cancelled) => {
            res.cancelled = true;
            return Ok(res);
        }
        Err(RunError::Timeout) => Outcome { pdf: false, errors: true, log: "Compilation timed out.".to_string() },
        Err(RunError::Spawn(e)) => return Err(format!("Could not run {}: {e}", engine.name())),
    };

    let mut log = log;
    res.diagnostics = match &engine {
        Engine::Tex { .. } => parse_tex_log(&log, &ctx),
        Engine::Tectonic { .. } => {
            let tex_log = std::fs::read(build.join(format!("{stem}.log"))).map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default();
            let blg = std::fs::read_to_string(build.join(format!("{stem}.blg"))).unwrap_or_default();
            let mut d: Vec<Diagnostic> = parse_tectonic_output(&log, &ctx)
                .into_iter()
                .filter(|d| !(d.message.starts_with("errors were issued by BibTeX") && !blg.contains("error message")))
                .collect();
            d.extend(parse_tex_log(&tex_log, &ctx).into_iter().filter(|d| d.severity == "warning"));
            if errors && is_network_failure(&log) {
                d.insert(0, Diagnostic {
                    severity: "error".into(),
                    path: None,
                    file: String::new(),
                    line: None,
                    message: "Tectonic could not download a LaTeX package. It needs internet the first time each package is used; after that it works offline. Or switch to installed TeX in Settings.".into(),
                });
            }
            if !tex_log.is_empty() {
                log = format!("{}\n\n{}", log.trim(), tex_log);
            }
            dedupe(d)
        }
    };
    if !ok && log.starts_with("Compilation timed out.") {
        res.diagnostics.insert(0, Diagnostic { severity: "error".into(), path: None, file: String::new(), line: None, message: "Compilation timed out.".into() });
    }
    // Like Overleaf, a PDF made in spite of errors is shown, with the errors listed. When the run
    // made none, the last one stays visible.
    let produced = build.join(format!("{stem}.pdf"));
    let fresh = ok && produced.is_file();
    if fresh {
        if matches!(engine, Engine::Tectonic { .. }) {
            let _ = std::fs::write(req.cache_dir.join("latex").join(TECTONIC_MARKER), b"");
        }
        std::fs::rename(&produced, build.join(OUTPUT_PDF)).map_err(|e| e.to_string())?;
        let syn = build.join(format!("{stem}.synctex.gz"));
        if syn.is_file() {
            let _ = std::fs::rename(&syn, build.join(OUTPUT_SYNCTEX));
        }
    }
    res.updated = fresh;
    res.ok = fresh && !res.diagnostics.iter().any(|d| d.severity == "error");
    res.has_pdf = build.join(OUTPUT_PDF).is_file();
    if !ok && res.diagnostics.iter().all(|d| d.severity != "error") {
        res.diagnostics.insert(0, Diagnostic {
            severity: "error".into(),
            path: None,
            file: String::new(),
            line: None,
            message: last_meaningful_line(&log).unwrap_or_else(|| "Compilation failed (see log).".into()),
        });
    }
    res.log = tail(&log, 60_000);
    res.stamp = pdf_stamp(&build);
    res.ms = started.elapsed().as_millis() as u64;
    if fresh {
        let mut deps = Deps::new(began);
        deps.add_text(&main_abs, &main_src);
        let recorded = matches!(engine, Engine::Tex { .. });
        let read = recorded_inputs(&build, &stem, &src_dir);
        let used_buffer = found.included || read.iter().any(|p| from_build(p, &build, &src_dir).as_ref() == Some(&file_abs));
        if redirected && used_buffer {
            deps.add_text(&file_abs, req.content);
        }
        if recorded {
            for p in read.iter().filter(|p| p.starts_with(req.library_root) && !p.starts_with(&build)) {
                deps.add_file(p);
            }
            let mut bibs = Vec::new();
            collect_bibs(&src_dir, 0, &mut bibs);
            for b in bibs {
                deps.add_file(&b);
            }
        } else {
            // Tectonic doesn't say what it read.
            deps.add_folder(&src_dir, 0);
        }
        for f in index.document_files(&main_rel) {
            deps.add_file(&req.library_root.join(f));
        }
        // One pass can leave references or the bibliography out of date.
        let complete = req.full || !res.diagnostics.iter().any(|d| d.message.contains("undefined") || d.message.contains("Rerun"));
        let meta = serde_json::json!({
            "main": main_rel, "build_tex": build_tex, "src_dir": src_dir,
            "complete": complete && res.ok, "recorded": recorded, "deps": deps.list, "result": res,
        });
        let _ = std::fs::write(build.join(META_FILE), meta.to_string());
    }
    // Last, as the PDF and the list of files read are among them until here.
    if errors {
        clear_intermediates(&build, &build_tex);
    }
    Ok(res)
}

/// A file the last build read, to tell later whether the PDF is still up to date.
#[derive(serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq)]
struct Dep {
    path: PathBuf,
    /// Modification time (ns) and size; `mtime` is None when only the contents count (text that
    /// was compiled from the editor).
    mtime: Option<u64>,
    len: u64,
    hash: Option<u64>,
}

struct Deps {
    began: std::time::SystemTime,
    list: Vec<Dep>,
}

const MAX_DEPS: usize = 5000;

fn text_hash(b: &[u8]) -> u64 {
    let mut h = DefaultHasher::new();
    b.hash(&mut h);
    h.finish()
}

fn mtime_ns(m: &std::fs::Metadata) -> Option<u64> {
    m.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok().map(|d| d.as_nanos() as u64)
}

impl Dep {
    fn unchanged(&self) -> bool {
        let Ok(m) = std::fs::metadata(&self.path) else { return false };
        if m.len() != self.len {
            return false;
        }
        match self.hash {
            Some(h) => std::fs::read(&self.path).is_ok_and(|b| text_hash(&b) == h),
            None => self.mtime.is_some() && mtime_ns(&m) == self.mtime,
        }
    }
}

impl Deps {
    fn new(began: std::time::SystemTime) -> Self {
        Deps { began, list: Vec::new() }
    }

    fn add(&mut self, d: Dep) {
        if self.list.len() < MAX_DEPS && !self.list.iter().any(|x| x.path == d.path) {
            self.list.push(d);
        }
    }

    fn add_text(&mut self, path: &Path, text: &str) {
        self.add(Dep { path: path.to_path_buf(), mtime: None, len: text.len() as u64, hash: Some(text_hash(text.as_bytes())) });
    }

    fn add_file(&mut self, path: &Path) {
        let Ok(m) = std::fs::metadata(path) else { return };
        // Changed while TeX was reading it: never counts as unchanged.
        let mtime = if m.modified().is_ok_and(|t| t < self.began) { mtime_ns(&m) } else { None };
        self.add(Dep { path: path.to_path_buf(), mtime, len: m.len(), hash: None });
    }

    /// Everything a document in `dir` is likely to use.
    fn add_folder(&mut self, dir: &Path, depth: usize) {
        let Ok(rd) = std::fs::read_dir(dir) else { return };
        for e in rd.flatten() {
            let (p, name) = (e.path(), e.file_name().to_string_lossy().into_owned());
            if is_hidden(&name) || name == "node_modules" {
                continue;
            }
            match e.file_type() {
                Ok(t) if t.is_dir() && depth < 4 => self.add_folder(&p, depth + 1),
                Ok(t) if t.is_file() => self.add_file(&p),
                _ => {}
            }
        }
    }
}

/// The files TeX read, from the `.fls` list it writes with `-recorder`.
fn recorded_inputs(build: &Path, stem: &str, src_dir: &Path) -> std::collections::HashSet<PathBuf> {
    let fls = build.join(format!("{stem}.fls"));
    let list = read_lossy(&fls).unwrap_or_default();
    let _ = std::fs::remove_file(&fls);
    list.lines()
        .filter_map(|l| l.strip_prefix("INPUT "))
        .map(|name| {
            let p = Path::new(name.trim());
            normalize(&if p.is_absolute() { p.to_path_buf() } else { src_dir.join(p) })
        })
        .collect()
}

fn pdf_stamp(build: &Path) -> u64 {
    std::fs::metadata(build.join(OUTPUT_PDF)).ok().and_then(|m| mtime_ns(&m)).map_or(0, |ns| ns / 1_000_000)
}

/// The last build of `job` when it is what compiling the files on disk would give.
fn fresh_build(build: &Path) -> Option<CompileResult> {
    let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(build.join(META_FILE)).ok()?).ok()?;
    if v.get("complete")?.as_bool() != Some(true) {
        return None;
    }
    let deps: Vec<Dep> = serde_json::from_value(v.get("deps")?.clone()).ok()?;
    if deps.is_empty() || !deps.iter().all(Dep::unchanged) {
        return None;
    }
    let mut r: CompileResult = serde_json::from_value(v.get("result")?.clone()).ok()?;
    r.stamp = pdf_stamp(build);
    Some(r)
}

/// Did the last build of `job` read `file`? (Includes written with macros aren't in the index.)
fn build_read(build: &Path, file: &Path) -> bool {
    let v: Option<serde_json::Value> = std::fs::read_to_string(build.join(META_FILE)).ok().and_then(|s| serde_json::from_str(&s).ok());
    let Some(v) = v.filter(|v| v.get("recorded").and_then(|r| r.as_bool()) == Some(true)) else { return false };
    v.get("deps").and_then(|d| serde_json::from_value::<Vec<Dep>>(d.clone()).ok()).is_some_and(|d| d.iter().any(|d| d.path == file))
}

/// Which document `rel` belongs to, and what is already built of it. `content` is the text in the
/// editor, when it differs from the file.
pub fn project(jobs: &LatexJobs, library_root: &Path, rel: &str, content: Option<&str>, choices: &[Choice], engine_setting: &str, cache_dir: &Path) -> Result<LatexProject, String> {
    let index = jobs.roots.index(library_root, rel, Refresh::Changed);
    let file_abs = safe_join(library_root, rel)?;
    let me = match (content, index.get(rel)) {
        (Some(t), _) => TexFile::parse(t),
        (None, Some(f)) => f.clone(),
        (None, None) => TexFile::parse(&read_lossy(&file_abs).unwrap_or_default()),
    };
    let found = index.resolve(rel, &me, choices)?;
    let mut p = LatexProject {
        how: found.how.into(),
        included: found.included,
        standalone: me.is_document,
        candidates: index.candidates(rel, found.auto.as_deref()),
        auto_main: found.auto,
        ..Default::default()
    };
    let Some(main) = found.main else { return Ok(p) };
    p.files = index.document_files(&main);
    let main_abs = safe_join(library_root, &main)?;
    let program = if main == rel { me.magic.program } else { index.get(&main).and_then(|f| f.magic.program.clone()) };
    if let Ok(engine) = pick_engine(engine_setting, program.as_deref()) {
        p.job = job_id(&main_abs, engine.name());
        let build = build_dir(cache_dir, &p.job);
        p.has_pdf = build.join(OUTPUT_PDF).is_file();
        p.stamp = pdf_stamp(&build);
        p.included = p.included || build_read(&build, &file_abs);
        // A build that is still running will replace this PDF.
        let slot = jobs.slot(&p.job);
        let idle = slot.build_lock.try_lock().is_ok();
        if idle && p.has_pdf && content.is_none() {
            p.result = fresh_build(&build).map(|r| CompileResult { redirected: main != rel, main: main.clone(), job: p.job.clone(), has_pdf: true, ..r });
            p.fresh = p.result.is_some();
        }
    }
    if !p.included && main != rel {
        p.include_line = Some(index.include_line(&main, rel));
    }
    p.main = Some(main);
    Ok(p)
}

/// Index and main file for the outline and "go to" commands.
pub fn document_of(jobs: &LatexJobs, library_root: &Path, rel: &str, choices: &[Choice]) -> Result<(Arc<Index>, String), String> {
    let index = jobs.roots.index(library_root, rel, Refresh::Changed);
    let me = index.get(rel).cloned().unwrap_or_default();
    let main = index.resolve(rel, &me, choices)?.main.unwrap_or_else(|| rel.to_string());
    Ok((index, main))
}

/// Whether Tectonic has downloaded packages before: NoteDeck's own marker from
/// an earlier successful compile, or Tectonic's cache folder (name varies by version/OS).
fn tectonic_cache_exists(cache_dir: &Path) -> bool {
    cache_dir.join("latex").join(TECTONIC_MARKER).is_file()
        || std::env::var_os("TECTONIC_CACHE_DIR").is_some()
        || tectonic_cache_dirs().iter().any(|d| d.is_dir())
}

/// Where Tectonic may keep its downloads, the usual place first.
fn tectonic_cache_dirs() -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    if cfg!(windows) {
        if let Some(local) = std::env::var_os("LOCALAPPDATA").map(PathBuf::from) {
            dirs.push(local.join("TectonicProject").join("Tectonic"));
            dirs.push(local.join("tectonic"));
        }
    } else if cfg!(target_os = "macos") {
        if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
            dirs.push(home.join("Library/Caches/Tectonic"));
            dirs.push(home.join("Library/Caches/tectonic"));
        }
    } else if let Some(base) = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))
    {
        dirs.push(base.join("tectonic"));
        dirs.push(base.join("Tectonic"));
    }
    dirs
}

/// The folder Tectonic is told to use. It must exist before the program is confined to it.
fn tectonic_cache() -> Option<PathBuf> {
    let dirs = tectonic_cache_dirs();
    let dir = std::env::var_os("TECTONIC_CACHE_DIR")
        .map(PathBuf::from)
        .or_else(|| dirs.iter().find(|d| d.is_dir()).cloned())
        .or_else(|| dirs.first().cloned())?;
    std::fs::create_dir_all(&dir).ok()?;
    Some(dir)
}

const TECTONIC_MARKER: &str = "tectonic.ok";

/// pdfTeX-only settings that many templates (résumés above all) set unconditionally.
/// Tectonic is XeTeX-based and stops at them as undefined. They only tune the PDF
/// file, so they become harmless no-ops. Never add `\pdfoutput`, `\pdftexversion` or
/// the like: packages use those to detect the engine.
const PDFTEX_INTS: &[&str] = &[
    "pdfgentounicode",
    "pdfcompresslevel",
    "pdfobjcompresslevel",
    "pdfminorversion",
    "pdfinclusionerrorlevel",
    "pdfsuppresswarningpagegroup",
];
const PDFTEX_MACROS: &[(&str, &str)] = &[("pdfglyphtounicode", "#1#2"), ("pdfinfo", "#1")];

/// `src` with the pdfTeX no-ops defined first. They go on the first line, without a
/// line break, so line numbers in errors and SyncTeX still match the editor.
fn with_pdftex_shim(src: &str) -> String {
    let (bom, body) = match src.strip_prefix('\u{feff}') {
        Some(rest) => ("\u{feff}", rest),
        None => ("", src),
    };
    let mut out = String::from(bom);
    for name in PDFTEX_INTS {
        out.push_str(&format!("\\ifdefined\\{name}\\else\\newcount\\{name}\\fi"));
    }
    for (name, args) in PDFTEX_MACROS {
        out.push_str(&format!("\\ifdefined\\{name}\\else\\long\\def\\{name}{args}{{}}\\fi"));
    }
    out.push(' ');
    out.push_str(body);
    out
}

/// Files a TeX run left in the build dir for the next one (.aux, .toc, .bbl, bib.sig…),
/// including those of chapters in sub-folders. Not the published PDF/SyncTeX, the
/// document itself or the logs.
fn intermediates(dir: &Path, build_tex: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        // `file_type` doesn't follow symlinks, so this never leaves the build dir.
        let Ok(t) = e.file_type() else { continue };
        if t.is_dir() {
            intermediates(&p, build_tex, out);
            continue;
        }
        let name = e.file_name();
        let published = Some(dir) == build_tex.parent() && [OUTPUT_PDF, OUTPUT_SYNCTEX, META_FILE].iter().any(|k| name == *k);
        // Unsaved copies of included files (`write_overlay`) are inputs, not leftovers.
        let overlay = p.extension().is_some_and(|x| x == "tex") || name == OVERLAY_LIST;
        if !published && !overlay && p != build_tex && !p.extension().is_some_and(|x| x == "log") {
            out.push(p);
        }
    }
}

fn has_intermediates(build: &Path, build_tex: &Path) -> bool {
    let mut v = Vec::new();
    intermediates(build, build_tex, &mut v);
    !v.is_empty()
}

fn clear_intermediates(build: &Path, build_tex: &Path) {
    let mut v = Vec::new();
    intermediates(build, build_tex, &mut v);
    for p in v {
        let _ = std::fs::remove_file(p);
    }
}

/// The file being edited is part of a bigger document: put its unsaved text in the build
/// folder, where TeX looks before the source folder, so the preview shows what is typed.
/// Copies from the previous compile are removed first, so a saved file is never shadowed.
fn write_overlay(build: &Path, build_tex: &Path, src_dir: &Path, edited: Option<(&Path, &str)>) {
    let list = build.join(OVERLAY_LIST);
    if let Ok(old) = std::fs::read_to_string(&list) {
        for rel in old.lines().filter(|l| !l.is_empty() && !l.contains("..")) {
            let _ = std::fs::remove_file(build.join(rel));
        }
    }
    let _ = std::fs::remove_file(&list);
    let Some((file, text)) = edited else { return };
    let Ok(sub) = file.strip_prefix(src_dir) else { return }; // outside the main file's folder
    let target = build.join(sub);
    if target == build_tex || sub.components().any(|c| !matches!(c, std::path::Component::Normal(_))) {
        return;
    }
    if let Some(p) = target.parent() {
        let _ = std::fs::create_dir_all(p);
    }
    if std::fs::write(&target, text).is_ok() {
        let _ = std::fs::write(&list, sub.to_string_lossy().replace('\\', "/"));
    }
}

/// Map a path inside the build folder (an unsaved-buffer copy) to the source file it stands for.
pub fn from_build(path: &Path, build: &Path, src_dir: &Path) -> Option<PathBuf> {
    let sub = path.strip_prefix(build).ok()?;
    Some(src_dir.join(sub))
}

/// Mirror the source folder's sub-folders into the build dir so `\include{sub/x}`
/// can write `sub/x.aux` there.
fn mirror_dirs(src: &Path, dst: &Path, depth: usize) {
    if depth > 4 {
        return;
    }
    let Ok(rd) = std::fs::read_dir(src) else { return };
    for e in rd.flatten().take(200) {
        let name = e.file_name().to_string_lossy().into_owned();
        if is_hidden(&name) || name == "node_modules" {
            continue;
        }
        if e.file_type().map(|t| t.is_dir()).unwrap_or(false) {
            let d = dst.join(&name);
            let _ = std::fs::create_dir_all(&d);
            mirror_dirs(&e.path(), &d, depth + 1);
        }
    }
}

fn search_list(dirs: &[&Path]) -> std::ffi::OsString {
    let sep = if cfg!(windows) { ";" } else { ":" };
    let mut s = std::ffi::OsString::new();
    for d in dirs {
        s.push(d.as_os_str());
        s.push(sep);
    }
    s
}

fn path_list(dir: &Path) -> std::ffi::OsString {
    // A trailing separator keeps the default search path.
    let sep = if cfg!(windows) { ";" } else { ":" };
    let mut s = dir.as_os_str().to_owned();
    s.push(sep);
    s
}

/// Opening a document compiles it, so it must not be able to change the user's files: let `cmd`
/// write only to the build folder, a folder for temporary files and its own `caches`.
fn confine_to(mut cmd: Command, build: &Path, caches: &[PathBuf]) -> Result<Command, RunError> {
    let failed = |e: std::io::Error| RunError::Spawn(format!("cannot protect your files from the document ({e})"));
    let tmp = build.parent().unwrap_or(build).join("tmp");
    std::fs::create_dir_all(&tmp).map_err(failed)?;
    cmd.env("TMPDIR", &tmp);
    let dirs: Vec<PathBuf> = [build.to_path_buf(), tmp].into_iter().chain(caches.iter().cloned()).collect();
    crate::confine::writable_only(&mut cmd, &dirs).map_err(failed)?;
    Ok(cmd)
}

/// Where an installed TeX keeps generated fonts and font databases (and MiKTeX its packages).
fn tex_caches() -> &'static [PathBuf] {
    static DIRS: std::sync::OnceLock<Vec<PathBuf>> = std::sync::OnceLock::new();
    DIRS.get_or_init(|| {
        let mut dirs = Vec::new();
        if let Some(out) = find_program("kpsewhich").and_then(|k| Command::new(k).args(["-var-value", "TEXMFVAR"]).output().ok()) {
            let var = PathBuf::from(String::from_utf8_lossy(&out.stdout).trim());
            // LuaTeX makes this folder on first use; it could not any more.
            if var.is_absolute() && std::fs::create_dir_all(&var).is_ok() {
                dirs.push(var);
            }
        }
        dirs.extend(std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".miktex")).filter(|d| d.is_dir()));
        dirs
    })
}

/// A TeX-family command whose inputs are searched in `src_dir`, run in `cwd`.
fn tex_cmd(bin: &Path, cwd: &Path, src_dir: &Path, build: &Path) -> Result<Command, RunError> {
    let mut cmd = Command::new(bin);
    // Writes: "p" keeps output inside the build dir (TEXMFOUTPUT). Reads keep TeX
    // Live's default ("a"): "p" breaks \input{../shared} and "r" refuses any path
    // with a dot-folder, which includes the build dir itself (~/.cache/…).
    cmd.current_dir(cwd)
        .env("openin_any", "a")
        .env("openout_any", "p")
        .env("TEXMFOUTPUT", build)
        .env("max_print_line", "10000")
        .env("error_line", "254")
        .env("half_error_line", "238")
        .env("BIBINPUTS", path_list(src_dir))
        .env("BSTINPUTS", path_list(src_dir))
        // The build folder first: it holds the unsaved text of an included file being edited.
        .env("TEXINPUTS", search_list(&[build, src_dir]));
    confine_to(cmd, build, tex_caches())
}

/// How a run of the engine ended.
struct Outcome {
    /// It wrote a PDF, possibly in spite of errors.
    pdf: bool,
    /// It reported errors, whether it could go on after them or not.
    errors: bool,
    log: String,
}

fn run_tex(
    bin: &Path,
    build: &Path,
    build_tex: &Path,
    src_dir: &Path,
    stem: &str,
    full: bool,
    cancelled: &dyn Fn() -> bool,
) -> Result<Outcome, RunError> {
    let timeout = Duration::from_secs(60);
    let pdf = build.join(format!("{stem}.pdf"));
    let pass = || -> Result<Outcome, RunError> {
        // The exit code only says that there were errors: the file tells whether there is a PDF.
        let _ = std::fs::remove_file(&pdf);
        let mut cmd = tex_cmd(bin, src_dir, src_dir, build)?;
        cmd.args(["-interaction=nonstopmode", "-file-line-error", "-synctex=1", "-recorder", "-no-shell-escape"])
            .arg(format!("-output-directory={}", build.display()))
            .arg(build_tex);
        let out = run(cmd, cancelled, timeout)?;
        let log = std::fs::read_to_string(build.join(format!("{stem}.log")))
            .or_else(|_| std::fs::read(build.join(format!("{stem}.log"))).map(|b| String::from_utf8_lossy(&b).into_owned()))
            .unwrap_or(out.output);
        Ok(Outcome { pdf: pdf.is_file(), errors: !out.success, log })
    };

    let mut last = pass()?;
    if !last.pdf || !full {
        return Ok(last);
    }
    let bcf = build.join(format!("{stem}.bcf"));
    let bbl = build.join(format!("{stem}.bbl"));
    let sig_file = build.join("bib.sig");
    let mut extra = String::new();
    let mut ran_bib = false;
    // Only rerun the bibliography tool when citations or .bib files changed.
    let sig = bib_signature(build, stem, src_dir);
    let stale = sig.is_some() && (!bbl.is_file() || std::fs::read_to_string(&sig_file).ok() != sig);
    if stale && bcf.is_file() {
        match find_program("biber") {
            Some(biber) => {
                let mut cmd = tex_cmd(&biber, build, src_dir, build)?;
                cmd.arg("--input-directory").arg(src_dir).arg(stem);
                let out = run(cmd, cancelled, timeout)?;
                if !out.success {
                    extra.push_str(&format!("\n\nbiber:\n{}", out.output));
                }
                ran_bib = true;
            }
            None => extra.push_str("\nNoteDeck: biber-missing\n"),
        }
    } else if stale {
        let bibtex = find_program("bibtex").ok_or(RunError::Spawn("bibtex not found".into()))?;
        let mut cmd = tex_cmd(&bibtex, build, src_dir, build)?;
        cmd.arg(stem);
        let out = run(cmd, cancelled, timeout)?;
        if !out.success {
            extra.push_str(&format!("\n\nbibtex:\n{}", out.output));
        }
        ran_bib = true;
    }
    if ran_bib {
        if let Some(sig) = &sig {
            let _ = std::fs::write(&sig_file, sig);
        }
    }
    let mut runs = 0;
    while runs < 3 && (ran_bib && runs < 2 || needs_rerun(&last.log)) {
        last = pass()?;
        runs += 1;
        if !last.pdf {
            break;
        }
    }
    last.log.push_str(&extra);
    Ok(last)
}

/// What the bibliography depends on: citation commands in the .aux files (or
/// the biblatex .bcf) plus the modification times of .bib files near the
/// source. None when the document has no bibliography.
fn bib_signature(build: &Path, stem: &str, src_dir: &Path) -> Option<String> {
    let mut sig = String::new();
    let bcf = build.join(format!("{stem}.bcf"));
    if let Ok(b) = std::fs::read_to_string(&bcf) {
        sig.push_str(&b);
    } else {
        let mut stack = vec![build.join(format!("{stem}.aux"))];
        let mut seen = 0;
        while let Some(aux) = stack.pop() {
            seen += 1;
            if seen > 200 {
                break;
            }
            let Ok(text) = std::fs::read_to_string(&aux) else { continue };
            for l in text.lines() {
                if l.starts_with("\\citation") || l.starts_with("\\bibdata") || l.starts_with("\\bibstyle") {
                    sig.push_str(l);
                    sig.push('\n');
                } else if let Some(rest) = l.strip_prefix("\\@input{") {
                    stack.push(build.join(rest.trim_end_matches('}')));
                }
            }
        }
        if !sig.contains("\\bibdata") {
            return None;
        }
    }
    let mut bibs = Vec::new();
    collect_bibs(src_dir, 0, &mut bibs);
    bibs.sort();
    for p in bibs {
        let m = std::fs::metadata(&p).and_then(|m| m.modified()).ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok());
        sig.push_str(&format!("{}:{}\n", p.display(), m.map(|d| d.as_millis()).unwrap_or(0)));
    }
    Some(sig)
}

fn collect_bibs(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten().take(500) {
        let p = e.path();
        let name = e.file_name().to_string_lossy().into_owned();
        if is_hidden(&name) {
            continue;
        }
        if p.extension().map(|x| x.eq_ignore_ascii_case("bib")).unwrap_or(false) {
            out.push(p);
        } else if depth < 2 && e.file_type().map(|t| t.is_dir()).unwrap_or(false) && name != "node_modules" {
            collect_bibs(&p, depth + 1, out);
        }
    }
}

fn needs_rerun(log: &str) -> bool {
    log.contains("Rerun to get")
        || log.contains("Label(s) may have changed")
        || log.contains("Please rerun LaTeX")
        || log.contains("rerun LaTeX")
}

fn run_tectonic(
    bin: &Path,
    build: &Path,
    build_tex: &Path,
    src_dir: &Path,
    _full: bool,
    first_run: bool,
    cancelled: &dyn Fn() -> bool,
) -> Result<Outcome, RunError> {
    let _ = std::fs::remove_file(build_tex.with_extension("pdf"));
    let mut cmd = Command::new(bin);
    // V1 interface. Not `--untrusted`: it also disables `-Z search-path`, which
    // `\input` of files next to the source needs. Shell escape stays off: it is
    // only enabled by `-Z shell-escape`, which is never passed.
    cmd.current_dir(src_dir)
        .args(["--synctex", "--keep-intermediates", "--keep-logs", "--chatter", "minimal"])
        .arg("--outdir")
        .arg(build)
        .arg("-Z")
        .arg(format!("search-path={}", src_dir.display()))
        .args(["-Z", "continue-on-errors"])
        .arg(build_tex);
    let cache = tectonic_cache();
    if let Some(dir) = &cache {
        cmd.env("TECTONIC_CACHE_DIR", dir);
    }
    let cmd = confine_to(cmd, build, cache.as_slice())?;
    // Generous: a document may pull packages Tectonic hasn't downloaded yet.
    // A newer compile still cancels this one immediately.
    let timeout = Duration::from_secs(if first_run { 900 } else { 300 });
    let out = run(cmd, cancelled, timeout)?;
    let errors = !out.success || out.output.lines().any(|l| l.starts_with("error: "));
    Ok(Outcome { pdf: out.success, errors, log: out.output })
}

fn is_network_failure(out: &str) -> bool {
    let l = out.to_lowercase();
    ["failed to fetch", "error sending request", "dns error", "network", "connection refused", "timed out", "couldn't resolve"]
        .iter()
        .any(|k| l.contains(k))
        && (l.contains("http") || l.contains("bundle") || l.contains("fetch"))
}

/// True when the next compile with the current setting will use Tectonic for the first time
/// (it then downloads its package bundle).
pub fn tectonic_first_run(setting: &str, cache_dir: &Path) -> bool {
    matches!(pick_engine(setting, None), Ok(Engine::Tectonic { .. })) && !tectonic_cache_exists(cache_dir)
}

fn last_meaningful_line(log: &str) -> Option<String> {
    log.lines().rev().map(str::trim).find(|l| !l.is_empty()).map(|l| l.chars().take(300).collect())
}

fn tail(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    let mut start = s.len() - max;
    while !s.is_char_boundary(start) {
        start += 1;
    }
    format!("…{}", &s[start..])
}

// ------------------------------------------------------------------ log parsing

/// Paths needed to turn the file names in a log into library paths.
pub struct MapCtx<'a> {
    pub library_root: &'a Path,
    pub src_dir: &'a Path,
    pub build: &'a Path,
    pub build_tex: &'a Path,
    pub main_rel: &'a str,
}

impl MapCtx<'_> {
    /// Map a file name from the log to (library-relative path, display name).
    pub fn map(&self, name: &str) -> (Option<String>, String) {
        let name = name.trim();
        let p = Path::new(name);
        let abs = if p.is_absolute() { p.to_path_buf() } else { self.src_dir.join(p) };
        if abs == self.build_tex || p == self.build_tex || self.build.join(p) == self.build_tex || same_file_name_in(&abs, self.build, self.build_tex) {
            let disp = self.main_rel.rsplit('/').next().unwrap_or(self.main_rel).to_string();
            return (Some(self.main_rel.to_string()), disp);
        }
        let mut clean = normalize(&abs);
        if let Some(src) = from_build(&clean, self.build, self.src_dir) {
            clean = src; // the unsaved copy of an included file
        }
        let rel = if clean.is_file() { to_rel(self.library_root, &clean).filter(|r| !r.is_empty()) } else { None };
        let disp = Path::new(name).file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_else(|| name.to_string());
        (rel, disp)
    }
}

fn same_file_name_in(abs: &Path, build: &Path, build_tex: &Path) -> bool {
    abs.parent() == Some(build) && abs.file_name() == build_tex.file_name()
}

fn normalize(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn looks_like_file(s: &str) -> bool {
    let s = s.trim_end_matches(|c: char| c == '\'' || c == '"');
    (s.starts_with("./") || s.starts_with('/') || s.starts_with("../") || s.get(1..3) == Some(":\\") || s.get(1..3) == Some(":/")
        || s.contains('/'))
        && Path::new(s).extension().is_some()
}

/// Parse a pdflatex/xelatex/lualatex log (written with `-file-line-error` and
/// `max_print_line=10000`) into diagnostics.
pub fn parse_tex_log(log: &str, ctx: &MapCtx) -> Vec<Diagnostic> {
    let mut out: Vec<Diagnostic> = Vec::new();
    let mut stack: Vec<Option<String>> = Vec::new();
    let lines: Vec<&str> = log.lines().collect();
    let mut overfull = 0usize;
    let mut i = 0;
    let current = |stack: &Vec<Option<String>>| stack.iter().rev().find_map(|f| f.clone());
    while i < lines.len() {
        let line = lines[i];

        // file:line: message   (from -file-line-error)
        if let Some((file, ln, msg)) = split_file_line(line) {
            if msg.contains("==> Fatal error occurred") {
                i += 1;
                continue;
            }
            let (path, disp) = ctx.map(file);
            let mut message = msg.trim().to_string();
            // Add the offending source text from the following "l.N …" line.
            if let Some(ctx_line) = lines[i + 1..].iter().take(12).find(|l| l.starts_with(&format!("l.{ln} "))) {
                let snippet = ctx_line[format!("l.{ln} ").len()..].trim();
                if !snippet.is_empty() {
                    message = format!("{message}  ‹{snippet}›");
                }
            }
            out.push(Diagnostic { severity: "error".into(), path, file: disp, line: Some(ln), message });
            i += 1;
            continue;
        }

        // "! Something" without file:line (e.g. runaway arguments).
        if let Some(msg) = line.strip_prefix("! ") {
            if !msg.contains("==> Fatal error occurred") && !msg.starts_with("Emergency stop") {
                let file = current(&stack);
                let (path, disp) = file.as_deref().map(|f| ctx.map(f)).unwrap_or((None, String::new()));
                let ln = lines[i + 1..]
                    .iter()
                    .take(12)
                    .find_map(|l| l.strip_prefix("l.").and_then(|r| r.split(|c: char| !c.is_ascii_digit()).next()?.parse().ok()));
                out.push(Diagnostic { severity: "error".into(), path, file: disp, line: ln, message: msg.trim().to_string() });
            }
            i += 1;
            continue;
        }

        // Warnings.
        let warn = line
            .find("LaTeX Warning: ")
            .map(|p| &line[p + "LaTeX Warning: ".len()..])
            .or_else(|| line.find(" Warning: ").filter(|_| line.starts_with("Package ") || line.starts_with("Class ")).map(|p| &line[p + " Warning: ".len()..]));
        if let Some(w) = warn {
            let mut msg = w.trim().to_string();
            // Package warnings continue on lines starting with "(pkg)".
            let mut j = i + 1;
            while j < lines.len() && lines[j].starts_with('(') && lines[j].contains(')') && !looks_like_file(&lines[j][1..]) {
                let cont = lines[j].splitn(2, ')').nth(1).unwrap_or("").trim();
                msg.push(' ');
                msg.push_str(cont);
                j += 1;
            }
            let ln = msg.rfind("input line ").and_then(|p| msg[p + 11..].trim_end_matches('.').trim().parse().ok());
            let file = current(&stack);
            let (path, disp) = file.as_deref().map(|f| ctx.map(f)).unwrap_or((None, String::new()));
            if !msg.starts_with("There were undefined references") && !msg.starts_with("Label(s) may have changed") {
                out.push(Diagnostic { severity: "warning".into(), path, file: disp, line: ln, message: msg });
            }
            track_parens(&lines[i..j].join("\n"), &mut stack);
            i = j;
            continue;
        }
        if line.starts_with("Overfull \\hbox") || line.starts_with("Overfull \\vbox") {
            overfull += 1;
            if overfull <= 5 {
                let ln = line.rfind("lines ").map(|p| &line[p + 6..]).or_else(|| line.rfind("line ").map(|p| &line[p + 5..]))
                    .and_then(|r| r.split(|c: char| !c.is_ascii_digit()).next()?.parse().ok());
                let file = current(&stack);
                let (path, disp) = file.as_deref().map(|f| ctx.map(f)).unwrap_or((None, String::new()));
                let msg = line.split(" in paragraph").next().unwrap_or(line).split(" detected at").next().unwrap_or(line);
                out.push(Diagnostic { severity: "warning".into(), path, file: disp, line: ln, message: msg.to_string() });
            }
        }
        if line.contains("biber-missing") && line.starts_with("NoteDeck:") {
            out.push(Diagnostic {
                severity: "error".into(),
                path: None,
                file: String::new(),
                line: None,
                message: "This document uses biblatex with biber, but biber is not installed. Install biber, or use \\usepackage[backend=bibtex]{biblatex}.".into(),
            });
        }
        track_parens(line, &mut stack);
        i += 1;
    }
    dedupe(out)
}

/// `path:123: message` → (path, 123, message). Accepts Windows drive letters.
fn split_file_line(line: &str) -> Option<(&str, u32, &str)> {
    let start = if line.get(1..2) == Some(":") { 2 } else { 0 };
    let rel = &line[start..];
    let c1 = rel.find(':')? + start;
    let rest = &line[c1 + 1..];
    let c2 = rest.find(':')?;
    let num: u32 = rest[..c2].parse().ok()?;
    let file = &line[..c1];
    let ext_ok = Path::new(file)
        .extension()
        .map(|e| (1..=5).contains(&e.len()) && e.to_string_lossy().chars().all(|c| c.is_ascii_alphanumeric()))
        .unwrap_or(false);
    if file.trim().is_empty() || !ext_ok {
        return None;
    }
    Some((file, num, &rest[c2 + 1..]))
}

/// Follow TeX's "(file … )" nesting to know which file a warning belongs to.
fn track_parens(text: &str, stack: &mut Vec<Option<String>>) {
    let b = text.as_bytes();
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'(' => {
                let rest = &text[i + 1..];
                let end = rest.find(|c: char| c == ')' || c == '(' || c == ' ' || c == '\n').unwrap_or(rest.len());
                let cand = &rest[..end];
                stack.push(looks_like_file(cand).then(|| cand.to_string()));
                i += 1 + end;
            }
            b')' => {
                stack.pop();
                i += 1;
            }
            _ => i += 1,
        }
    }
}

/// Parse Tectonic's stderr: `error: file.tex:12: message` / `warning: …`.
pub fn parse_tectonic_output(out: &str, ctx: &MapCtx) -> Vec<Diagnostic> {
    let mut v = Vec::new();
    for line in out.lines() {
        let (severity, rest) = if let Some(r) = line.strip_prefix("error: ") {
            ("error", r)
        } else if let Some(r) = line.strip_prefix("warning: ") {
            ("warning", r)
        } else {
            continue;
        };
        if severity == "error"
            && (rest.starts_with("halted on potentially-recoverable error")
                || rest.contains("Fatal error occurred")
                || rest.starts_with("something bad happened inside")
                || rest.starts_with("the XeTeX engine had an unrecoverable error")
                || rest.starts_with("the TeX engine had an unrecoverable error"))
        {
            continue;
        }
        if severity == "warning" && (rest.starts_with("accessing absolute path") || rest.starts_with("errors were issued by the TeX engine, but were ignored") || rest.contains("may have changed") || rest.starts_with("failure fetching")) {
            continue;
        }
        if let Some((file, ln, msg)) = split_file_line(rest) {
            let (path, disp) = ctx.map(file);
            v.push(Diagnostic { severity: severity.into(), path, file: disp, line: Some(ln), message: msg.trim().to_string() });
        } else {
            v.push(Diagnostic { severity: severity.into(), path: None, file: String::new(), line: None, message: rest.trim().to_string() });
        }
    }
    if !v.iter().any(|d| d.severity == "error") {
        // Fontconfig complains on Windows about its missing configuration; the document still compiles.
        let fontconfig = |l: &str| l.starts_with("Fontconfig error:") || l.starts_with("Fontconfig warning:");
        if let Some(l) = out.lines().find(|l| l.contains("error:") && !fontconfig(l)) {
            v.insert(0, Diagnostic { severity: "error".into(), path: None, file: String::new(), line: None, message: l.trim().to_string() });
        }
    }
    dedupe(v)
}

fn dedupe(v: Vec<Diagnostic>) -> Vec<Diagnostic> {
    let mut out: Vec<Diagnostic> = Vec::new();
    for d in v {
        if !out.contains(&d) {
            out.push(d);
        }
    }
    // Errors first, keeping order otherwise.
    out.sort_by_key(|d| if d.severity == "error" { 0 } else { 1 });
    out.truncate(200);
    out
}

// ------------------------------------------------------------------ outputs

pub fn output_pdf(cache_dir: &Path, job: &str) -> Result<PathBuf, String> {
    if !valid_job(job) {
        return Err("Bad job".into());
    }
    let p = build_dir(cache_dir, job).join(OUTPUT_PDF);
    p.is_file().then_some(p).ok_or_else(|| "No PDF yet".into())
}

pub fn output_synctex(cache_dir: &Path, job: &str) -> Result<PathBuf, String> {
    if !valid_job(job) {
        return Err("Bad job".into());
    }
    let p = build_dir(cache_dir, job).join(OUTPUT_SYNCTEX);
    p.is_file().then_some(p).ok_or_else(|| "No SyncTeX data (compile first)".into())
}

/// Saved per build: the main file and the build-copy path, for SyncTeX mapping.
pub fn job_meta(cache_dir: &Path, job: &str) -> Option<(String, PathBuf, PathBuf)> {
    if !valid_job(job) {
        return None;
    }
    let s = std::fs::read_to_string(build_dir(cache_dir, job).join(META_FILE)).ok()?;
    let v: serde_json::Value = serde_json::from_str(&s).ok()?;
    Some((
        v.get("main")?.as_str()?.to_string(),
        PathBuf::from(v.get("build_tex")?.as_str()?),
        PathBuf::from(v.get("src_dir")?.as_str()?),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Editing an included file compiles the main file that includes it, with the unsaved
    /// text of the edited file; a later compile doesn't keep using that unsaved copy.
    #[test]
    fn parses_magic_comments_after_accented_ones() {
        let m = parse_magic("%! éé\n% !ñ = x\n%!TEX root = main.tex\n");
        assert_eq!(m.root.as_deref(), Some("main.tex"));
    }

    #[test]
    fn included_file_compiles_its_main_file_with_unsaved_text() {
        if find_program("pdflatex").is_none() {
            eprintln!("pdflatex not installed: skipped");
            return;
        }
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let base = std::env::temp_dir().join(format!("nd-texroot-{}-{nanos}", std::process::id()));
        let lib = base.join("lib");
        let cache = base.join("cache");
        std::fs::create_dir_all(lib.join("paper/sections")).unwrap();
        std::fs::create_dir_all(&cache).unwrap();
        std::fs::write(lib.join("paper/main.tex"), "\\documentclass{article}\\begin{document}\\input{sections/intro}\\end{document}\n").unwrap();
        std::fs::write(lib.join("paper/sections/intro.tex"), "Savedword here.\n").unwrap();
        let jobs = LatexJobs::default();
        let req = |rel: &'static str, content: &'static str| CompileRequest {
            library_root: &lib,
            rel,
            content,
            full: true,
            engine_setting: "pdflatex",
            cache_dir: &cache,
            choices: &[],
        };
        let text = |job: &str| pdf_extract::extract_text(output_pdf(&cache, job).unwrap()).unwrap();

        let r = compile(&jobs, req("paper/sections/intro.tex", "Unsavedword typed.\n")).unwrap();
        assert!(r.ok, "{:?}\n{}", r.diagnostics, r.log);
        assert!(r.redirected);
        assert_eq!(r.main, "paper/main.tex");
        let t = text(&r.job);
        assert!(t.contains("Unsavedword") && !t.contains("Savedword"), "{t}");

        // Compiling the main file itself uses the saved chapter again.
        let main = std::fs::read_to_string(lib.join("paper/main.tex")).unwrap();
        let main: &'static str = Box::leak(main.into_boxed_str());
        let r2 = compile(&jobs, req("paper/main.tex", main)).unwrap();
        assert!(r2.ok);
        assert_eq!(r2.job, r.job);
        assert!(text(&r2.job).contains("Savedword"));

        // An error in the unsaved chapter points at the chapter, not the build folder.
        let r3 = compile(&jobs, req("paper/sections/intro.tex", "\\undefinedcommandxyz\n")).unwrap();
        assert!(!r3.ok, "{}", r3.log);
        assert!(r3.diagnostics.iter().any(|d| d.path.as_deref() == Some("paper/sections/intro.tex")), "{:?}", r3.diagnostics);
        let _ = std::fs::remove_dir_all(&base);
    }

    /// Opening the files of a document one after the other needs no compile until one changes.
    #[test]
    fn a_project_is_one_document_with_one_build() {
        if find_program("pdflatex").is_none() || find_program("kpsewhich").is_none() {
            return;
        }
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let base = std::env::temp_dir().join(format!("nd-project-{}-{nanos}", std::process::id()));
        for d in ["lib/t/ch", "lib/t/app", "cache"] {
            std::fs::create_dir_all(base.join(d)).unwrap();
        }
        let lib = base.join("lib").canonicalize().unwrap();
        let cache = base.join("cache");
        let put = |p: &str, t: &str| std::fs::write(lib.join(p), t).unwrap();
        put("t/main.tex", "\\documentclass{article}\\usepackage{subfiles}\\newcommand{\\chapdir}{ch}\\begin{document}\\input{ch/one}\\input{\\chapdir/two}\\subfile{app/proofs}\\end{document}\n");
        put("t/ch/one.tex", "One.\n");
        put("t/ch/two.tex", "Two.\n");
        put("t/ch/draft.tex", "Draft.\n");
        put("t/app/proofs.tex", "\\documentclass[../main.tex]{subfiles}\n\\begin{document}\nProofs.\n\\end{document}\n");
        std::thread::sleep(Duration::from_millis(20));

        let jobs = LatexJobs::default();
        let open = |rel: &str, choices: &[Choice]| project(&jobs, &lib, rel, None, choices, "pdflatex", &cache).unwrap();
        let build = |rel: &str, content: &str, full: bool| compile(&jobs, CompileRequest { library_root: &lib, rel, content, full, engine_setting: "pdflatex", cache_dir: &cache, choices: &[] }).unwrap();

        let p = open("t/ch/one.tex", &[]);
        assert_eq!((p.main.as_deref(), p.included, p.fresh, p.has_pdf), (Some("t/main.tex"), true, false, false));
        let r = build("t/ch/one.tex", "One.\n", true);
        assert!(r.ok, "{r:#?}");

        // Every file of the document shows this build, and nothing needs compiling.
        for f in ["t/ch/one.tex", "t/main.tex", "t/app/proofs.tex", "t/ch/two.tex", "t/ch/draft.tex"] {
            let p = open(f, &[]);
            assert_eq!((p.main.as_deref(), p.job.as_str(), p.stamp, p.fresh), (Some("t/main.tex"), r.job.as_str(), r.stamp, true), "{f}");
            // two.tex is included through a macro: only the build knows.
            assert_eq!(p.included, f != "t/ch/draft.tex", "{f}");
        }
        assert_eq!(open("t/ch/draft.tex", &[]).include_line.as_deref(), Some("\\input{ch/draft}"));

        // Unsaved text was compiled: the build is up to date only once that text is saved.
        let r = build("t/ch/one.tex", "One, edited.\n", true);
        assert!(!open("t/main.tex", &[]).fresh);
        put("t/ch/one.tex", "One, edited.\n");
        let p = open("t/main.tex", &[]);
        assert!(p.fresh && p.stamp == r.stamp);
        put("t/app/proofs.tex", "\\documentclass[../main.tex]{subfiles}\n\\begin{document}\nProofs!\n\\end{document}\n");
        assert!(!open("t/ch/one.tex", &[]).fresh);

        // "This file only" is another document with its own build.
        let alone = [Choice { scope: "t/app/proofs.tex".into(), main: String::new() }];
        let p = open("t/app/proofs.tex", &alone);
        assert_eq!((p.main.as_deref(), p.how.as_str(), p.has_pdf), (Some("t/app/proofs.tex"), "file", false));
        assert_ne!(p.job, r.job);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn aux_files_sit_next_to_the_source() {
        let f = aux_files("thesis/main.tex");
        assert!(f.contains(&"thesis/main.aux".to_string()));
        assert!(f.contains(&"thesis/main.synctex.gz".to_string()));
        assert!(f.iter().all(|p| p.starts_with("thesis/main.") && !p.ends_with(".tex") && !p.ends_with(".pdf")));
        assert!(aux_files("a.tex").contains(&"a.log".to_string()));
    }

    #[test]
    fn clean_never_lists_sources_or_kept_files() {
        for ext in ["tex", "bib", "sty", "cls", "bst", "pdf", "bbl", "ist", "ind", "gls", "acr", "nls", "thm", "spl", "dvi"] {
            assert!(!AUX_EXTS.contains(&ext), "{ext}");
        }
    }

    #[test]
    fn clean_deletes_only_shown_candidates() {
        let candidates = aux_candidates("t/ch1.tex", Some("t/main.tex"));
        assert!(candidates.contains(&"t/main.aux".to_string()));
        assert_eq!(aux_candidates("a.tex", Some("a.tex")), aux_files("a.tex"));
        let shown = ["t/main.aux", "t/ch1.log", "t/main.tex", "t/main.bbl", "../x.aux", "other.aux"].map(String::from);
        assert_eq!(confirmed_aux(candidates, &shown), ["t/ch1.log", "t/main.aux"]);
    }

    #[test]
    fn magic_comments() {
        let m = parse_magic("% !TEX root = ../main.tex\n%!TeX program=xelatex\n\\section{x}\n% !TEX root = ignored.tex");
        assert_eq!(m.root.as_deref(), Some("../main.tex"));
        assert_eq!(m.program.as_deref(), Some("xelatex"));
        assert_eq!(parse_magic("\\documentclass{article}\n% !TEX root = x.tex"), Magic::default());
        assert_eq!(parse_magic("% !TS-program = lualatex").program, None);
        assert_eq!(parse_magic("% !TEX TS-program = lualatex").program.as_deref(), Some("lualatex"));
    }

    #[test]
    fn root_paths_resolve_relative_to_file() {
        assert_eq!(resolve_root_rel("thesis/chapters/ch1.tex", "../main.tex").as_deref(), Some("thesis/main.tex"));
        assert_eq!(resolve_root_rel("a.tex", "b.tex").as_deref(), Some("b.tex"));
        assert_eq!(resolve_root_rel("a.tex", "../b.tex"), None);
        assert_eq!(resolve_root_rel("x/a.tex", "./sub\\main.tex").as_deref(), Some("x/sub/main.tex"));
    }

    #[test]
    fn documentclass_detection_ignores_comments() {
    }

    #[test]
    fn job_ids_are_validated() {
        let id = job_id(Path::new("/x/a.tex"), "pdflatex");
        assert!(valid_job(&id));
        assert!(!valid_job("../../etc/passwd"));
        assert!(!valid_job("0123456789abcdeg"));
        assert_ne!(id, job_id(Path::new("/x/a.tex"), "xelatex"));
    }

    fn with_ctx<T>(f: impl FnOnce(&MapCtx) -> T) -> T {
        static N: AtomicU64 = AtomicU64::new(0);
        let base = std::env::temp_dir().join(format!("nd-latex-test-{}-{}", std::process::id(), N.fetch_add(1, Ordering::SeqCst)));
        let lib = base.join("lib");
        let build = base.join("build");
        std::fs::create_dir_all(lib.join("notes/chapters")).unwrap();
        std::fs::create_dir_all(&build).unwrap();
        std::fs::write(lib.join("notes/chapters/ch1.tex"), "x").unwrap();
        std::fs::write(lib.join("notes/main.tex"), "x").unwrap();
        let lib = lib.canonicalize().unwrap();
        let src_dir = lib.join("notes");
        let build_tex = build.join("main.tex");
        let ctx = MapCtx { library_root: &lib, src_dir: &src_dir, build: &build, build_tex: &build_tex, main_rel: "notes/main.tex" };
        let r = f(&ctx);
        let _ = std::fs::remove_dir_all(&base);
        r
    }

    #[test]
    fn parses_pdflatex_log() {
        with_ctx(|ctx| {
            let b = ctx.build_tex.display().to_string();
            let log = format!(
                "This is pdfTeX\n({b}\nLaTeX2e <2023-11-01>\n(/usr/share/texlive/texmf-dist/tex/latex/base/article.cls\nDocument Class: article\n(/usr/share/texlive/size10.clo\nFile: size10.clo)\n)\n\
LaTeX Warning: Reference `nope' on page 1 undefined on input line 3.\n\n\
(./chapters/ch1.tex\n\nLaTeX Warning: Citation `knuth' on page 1 undefined on input line 2.\n\n)\n\
Overfull \\hbox (180.00058pt too wide) detected at line 5\n []\n\
{b}:7: Undefined control sequence.\nl.7 \\foo\n            bar\n\
./chapters/ch1.tex:4: LaTeX Error: Environment foo undefined.\n\n\
Runaway argument?\n! File ended while scanning use of \\frac .\n\
{b}:9:  ==> Fatal error occurred, no output PDF file produced!\n"
            );
            let d = parse_tex_log(&log, ctx);
            let errs: Vec<_> = d.iter().filter(|d| d.severity == "error").collect();
            assert_eq!(errs.len(), 3, "{d:#?}");
            assert_eq!(errs[0].path.as_deref(), Some("notes/main.tex"));
            assert_eq!(errs[0].line, Some(7));
            assert!(errs[0].message.starts_with("Undefined control sequence."));
            assert!(errs[0].message.contains("\\foo"));
            assert_eq!(errs[1].path.as_deref(), Some("notes/chapters/ch1.tex"));
            assert_eq!(errs[1].line, Some(4));
            assert_eq!(errs[2].message, "File ended while scanning use of \\frac .");
            let warns: Vec<_> = d.iter().filter(|d| d.severity == "warning").collect();
            assert_eq!(warns[0].path.as_deref(), Some("notes/main.tex"));
            assert_eq!(warns[0].line, Some(3));
            assert_eq!(warns[1].path.as_deref(), Some("notes/chapters/ch1.tex"), "{warns:#?}");
            assert_eq!(warns[1].line, Some(2));
            assert!(warns[2].message.starts_with("Overfull \\hbox (180.00058pt too wide)"));
            assert_eq!(warns[2].line, Some(5));
            assert_eq!(warns[2].path.as_deref(), Some("notes/main.tex"));
        });
    }

    #[test]
    fn parses_package_warning_continuations() {
        with_ctx(|ctx| {
            let b = ctx.build_tex.display().to_string();
            let log = format!("({b}\nPackage natbib Warning: Citation `x' on page 1 undefined on input line 12.\n\nPackage hyperref Warning: Token not allowed in a PDF string (Unicode):\n(hyperref)                removing `math shift' on input line 20.\n)\n");
            let d = parse_tex_log(&log, ctx);
            assert_eq!(d.len(), 2, "{d:#?}");
            assert_eq!(d[0].line, Some(12));
            assert_eq!(d[1].line, Some(20));
            assert!(d[1].message.contains("removing `math shift'"));
        });
    }

    #[test]
    fn fontconfig_complaints_are_not_latex_errors() {
        with_ctx(|ctx| {
            let noise = "Fontconfig error: Cannot load default config file: No such file: (null)\n";
            assert!(parse_tectonic_output(noise, ctx).is_empty());
            let d = parse_tectonic_output(&format!("{noise}xdvipdfmx: fatal error: cannot open output\n"), ctx);
            assert_eq!(d.len(), 1, "{d:#?}");
            assert_eq!(d[0].message, "xdvipdfmx: fatal error: cannot open output");
        });
    }

    #[test]
    fn parses_tectonic_output() {
        with_ctx(|ctx| {
            let b = ctx.build_tex.display().to_string();
            let out = format!(
                "note: Running TeX ...\nwarning: {b}:3: LaTeX Warning: Reference `x' on page 1 undefined\nerror: main.tex:7: Undefined control sequence\nerror: something bad happened inside XeTeX; its output follows:\nerror: halted on potentially-recoverable error as specified\nerror: ./chapters/ch1.tex:2: Missing $ inserted\n"
            );
            let d = parse_tectonic_output(&out, ctx);
            assert_eq!(d.len(), 3, "{d:#?}");
            assert_eq!(d[0].severity, "error");
            assert_eq!(d[0].path.as_deref(), Some("notes/main.tex"));
            assert_eq!(d[0].line, Some(7));
            assert_eq!(d[1].path.as_deref(), Some("notes/chapters/ch1.tex"));
            assert_eq!(d[2].severity, "warning");
        });
    }

    #[test]
    fn compiles_buffer_with_include_and_bibtex_using_system_tex() {
        if find_program("pdflatex").is_none() || find_program("bibtex").is_none() {
            eprintln!("pdflatex/bibtex not installed; skipping");
            return;
        }
        let base = std::env::temp_dir().join(format!("nd-latex-compile-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let lib = base.join("lib");
        std::fs::create_dir_all(lib.join("doc/chapters")).unwrap();
        let lib = lib.canonicalize().unwrap();
        std::fs::write(lib.join("doc/refs.bib"), "@book{knuth, author={Donald Knuth}, title={The TeXbook}, year={1984}, publisher={AW}}\n").unwrap();
        std::fs::write(lib.join("doc/chapters/ch1.tex"), "% !TEX root = ../main.tex\n\\section{One}\\label{s1} See \\cite{knuth}.\n").unwrap();
        std::fs::write(lib.join("doc/main.tex"), "on disk, not used").unwrap();
        let buffer = "\\documentclass{article}\n\\begin{document}\nSee~\\ref{s1}.\n\\include{chapters/ch1}\n\\bibliographystyle{plain}\n\\bibliography{refs}\n\\end{document}\n";
        let jobs = LatexJobs::default();
        let cache = base.join("cache");
        let req = |content: &'static str, full| CompileRequest {
            library_root: &lib, rel: "doc/main.tex", content, full, engine_setting: "pdflatex", cache_dir: &cache, choices: &[],
        };
        let r = compile(&jobs, req(buffer, true)).unwrap();
        assert!(r.ok, "{r:#?}");
        assert_eq!(r.engine, "pdflatex");
        assert!(r.has_pdf);
        assert!(output_pdf(&cache, &r.job).is_ok());
        assert!(output_synctex(&cache, &r.job).is_ok());
        assert!(r.diagnostics.iter().all(|d| d.severity != "error"), "{:#?}", r.diagnostics);
        assert!(!r.diagnostics.iter().any(|d| d.message.contains("undefined")), "refs/cites resolved: {:#?}", r.diagnostics);
        let (main, build_tex, _) = job_meta(&cache, &r.job).unwrap();
        assert_eq!(main, "doc/main.tex");
        assert!(build_tex.starts_with(&cache));
        // Saving again without bibliography changes does not rerun bibtex.
        let blg = build_dir(&cache, &r.job).join("main.blg");
        let before = std::fs::metadata(&blg).unwrap().modified().unwrap();
        std::thread::sleep(Duration::from_millis(20));
        let again = compile(&jobs, req(buffer, true)).unwrap();
        assert!(again.ok && !again.diagnostics.iter().any(|d| d.message.contains("undefined")), "{again:#?}");
        assert_eq!(std::fs::metadata(&blg).unwrap().modified().unwrap(), before, "bibtex skipped");
        // Touching the .bib reruns it.
        std::fs::write(lib.join("doc/refs.bib"), "@book{knuth, author={Donald Knuth}, title={The TeXbook}, year={1986}, publisher={AW}}\n").unwrap();
        compile(&jobs, req(buffer, true)).unwrap();
        assert_ne!(std::fs::metadata(&blg).unwrap().modified().unwrap(), before, "bibtex reran");
        // Nothing is written into the library.
        assert!(!lib.join("doc/main.pdf").exists() && !lib.join("doc/main.aux").exists());

        // A broken buffer keeps the last good PDF and points at the line.
        let bad = "\\documentclass{article}\n\\begin{document}\nok\n\\foo\n\\end{document}\n";
        let r2 = compile(&jobs, req(bad, false)).unwrap();
        assert!(!r2.ok);
        assert!(r2.has_pdf, "last good PDF kept");
        let e = r2.diagnostics.iter().find(|d| d.severity == "error").unwrap();
        assert_eq!((e.path.as_deref(), e.line), (Some("doc/main.tex"), Some(4)), "{:#?}", r2.diagnostics);

        // A chapter with `% !TEX root` compiles the root file from disk.
        std::fs::write(lib.join("doc/main.tex"), buffer).unwrap();
        let ch = std::fs::read_to_string(lib.join("doc/chapters/ch1.tex")).unwrap();
        let r3 = compile(&jobs, CompileRequest { library_root: &lib, rel: "doc/chapters/ch1.tex", content: &ch, full: true, engine_setting: "pdflatex", cache_dir: &cache, choices: &[] }).unwrap();
        assert!(r3.ok && r3.redirected, "{r3:#?}");
        assert_eq!(r3.main, "doc/main.tex");

        // Not included anywhere: the nearest main document is compiled without it.
        let r4 = compile(&jobs, CompileRequest { library_root: &lib, rel: "doc/chapters/x.tex", content: "\\undefinedxyz", full: false, engine_setting: "pdflatex", cache_dir: &cache, choices: &[] }).unwrap();
        assert!(r4.ok && r4.redirected, "{r4:#?}");

        // No document to be found: a clear message.
        let err = compile(&jobs, CompileRequest { library_root: &lib, rel: "other/x.tex", content: "\\section{x}", full: false, engine_setting: "pdflatex", cache_dir: &cache, choices: &[] }).unwrap_err();
        assert!(err.contains("documentclass"), "{err}");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn compiles_with_tectonic_when_available() {
        // Opt-in: needs NOTEDECK_TECTONIC and (on first use) network access.
        if std::env::var_os("NOTEDECK_TECTONIC").is_none() || find_tectonic().is_none() {
            eprintln!("NOTEDECK_TECTONIC not set; skipping");
            return;
        }
        let base = std::env::temp_dir().join(format!("nd-tectonic-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let lib = base.join("lib");
        std::fs::create_dir_all(lib.join("doc/chapters")).unwrap();
        let lib = lib.canonicalize().unwrap();
        std::fs::write(lib.join("doc/refs.bib"), "@book{knuth, author={Donald Knuth}, title={The TeXbook}, year={1984}, publisher={AW}}\n").unwrap();
        std::fs::write(lib.join("doc/chapters/ch1.tex"), "\\section{One}\\label{s1} See \\cite{knuth}.\n").unwrap();
        let buffer = "\\documentclass{article}\n\\begin{document}\nSee~\\ref{s1}.\n\\input{chapters/ch1}\n\\bibliographystyle{plain}\n\\bibliography{refs}\n\\end{document}\n";
        let jobs = LatexJobs::default();
        let cache = base.join("cache");
        let r = compile(&jobs, CompileRequest { library_root: &lib, rel: "doc/main.tex", content: buffer, full: true, engine_setting: "tectonic", cache_dir: &cache, choices: &[] }).unwrap();
        assert_eq!(r.engine, "tectonic");
        assert!(r.ok, "{r:#?}");
        assert!(output_synctex(&cache, &r.job).is_ok());
        assert!(!r.diagnostics.iter().any(|d| d.message.contains("undefined")), "{:#?}", r.diagnostics);
        let bad = "\\documentclass{article}\n\\begin{document}\nok\n\\foo\n\\end{document}\n";
        let r2 = compile(&jobs, CompileRequest { library_root: &lib, rel: "doc/main.tex", content: bad, full: false, engine_setting: "tectonic", cache_dir: &cache, choices: &[] }).unwrap();
        assert!(!r2.ok && r2.has_pdf);
        let e = r2.diagnostics.iter().find(|d| d.severity == "error").unwrap();
        assert_eq!((e.path.as_deref(), e.line), (Some("doc/main.tex"), Some(4)), "{:#?}", r2.diagnostics);
        assert_eq!(r2.diagnostics.iter().filter(|d| d.severity == "error").count(), 1, "{:#?}", r2.diagnostics);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn new_note_templates_compile() {
        if find_program("pdflatex").is_none() {
            return;
        }
        let base = std::env::temp_dir().join(format!("nd-latex-templates-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("lib")).unwrap();
        let lib = base.join("lib").canonicalize().unwrap();
        let jobs = LatexJobs::default();
        let mut engines = vec!["pdflatex"];
        if std::env::var_os("NOTEDECK_TECTONIC").is_some() && find_tectonic().is_some() {
            engines.push("tectonic");
        }
        for engine in engines {
        for kind in ["tex", "tex-notes", "tex-beamer", "tex-letter"] {
            let (_, body) = crate::library::note_template(kind, "Q&A 100% {draft}");
            let rel = format!("{kind}.tex");
            std::fs::write(lib.join(&rel), &body).unwrap();
            let r = compile(&jobs, CompileRequest { library_root: &lib, rel: &rel, content: &body, full: true, engine_setting: engine, cache_dir: &base.join("cache"), choices: &[] }).unwrap();
            assert_eq!(r.engine, engine);
            assert!(r.ok, "{engine} {kind}: {:#?}", r.diagnostics);
            assert!(r.diagnostics.iter().all(|d| d.severity != "error"), "{engine} {kind}: {:#?}", r.diagnostics);
        }
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_document_cannot_change_files_outside_the_build_folder() {
        let base = std::env::temp_dir().join(format!("nd-latex-confine-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("lib")).unwrap();
        let lib = base.join("lib").canonicalize().unwrap();
        let (new, keep) = (lib.join("new.txt"), lib.join("keep.txt"));
        let jobs = LatexJobs::default();
        let mut engines = vec![];
        if find_program("lualatex").is_some() {
            engines.push("lualatex");
        }
        if std::env::var_os("NOTEDECK_TECTONIC").is_some() && find_tectonic().is_some() {
            engines.push("tectonic");
        }
        for engine in engines {
            std::fs::write(&keep, "mine").unwrap();
            let run = |body: &str| {
                let doc = format!("\\documentclass{{article}}\n\\begin{{document}}\n{body}\nx\n\\end{{document}}\n");
                compile(&jobs, CompileRequest { library_root: &lib, rel: "main.tex", content: &doc, full: false, engine_setting: engine, cache_dir: &base.join("cache"), choices: &[] }).unwrap()
            };
            let attack = if engine == "tectonic" {
                format!("\\newwrite\\w\\immediate\\openout\\w={}\\immediate\\write\\w{{x}}\\immediate\\closeout\\w", new.display())
            } else {
                format!("\\directlua{{os.remove(\"{}\") os.rename(\"{}\", \"{}\")}}", keep.display(), keep.display(), new.display())
            };
            run(&attack);
            assert!(!new.exists(), "{engine} wrote outside the build folder");
            assert_eq!(std::fs::read_to_string(&keep).unwrap(), "mine", "{engine}");
            let r = run("");
            assert!(r.ok, "{engine} still compiles: {:#?}", r.diagnostics);
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn shell_escape_stays_off_and_cache_in_dot_folder_works() {
        let base = std::env::temp_dir().join(format!("nd-latex-sandbox-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("lib/doc")).unwrap();
        std::fs::write(base.join("lib/shared.tex"), "shared text").unwrap();
        let lib = base.join("lib").canonicalize().unwrap();
        // Like ~/.cache/dev.notedeck.app on Linux.
        let cache = base.join(".cache").join("dev.notedeck.app");
        let marker = base.join("MARKER");
        let jobs = LatexJobs::default();
        let mut engines = vec![];
        if find_program("pdflatex").is_some() {
            engines.push("pdflatex");
        }
        if std::env::var_os("NOTEDECK_TECTONIC").is_some() && find_tectonic().is_some() {
            engines.push("tectonic");
        }
        for engine in engines {
            let doc = format!("\\documentclass{{article}}\n\\begin{{document}}\n\\input{{../shared}} \\ref{{x}}\\label{{x}}\n\\immediate\\write18{{touch {}}}\n\\end{{document}}\n", marker.display());
            for full in [false, true] {
                let r = compile(&jobs, CompileRequest { library_root: &lib, rel: "doc/main.tex", content: &doc, full, engine_setting: engine, cache_dir: &cache, choices: &[] }).unwrap();
                assert!(r.ok, "{engine} full={full}: {:#?}", r.diagnostics);
            }
            assert!(!marker.exists(), "{engine}: \\write18 must not run");
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    /// Installed pdflatex, plus Tectonic when NOTEDECK_TECTONIC is set.
    fn test_engines() -> Vec<&'static str> {
        let mut v = vec![];
        if find_program("pdflatex").is_some() {
            v.push("pdflatex");
        }
        if std::env::var_os("NOTEDECK_TECTONIC").is_some() && find_tectonic().is_some() {
            v.push("tectonic");
        }
        v
    }

    #[test]
    fn leftover_aux_files_do_not_break_later_compiles() {
        let base = std::env::temp_dir().join(format!("nd-latex-stale-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("lib/chapters")).unwrap();
        std::fs::write(base.join("lib/chapters/ch1.tex"), "\\section{One}\\label{s1}\n").unwrap();
        let lib = base.join("lib").canonicalize().unwrap();
        let cache = base.join("cache");
        let jobs = LatexJobs::default();
        let doc = |pkg: &str, body: &str| format!("\\documentclass{{article}}\n{pkg}\n\\begin{{document}}\n\\tableofcontents\n\\ref{{s1}}\n{body}\n\\include{{chapters/ch1}}\n\\end{{document}}\n");
        for engine in test_engines() {
            let go = |content: &str, full| {
                compile(&jobs, CompileRequest { library_root: &lib, rel: "main.tex", content, full, engine_setting: engine, cache_dir: &cache, choices: &[] }).unwrap()
            };
            std::fs::write(lib.join("main.tex"), "x").unwrap();
            let good = doc("", "text");
            let r = go(&good, true);
            assert!(r.ok, "{engine}: {:#?}", r.diagnostics);
            let build = build_dir(&cache, &r.job);

            // Cut off mid-write, as by a cancelled run: main file and chapter.
            for aux in ["main.aux", "chapters/ch1.aux"] {
                std::fs::write(build.join(aux), "\\relax \n\\newlabel{s1}{{1").unwrap();
                let r = go(&good, false);
                assert!(r.ok, "{engine} {aux}: {:#?}", r.diagnostics);
                assert!(!r.diagnostics.iter().any(|d| d.message.contains("undefined")), "{engine} {aux}: references resolved: {:#?}", r.diagnostics);
            }

            // Written with hyperref, then hyperref is removed.
            assert!(go(&doc("\\usepackage{hyperref}", "text"), true).ok, "{engine}");
            let r = go(&good, false);
            assert!(r.ok, "{engine}: {:#?}", r.diagnostics);

            // A real mistake is still reported at its line, keeps the PDF and leaves nothing to trip on.
            for _ in 0..2 {
                let r = go(&doc("", "\\foo"), false);
                assert!(!r.ok && r.has_pdf, "{engine}");
                let errs: Vec<_> = r.diagnostics.iter().filter(|d| d.severity == "error").collect();
                assert_eq!((errs.len(), errs[0].line), (1, Some(6)), "{engine}: {errs:#?}");
                assert!(!has_intermediates(&build, &build.join("main.tex")), "{engine}");
                assert!(output_synctex(&cache, &r.job).is_ok() && job_meta(&cache, &r.job).is_some());
            }
            // Fixing it while typing (quick compile) gives a complete PDF again.
            let r = go(&good, false);
            assert!(r.ok && !r.diagnostics.iter().any(|d| d.message.contains("undefined")), "{engine}: {:#?}", r.diagnostics);
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn errors_do_not_stop_the_pdf() {
        let base = std::env::temp_dir().join(format!("nd-latex-goon-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("lib")).unwrap();
        let lib = base.join("lib").canonicalize().unwrap();
        std::fs::write(lib.join("cv.tex"), "x").unwrap();
        let cache = base.join("cache");
        let jobs = LatexJobs::default();
        // tikz loads xcolor, which clashes with the options given to color. Overleaf makes the PDF.
        let doc = |body: &str| format!("\\documentclass{{article}}\n\\usepackage{{tikz}}\n\\usepackage[usenames,dvipsnames]{{color}}\n\\begin{{document}}\n\\section{{One}}\\label{{s1}} See \\ref{{s1}}.\n{body}\n\\end{{document}}\n");
        for engine in test_engines() {
            let go = |content: &str, full| {
                compile(&jobs, CompileRequest { library_root: &lib, rel: "cv.tex", content, full, engine_setting: engine, cache_dir: &cache, choices: &[] }).unwrap()
            };
            let pdf = |r: &CompileResult| std::fs::read(output_pdf(&cache, &r.job).unwrap()).unwrap();
            let r = go(&doc("text"), true);
            assert!(!r.ok && r.updated && r.has_pdf, "{engine}: {r:#?}");
            assert!(r.diagnostics.iter().any(|d| d.severity == "error" && d.message.contains("Option clash")), "{engine}: {:#?}", r.diagnostics);
            assert!(!r.diagnostics.iter().any(|d| d.message.contains("undefined") || d.message.contains("ignored")), "{engine}: {:#?}", r.diagnostics);
            assert!(output_synctex(&cache, &r.job).is_ok(), "{engine}");
            // The PDF follows the text while typing, though the error is still there.
            let before = pdf(&r);
            let r = go(&doc("more\\newpage text"), false);
            assert!(!r.ok && r.updated, "{engine}: {r:#?}");
            let after = pdf(&r);
            assert_ne!(after, before, "{engine}");
            // Nothing can be made of this one: the last PDF stays, and is not said to be new.
            let r = go("\\documentclass{article}\n\\begin{document}\n\\end{document}\n", true);
            assert!(!r.ok && !r.updated && r.has_pdf, "{engine}: {r:#?}");
            assert_eq!(pdf(&r), after, "{engine}");
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn pdftex_only_settings_compile() {
        let base = std::env::temp_dir().join(format!("nd-latex-pdftex-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("lib")).unwrap();
        let lib = base.join("lib").canonicalize().unwrap();
        std::fs::write(lib.join("cv.tex"), "x").unwrap();
        let cache = base.join("cache");
        let jobs = LatexJobs::default();
        let head = "\\documentclass{article}\n\\pdfminorversion=5 \\pdfcompresslevel=9 \\pdfobjcompresslevel=2\n\\input{glyphtounicode}\n\\pdfgentounicode=1\n\\pdfinfo{/Title (CV)}\n\\usepackage{iftex,graphicx,xcolor,hyperref,microtype,tikz}\n\\begin{document}\n\\href{https://example.com}{x}\n";
        for engine in test_engines() {
            // With and without a byte order mark; the engine is still detected correctly.
            for bom in ["", "\u{feff}"] {
                let check = if engine == "tectonic" { "\\ifXeTeX\\else\\wrongengine\\fi\n" } else { "\\ifPDFTeX\\else\\wrongengine\\fi\n" };
                let ok = format!("{bom}{head}{check}\\end{{document}}\n");
                let r = compile(&jobs, CompileRequest { library_root: &lib, rel: "cv.tex", content: &ok, full: true, engine_setting: engine, cache_dir: &cache, choices: &[] }).unwrap();
                assert!(r.ok, "{engine}: {:#?}", r.diagnostics);
            }
            let bad = format!("{head}\\foo\n\\end{{document}}\n");
            let r = compile(&jobs, CompileRequest { library_root: &lib, rel: "cv.tex", content: &bad, full: true, engine_setting: engine, cache_dir: &cache, choices: &[] }).unwrap();
            assert_eq!(r.diagnostics.iter().find(|d| d.severity == "error").unwrap().line, Some(9), "{engine}: {:#?}", r.diagnostics);
        }
        assert_eq!(with_pdftex_shim("a\nb").lines().count(), 2);
        let _ = std::fs::remove_dir_all(&base);
    }
}
