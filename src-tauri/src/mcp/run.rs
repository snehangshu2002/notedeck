//! Tools that run programs on what a client wrote. They reach files outside the libraries, so
//! they have a switch of their own (`Config::mcp_run_code`).

use std::time::Duration;

use serde::Deserialize;
use serde_json::{json, Value};

use super::content::{load, show_cells};
use super::files::{check_new, create, part_of, read_for_change, replace};
use super::{args, e, Ctx, Level, Reply, R};
use crate::nbrun::{self, RunRequest};
use crate::state::Loc;
use crate::{commands, fsutil, latex, notebook};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RunNotebook {
    library: Option<Value>,
    path: String,
    version: String,
    cells: Option<Vec<usize>>,
    timeout_seconds: Option<u64>,
}

pub fn run_notebook(ctx: &Ctx, v: Value) -> R<Reply> {
    let a: RunNotebook = args(v)?;
    let at = ctx.existing(&a.library, &a.path, Level::Write)?;
    let mut nb = load(&at, read_for_change(ctx, &at, &a.version)?)?;
    let abs = at.loc.local_file(&at.rel)?;
    let request = RunRequest {
        notebook_abs: &abs,
        library_root: &at.loc.work_root(),
        cache_dir: &ctx.state.cache_dir,
        cells: a.cells,
        timeout: Duration::from_secs(a.timeout_seconds.unwrap_or(120).clamp(1, 600)),
    };
    let done = ctx.unlocked(|| tauri::async_runtime::block_on(nbrun::run(&ctx.kernels, &mut nb, request)))?;
    let (shown, _) = part_of(&show_cells(&nb, Some(&done.ran)), 1, usize::MAX);
    let mut facts = json!({ "library": at.root, "path": at.rel, "kernel": done.kernel, "ran": done.ran, "stopped": done.stopped });
    // The cells have run whatever happens now, so their output is shown even if it can't be saved.
    match replace(ctx, &at, notebook::to_text(&nb)?.as_bytes(), &a.version) {
        Ok(_) => facts["version"] = fsutil::version(&at.loc.read(&at.rel)?).into(),
        Err(err) => facts["not_saved"] = super::plain_error(err).into(),
    }
    Ok(Reply::text(&facts, shown))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CompileLatex {
    library: Option<Value>,
    path: String,
    pdf_path: Option<String>,
}

pub fn compile_latex(ctx: &Ctx, v: Value) -> R<Reply> {
    let a: CompileLatex = args(v)?;
    let at = ctx.existing(&a.library, &a.path, Level::Read)?;
    if at.kind() != "latex" {
        return Err("This is not a LaTeX file (.tex).".into());
    }
    let pdf = match &a.pdf_path {
        None => None,
        Some(p) => {
            let pdf = ctx.at_root(at.root, p, Level::Write)?;
            check_new(&pdf)?;
            if pdf.ext() != "pdf" {
                return Err("pdf_path has to end in .pdf.".into());
            }
            if pdf.exists()? {
                return Err(format!("\u{201c}{}\u{201d} already exists. Choose another name, or delete it first.", pdf.rel));
            }
            Some(pdf)
        }
    };
    let text = fsutil::utf8(at.loc.read(&at.rel)?)?;
    let choices = commands::latex_choices(ctx.state, at.root);
    if let Loc::Remote(lib) = &at.loc {
        commands::stage_latex_project(lib, &ctx.jobs, &at.rel, Some(&text), &choices, true)?;
    }
    let library_root = at.loc.work_root().canonicalize().map_err(e)?;
    let request = latex::CompileRequest {
        library_root: &library_root,
        rel: &at.rel,
        content: &text,
        full: true,
        engine_setting: &ctx.config.latex_engine,
        cache_dir: &ctx.state.cache_dir,
        choices: &choices,
    };
    let done = latex::compile(&ctx.jobs, request)?;
    let problems: Vec<Value> = done
        .diagnostics
        .iter()
        .take(50)
        .map(|d| json!({ "severity": d.severity, "file": d.file, "line": d.line, "message": d.message }))
        .collect();
    let mut answer = json!({ "library": at.root, "path": at.rel, "compiled": done.ok, "problems": problems });
    if let (Some(pdf), true) = (pdf, done.ok) {
        let bytes = std::fs::read(latex::output_pdf(&ctx.state.cache_dir, &done.job)?).map_err(e)?;
        create(ctx, &pdf, &bytes)?;
        answer["pdf"] = pdf.rel.into();
    }
    Ok(Reply::json(&answer))
}
