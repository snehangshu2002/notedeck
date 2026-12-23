//! Runs notebook cells from start to end without a window: a fresh kernel, one cell after the
//! other, and the outputs stored in the notebook the way the notebook viewer stores them.

use std::path::Path;
use std::time::Duration;

use notedeck_types::NbEvent;
use serde_json::{json, Value};
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver};
use tokio::time::{timeout_at, Instant};

use crate::kernel::{kernel_choices, KernelManager};
use crate::notebook::value_to_multiline;

/// Most output kept of one cell, in bytes: an endless `print` must not fill the memory.
const MAX_CELL_OUTPUT: usize = 5 * 1024 * 1024;
/// An error is kept even after the output was cut, but not at any size.
const MAX_ERROR: usize = 256 * 1024;
const CUT_NOTE: &str = "\n[The rest of this cell's output was left out: it is too long]\n";
/// How often a silent kernel is checked for having died.
const ALIVE_CHECK: Duration = Duration::from_millis(250);
/// How long an interrupted cell gets to report its `KeyboardInterrupt`.
const INTERRUPT_GRACE: Duration = Duration::from_secs(2);

pub struct RunRequest<'a> {
    pub notebook_abs: &'a Path,
    pub library_root: &'a Path,
    pub cache_dir: &'a Path,
    /// 0-based indexes of the cells to run, in order; None: all code cells.
    pub cells: Option<Vec<usize>>,
    /// For the whole run, starting the kernel included.
    pub timeout: Duration,
}

#[derive(Debug)]
pub struct RunOutcome {
    /// Indexes of the cells that were run (the failing one included).
    pub ran: Vec<usize>,
    /// Kernel's name.
    pub kernel: String,
    /// Why it stopped early: an error in a cell, the time limit, or a dead kernel.
    pub stopped: Option<String>,
}

/// Ends the kernel however the run ends, also when its future is dropped halfway.
struct KernelGuard<'a> {
    kernels: &'a KernelManager,
    id: String,
}

impl Drop for KernelGuard<'_> {
    fn drop(&mut self) {
        self.kernels.kill(&self.id);
    }
}

/// Runs cells of `notebook` (nbformat v4.5 JSON as `notebook::load_str` returns it) in a fresh
/// kernel and stores outputs and execution counts in it. The kernel is always ended.
pub async fn run(kernels: &KernelManager, notebook: &mut Value, req: RunRequest<'_>) -> Result<RunOutcome, String> {
    let deadline = deadline_after(req.timeout);
    let cells = cells_to_run(notebook, req.cells)?;

    // Set once the choice is known, to name the kernel if time runs out while it starts.
    let mut label = String::new();
    let (tx, rx) = unbounded_channel();
    let start = async {
        let choices = kernel_choices(req.notebook_abs, req.library_root, req.cache_dir).await;
        let choice = choices.iter().find(|c| c.is_default).or_else(|| choices.first()).ok_or(
            "No Jupyter kernel was found to run this notebook. Open a notebook in NoteDeck: \
             it offers to set up a Python environment.",
        )?;
        label = choice.label.clone();
        let on_event = move |ev| {
            let _ = tx.send(ev);
        };
        kernels.start(on_event, &choice.id, req.notebook_abs, req.library_root, req.cache_dir).await
    };
    let started = match timeout_at(deadline, start).await {
        Ok(started) => started?,
        Err(_) => {
            let stopped = Some("The time limit was reached before the kernel had started".into());
            return Ok(RunOutcome { ran: vec![], kernel: label, stopped });
        }
    };
    let (ran, stopped) = run_cells(kernels, started.kernel_id, rx, notebook, &cells, deadline).await;
    Ok(RunOutcome { ran, kernel: started.label, stopped })
}

fn deadline_after(timeout: Duration) -> Instant {
    let now = Instant::now();
    now.checked_add(timeout).unwrap_or(now + Duration::from_secs(365 * 24 * 3600))
}

/// The cells asked for, checked: nothing may start when one of them can't be run.
fn cells_to_run(notebook: &Value, wanted: Option<Vec<usize>>) -> Result<Vec<usize>, String> {
    let cells = notebook.get("cells").and_then(Value::as_array).ok_or("The notebook has no list of cells")?;
    let is_code = |c: &Value| c.get("cell_type").and_then(Value::as_str) == Some("code");
    let list = match wanted {
        None => (0..cells.len()).filter(|&i| is_code(&cells[i])).collect(),
        Some(list) => {
            for &i in &list {
                let cell = cells
                    .get(i)
                    .ok_or_else(|| format!("There is no cell {i}: the notebook has {} cells, counted from 0", cells.len()))?;
                if !is_code(cell) {
                    return Err(format!("Cell {i} is not a code cell"));
                }
            }
            list
        }
    };
    if list.is_empty() {
        return Err("There are no code cells to run".into());
    }
    Ok(list)
}

/// Runs the (checked) cells in a started kernel and ends it. Returns the cells that were run and
/// why it stopped early.
async fn run_cells(
    kernels: &KernelManager,
    kernel_id: String,
    mut events: UnboundedReceiver<NbEvent>,
    notebook: &mut Value,
    list: &[usize],
    deadline: Instant,
) -> (Vec<usize>, Option<String>) {
    let guard = KernelGuard { kernels, id: kernel_id };
    let mut ran = Vec::new();
    let mut asked = Vec::new();
    let mut stopped = None;
    if let Some(cells) = notebook.get_mut("cells").and_then(Value::as_array_mut) {
        for &index in list {
            if Instant::now() >= deadline {
                stopped = Some(format!("The time limit was reached before cell {index}"));
                break;
            }
            ran.push(index);
            stopped = run_cell(kernels, &guard.id, &mut events, &mut asked, cells, index, deadline).await;
            if stopped.is_some() {
                break;
            }
        }
        drop_transient(cells);
    }
    // The polite way first, so that the kernel can clean up; the guard is for all other ways out.
    let _ = kernels.shutdown(&guard.id).await;
    (ran, stopped)
}

/// Runs one cell. Returns why the run can't go on after it, if so. `asked` holds the ids of the
/// requests made so far.
async fn run_cell(
    kernels: &KernelManager,
    kernel_id: &str,
    events: &mut UnboundedReceiver<NbEvent>,
    asked: &mut Vec<String>,
    cells: &mut [Value],
    index: usize,
    deadline: Instant,
) -> Option<String> {
    let code = value_to_multiline(&cells[index]["source"]);
    // Jupyter goes on after an error in a cell with this tag.
    let may_fail = cells[index]
        .pointer("/metadata/tags")
        .and_then(Value::as_array)
        .is_some_and(|tags| tags.iter().any(|t| t == "raises-exception"));
    cells[index]["outputs"] = json!([]);
    cells[index]["execution_count"] = Value::Null;

    let mut collected = Collected::new(MAX_CELL_OUTPUT);
    let msg_id = match timeout_at(deadline, kernels.execute(kernel_id, code)).await {
        Ok(Ok(id)) => id,
        Ok(Err(e)) => return Some(format!("Cell {index} could not be run: {e}")),
        Err(_) => return Some(format!("The time limit was reached in cell {index}")),
    };

    asked.push(msg_id.clone());

    let mut failed = None;
    let mut interrupted = false;
    let mut until = deadline;
    loop {
        // Checked here as well: a cell that never stops printing always has an event ready.
        let now = Instant::now();
        if now >= until {
            if !interrupted {
                interrupted = true;
                until = now + INTERRUPT_GRACE;
                // Not possible for every kernel (Windows): it is ended below anyway.
                if let Ok(Ok(())) = timeout_at(until, kernels.interrupt(kernel_id)).await {
                    continue;
                }
            }
            return Some(format!("The time limit was reached in cell {index}"));
        }
        let ev = match timeout_at(until.min(now + ALIVE_CHECK), events.recv()).await {
            Ok(Some(ev)) => ev,
            // Some kernels end when they are interrupted: the time limit is still what stopped the cell.
            Ok(None) if interrupted => return Some(format!("The time limit was reached in cell {index}")),
            Err(_) if interrupted && !kernels.is_alive(kernel_id) => {
                return Some(format!("The time limit was reached in cell {index}"));
            }
            Ok(None) => {
                // Mostly the process ending, which takes a moment to show.
                tokio::time::sleep(ALIVE_CHECK).await;
                if kernels.is_alive(kernel_id) {
                    return Some(format!("The connection to the kernel was lost in cell {index}"));
                }
                return Some(format!("The kernel died in cell {index}"));
            }
            Err(_) if kernels.is_alive(kernel_id) => continue,
            Err(_) => return Some(format!("The kernel died in cell {index}")),
        };
        // What the kernel itself says while it starts (warnings of its debugger, say) is no output of
        // a cell. What an earlier cell still prints goes to this one, as in the viewer.
        if !asked.contains(&ev.parent_msg_id) {
            continue;
        }
        apply_event(cells, index, &mut collected, &ev);
        if ev.parent_msg_id != msg_id {
            continue;
        }
        if ev.kind == "error" && !may_fail {
            let text = |key: &str| ev.data.get(key).and_then(Value::as_str).unwrap_or_default();
            failed = Some(format!("Cell {index} failed with {}: {}", text("ename"), prefix(text("evalue"), 500)));
        }
        if ev.kind == "status" && ev.data["execution_state"] == "idle" {
            if interrupted {
                return Some(format!("The time limit was reached in cell {index}"));
            }
            return failed;
        }
    }
}

// ------------------------------------------------------------------ events to outputs

/// What is known about the outputs of the running cell besides the outputs themselves.
struct Collected {
    size: usize,
    limit: usize,
    /// The limit was reached; the note about it is in the outputs.
    cut: bool,
    /// `clear_output(wait=True)`: the old outputs go when the next one comes.
    clear_on_next: bool,
}

impl Collected {
    fn new(limit: usize) -> Self {
        Self { size: 0, limit, cut: false, clear_on_next: false }
    }

    fn clear(&mut self, outputs: &mut Vec<Value>) {
        outputs.clear();
        *self = Self::new(self.limit);
    }

    fn stream(&mut self, outputs: &mut Vec<Value>, name: &str, text: &str) {
        if self.cut {
            return;
        }
        let kept = prefix(text, self.limit.saturating_sub(self.size));
        self.size += kept.len();
        append_stream(outputs, name, kept);
        if kept.len() < text.len() {
            self.cut = true;
            append_stream(outputs, name, CUT_NOTE);
        }
    }

    fn rich(&mut self, outputs: &mut Vec<Value>, output: Value) {
        if self.cut {
            return;
        }
        let size = json_len(&output);
        if self.size + size > self.limit {
            self.cut = true;
            append_stream(outputs, "stderr", CUT_NOTE);
            return;
        }
        self.size += size;
        outputs.push(output);
    }
}

/// Stores what one kernel event says in `cells`, where cell `index` is the one running. Follows
/// `handle_nb_event` in the notebook viewer, so that both leave the same file behind.
fn apply_event(cells: &mut [Value], index: usize, state: &mut Collected, ev: &NbEvent) {
    let field = |key: &str| ev.data.get(key).cloned().unwrap_or_else(|| json!({}));
    if ev.kind == "update_display_data" {
        if let Some(id) = display_id(&ev.data) {
            update_display(cells, index, state, id, &field("data"), &field("metadata"));
        }
        return;
    }
    if matches!(ev.kind.as_str(), "execute_input" | "execute_result") {
        if let Some(n) = ev.data.get("execution_count").and_then(Value::as_u64) {
            cells[index]["execution_count"] = json!(n);
        }
    }
    let count = cells[index]["execution_count"].clone();
    let Some(outputs) = cells[index].get_mut("outputs").and_then(Value::as_array_mut) else { return };
    if ev.kind == "clear_output" {
        if ev.data.get("wait").and_then(Value::as_bool) == Some(true) {
            state.clear_on_next = true;
        } else {
            state.clear(outputs);
        }
        return;
    }
    if !matches!(ev.kind.as_str(), "stream" | "display_data" | "execute_result" | "error") {
        return;
    }
    if state.clear_on_next {
        state.clear(outputs);
    }
    match ev.kind.as_str() {
        "stream" => {
            let name = ev.data.get("name").and_then(Value::as_str).unwrap_or("stdout");
            let text = ev.data.get("text").map(value_to_multiline).unwrap_or_default();
            state.stream(outputs, name, &text);
        }
        "display_data" => {
            let mut output = json!({
                "output_type": "display_data",
                "data": field("data"),
                "metadata": field("metadata"),
            });
            // Kept until the end of the run, to find the output again for an update.
            if let Some(id) = display_id(&ev.data) {
                output["transient"] = json!({ "display_id": id });
            }
            state.rich(outputs, output);
        }
        "execute_result" => state.rich(
            outputs,
            json!({
                "output_type": "execute_result",
                "execution_count": count,
                "data": field("data"),
                "metadata": field("metadata"),
            }),
        ),
        _ => outputs.push(error_output(&ev.data)),
    }
}

fn update_display(cells: &mut [Value], index: usize, state: &mut Collected, id: &str, data: &Value, metadata: &Value) {
    let new_size = json_len(data) + json_len(metadata);
    if new_size > state.limit {
        return;
    }
    for (i, cell) in cells.iter_mut().enumerate() {
        let Some(outputs) = cell.get_mut("outputs").and_then(Value::as_array_mut) else { continue };
        for output in outputs.iter_mut().filter(|o| display_id(o) == Some(id)) {
            if i == index {
                let others = state.size.saturating_sub(json_len(&output["data"]) + json_len(&output["metadata"]));
                if others + new_size > state.limit {
                    continue;
                }
                state.size = others + new_size;
            }
            output["data"] = data.clone();
            output["metadata"] = metadata.clone();
        }
    }
}

fn error_output(data: &Value) -> Value {
    let ename = data.get("ename").and_then(Value::as_str).unwrap_or("Error");
    let evalue = data.get("evalue").and_then(Value::as_str).unwrap_or("");
    let traceback = data.get("traceback").cloned().unwrap_or_else(|| json!([]));
    let output = json!({ "output_type": "error", "ename": ename, "evalue": evalue, "traceback": traceback });
    if json_len(&output) <= MAX_ERROR {
        return output;
    }
    let (ename, evalue) = (prefix(ename, 1000), prefix(evalue, 10_000));
    json!({
        "output_type": "error",
        "ename": ename,
        "evalue": evalue,
        "traceback": [format!("{ename}: {evalue}"), CUT_NOTE.trim()],
    })
}

/// Text of the same stream in a row is one output.
fn append_stream(outputs: &mut Vec<Value>, name: &str, text: &str) {
    if let Some(last) = outputs.last_mut() {
        if last["output_type"] == "stream" && last["name"] == name {
            if let Some(Value::String(all)) = last.get_mut("text") {
                all.push_str(text);
                return;
            }
        }
    }
    outputs.push(json!({ "output_type": "stream", "name": name, "text": text }));
}

fn display_id(v: &Value) -> Option<&str> {
    v.pointer("/transient/display_id").and_then(Value::as_str)
}

/// `transient` belongs to the messages, not to the file format (saving drops it as well).
fn drop_transient(cells: &mut [Value]) {
    for cell in cells {
        for output in cell.get_mut("outputs").and_then(Value::as_array_mut).into_iter().flatten() {
            if let Some(o) = output.as_object_mut() {
                o.remove("transient");
            }
        }
    }
}

fn json_len(v: &Value) -> usize {
    serde_json::to_string(v).map_or(0, |s| s.len())
}

/// The first `max` bytes at most, without splitting a character.
fn prefix(text: &str, max: usize) -> &str {
    if text.len() <= max {
        return text;
    }
    let end = (0..=max).rev().find(|&i| text.is_char_boundary(i)).unwrap_or(0);
    &text[..end]
}

#[cfg(test)]
mod tests {
    use super::*;
    use jupyter_protocol::{ConnectionInfo, ErrorOutput, JupyterMessageContent, StreamContent};
    use jupyter_zmq_client::{CannedResponse, TestKernel, TestKernelConfig};
    use std::io::Read;
    use std::process::{Child, ChildStdout, Command, Stdio};

    fn event(kind: &str, data: Value) -> NbEvent {
        NbEvent { kernel: "k".into(), parent_msg_id: "m".into(), kind: kind.into(), data }
    }

    fn code(source: &str) -> Value {
        json!({ "cell_type": "code", "id": format!("c{}", source.len()), "metadata": {}, "source": source,
                "outputs": [{ "output_type": "stream", "name": "stdout", "text": "old" }], "execution_count": 9 })
    }

    fn notebook(cells: Vec<Value>) -> Value {
        json!({ "nbformat": 4, "nbformat_minor": 5, "metadata": {}, "cells": cells })
    }

    /// The running cell (the second of two) after these events, with a limit on its output.
    fn collect(limit: usize, events: &[(&str, Value)]) -> Vec<Value> {
        let mut cells = vec![code("a"), code("bb")];
        cells[0]["outputs"] = json!([{ "output_type": "display_data", "data": {}, "metadata": {}, "transient": { "display_id": "first" } }]);
        cells[1]["outputs"] = json!([]);
        cells[1]["execution_count"] = Value::Null;
        let mut state = Collected::new(limit);
        for (kind, data) in events {
            apply_event(&mut cells, 1, &mut state, &event(kind, data.clone()));
        }
        cells
    }

    fn out(text: &str) -> (&'static str, Value) {
        ("stream", json!({ "name": "stdout", "text": text }))
    }

    fn display(text: &str, id: &str) -> (&'static str, Value) {
        ("display_data", json!({ "data": { "text/plain": text }, "metadata": {}, "transient": { "display_id": id } }))
    }

    #[test]
    fn streams_are_merged_while_the_name_stays() {
        let err = ("stream", json!({ "name": "stderr", "text": "e" }));
        let cells = collect(1000, &[out("a\n"), out("b"), err, out("c")]);
        assert_eq!(
            cells[1]["outputs"],
            json!([
                { "output_type": "stream", "name": "stdout", "text": "a\nb" },
                { "output_type": "stream", "name": "stderr", "text": "e" },
                { "output_type": "stream", "name": "stdout", "text": "c" },
            ])
        );
    }

    #[test]
    fn results_errors_and_counts() {
        let cells = collect(
            1000,
            &[
                ("status", json!({ "execution_state": "busy" })),
                ("execute_input", json!({ "code": "x", "execution_count": 4 })),
                ("execute_result", json!({ "execution_count": 4, "data": { "text/plain": "2" }, "metadata": {}, "transient": {} })),
                ("error", json!({ "ename": "E", "evalue": "v", "traceback": ["t"] })),
            ],
        );
        assert_eq!(cells[1]["execution_count"], 4);
        assert_eq!(
            cells[1]["outputs"],
            json!([
                { "output_type": "execute_result", "execution_count": 4, "data": { "text/plain": "2" }, "metadata": {} },
                { "output_type": "error", "ename": "E", "evalue": "v", "traceback": ["t"] },
            ])
        );
    }

    #[test]
    fn clear_output_now_or_with_the_next_output() {
        let clear = |wait: bool| ("clear_output", json!({ "wait": wait }));
        assert_eq!(collect(1000, &[out("a"), clear(false)])[1]["outputs"], json!([]));
        let waiting = [out("a"), clear(true)];
        assert_eq!(collect(1000, &waiting)[1]["outputs"][0]["text"], "a", "nothing came to replace it");
        let cells = collect(1000, &[out("a"), clear(true), out("b"), out("c")]);
        assert_eq!(cells[1]["outputs"], json!([{ "output_type": "stream", "name": "stdout", "text": "bc" }]));
        // A cleared cell has all its room again.
        let cells = collect(3, &[out("aaaa"), clear(false), out("bbb")]);
        assert_eq!(cells[1]["outputs"][0]["text"], "bbb");
    }

    #[test]
    fn displays_are_updated_in_every_cell() {
        let update = |id: &str| {
            ("update_display_data", json!({ "data": { "text/plain": "new" }, "metadata": { "m": 1 }, "transient": { "display_id": id } }))
        };
        let mut cells = collect(1000, &[display("x", "a"), display("y", "b"), update("b"), update("first"), update("none")]);
        assert_eq!(cells[1]["outputs"][0]["data"]["text/plain"], "x");
        assert_eq!(cells[1]["outputs"][1]["data"]["text/plain"], "new");
        assert_eq!(cells[1]["outputs"][1]["metadata"]["m"], 1);
        assert_eq!(cells[0]["outputs"][0]["data"]["text/plain"], "new");
        drop_transient(&mut cells);
        assert!(!serde_json::to_string(&cells).unwrap().contains("transient"));
        // An update can't get around the limit.
        let big = ("update_display_data", json!({ "data": { "text/plain": "z".repeat(500) }, "transient": { "display_id": "a" } }));
        assert_eq!(collect(300, &[display("x", "a"), big])[1]["outputs"][0]["data"]["text/plain"], "x");
    }

    #[test]
    fn long_output_is_cut_with_one_note_but_errors_stay() {
        let error = ("error", json!({ "ename": "E", "evalue": "v".repeat(MAX_ERROR), "traceback": ["t"] }));
        // The limit falls inside the second "é".
        let cells = collect(3, &[out("éé"), out("more"), display("x", "a"), error]);
        let outputs = cells[1]["outputs"].as_array().unwrap();
        assert_eq!(outputs.len(), 2);
        assert_eq!(outputs[0]["text"], format!("é{CUT_NOTE}"));
        assert_eq!(outputs[1]["ename"], "E");
        assert!(json_len(&outputs[1]) < MAX_ERROR);

        let cells = collect(100, &[out("a"), display(&"x".repeat(200), "a"), display("y", "b")]);
        let outputs = cells[1]["outputs"].as_array().unwrap();
        assert_eq!(outputs.len(), 2);
        assert_eq!(outputs[1]["text"], CUT_NOTE);
    }

    #[test]
    fn collected_outputs_can_be_saved() {
        let result = ("execute_result", json!({ "execution_count": 1, "data": { "text/plain": "a\nb", "application/json": { "k": [1] } }, "metadata": {} }));
        let error = ("error", json!({ "ename": "E", "evalue": "v", "traceback": ["t"] }));
        let mut cells = collect(1000, &[out("a\nb"), display("x", "a"), result, error]);
        cells.remove(0);
        let text = crate::notebook::to_text(&notebook(cells.clone())).unwrap();
        let again = crate::notebook::load_str(&text).unwrap();
        assert_eq!(again["cells"][0]["outputs"].as_array().unwrap().len(), 4);
        assert!(!text.contains("transient"));
    }

    #[tokio::test]
    async fn wrong_cells_are_refused_before_anything_starts() {
        let mut nb = notebook(vec![code("a"), json!({ "cell_type": "markdown", "id": "m", "metadata": {}, "source": "x" })]);
        assert_eq!(cells_to_run(&nb, None).unwrap(), [0]);
        assert_eq!(cells_to_run(&nb, Some(vec![0, 0])).unwrap(), [0, 0]);
        assert!(cells_to_run(&nb, Some(vec![])).is_err());
        assert!(cells_to_run(&notebook(vec![]), None).is_err());
        let before = nb.clone();
        for (cell, why) in [(1, "not a code cell"), (2, "no cell 2")] {
            let dir = Path::new("no-such-folder");
            let req = RunRequest {
                notebook_abs: &dir.join("n.ipynb"),
                library_root: dir,
                cache_dir: dir,
                cells: Some(vec![0, cell]),
                timeout: Duration::from_secs(5),
            };
            let err = run(&KernelManager::default(), &mut nb, req).await.unwrap_err();
            assert!(err.contains(why), "{err}");
        }
        assert_eq!(nb, before);
    }

    /// A process that stands for the kernel's; its output ends when it does.
    fn sleeper() -> (Child, ChildStdout) {
        let (program, args): (&str, &[&str]) =
            if cfg!(windows) { ("ping", &["-n", "60", "127.0.0.1"]) } else { ("sleep", &["60"]) };
        let mut child = Command::new(program).args(args).stdout(Stdio::piped()).spawn().unwrap();
        let stdout = child.stdout.take().unwrap();
        (child, stdout)
    }

    async fn assert_ended(mut stdout: ChildStdout) {
        let end = tokio::task::spawn_blocking(move || stdout.read_to_end(&mut Vec::new()));
        tokio::time::timeout(Duration::from_secs(10), end).await.expect("the process still runs").unwrap().unwrap();
    }

    async fn attach(
        kernels: &KernelManager,
        info: &ConnectionInfo,
        child: Option<Child>,
    ) -> (String, UnboundedReceiver<NbEvent>) {
        let (tx, rx) = unbounded_channel();
        // Said before any cell was run, so it must not show up in one.
        tx.send(event("stream", json!({ "name": "stderr", "text": "warning" }))).unwrap();
        let on_event = move |ev| {
            let _ = tx.send(ev);
        };
        tokio::time::sleep(Duration::from_millis(50)).await;
        (kernels.attach(info, child, on_event).await.unwrap(), rx)
    }

    fn failing() -> TestKernelConfig {
        let error = ErrorOutput { ename: "Bad".into(), evalue: "news".into(), traceback: vec!["tb".into()] };
        let outputs =
            vec![JupyterMessageContent::StreamContent(StreamContent::stdout("so far")), JupyterMessageContent::ErrorOutput(error)];
        TestKernelConfig::new().with_response("fail", CannedResponse { outputs, ..Default::default() })
    }

    #[tokio::test]
    async fn runs_in_order_stops_at_an_error_and_ends_the_kernel() {
        let (handle, info) = TestKernel::start_ephemeral(failing()).await.unwrap();
        let kernels = KernelManager::default();
        let (child, stdout) = sleeper();
        let (id, rx) = attach(&kernels, &info, Some(child)).await;
        let mut tagged = code("fail");
        tagged["metadata"] = json!({ "tags": ["raises-exception"] });
        let mut nb = notebook(vec![code("one"), tagged, code("fail"), code("never")]);
        let end = deadline_after(Duration::from_secs(20));
        let (ran, stopped) = run_cells(&kernels, id.clone(), rx, &mut nb, &[0, 1, 2, 3], end).await;

        assert_eq!(ran, [0, 1, 2]);
        assert_eq!(stopped.unwrap(), "Cell 2 failed with Bad: news");
        assert_eq!(nb["cells"][0]["outputs"], json!([{ "output_type": "stream", "name": "stdout", "text": "one" }]));
        assert!(nb["cells"][0]["execution_count"].is_u64());
        assert_eq!(nb["cells"][2]["outputs"][0]["text"], "so far");
        assert_eq!(nb["cells"][2]["outputs"][1]["ename"], "Bad");
        assert_eq!(nb["cells"][3], code("never"), "a cell that was not run keeps its outputs");
        assert!(!kernels.is_alive(&id));
        assert_ended(stdout).await;
        handle.abort();
    }

    #[tokio::test]
    async fn the_time_limit_a_dead_kernel_and_a_dropped_run_end_it() {
        // A new one for each part: the end of a run shuts it down.
        let fake = || TestKernel::start_ephemeral(TestKernelConfig::default());
        let kernels = KernelManager::default();
        let mut nb = notebook(vec![code("one"), code("two")]);
        // A kernel that never answers: its events go nowhere, but the channel stays open.
        let silent = || {
            let (tx, rx) = unbounded_channel();
            std::mem::forget(tx);
            rx
        };

        let (child, stdout) = sleeper();
        let (_, info) = fake().await.unwrap();
        let (id, _) = attach(&kernels, &info, Some(child)).await;
        let end = deadline_after(Duration::from_millis(600));
        let (ran, stopped) = run_cells(&kernels, id, silent(), &mut nb, &[0, 1], end).await;
        assert_eq!(ran, [0]);
        assert_eq!(stopped.unwrap(), "The time limit was reached in cell 0");
        assert_ended(stdout).await;

        let (mut child, _stdout) = sleeper();
        child.kill().unwrap();
        let (_, info) = fake().await.unwrap();
        let (id, _) = attach(&kernels, &info, Some(child)).await;
        let end = deadline_after(Duration::from_secs(60));
        let (ran, stopped) = run_cells(&kernels, id, silent(), &mut nb, &[0, 1], end).await;
        assert_eq!(ran, [0]);
        assert_eq!(stopped.unwrap(), "The kernel died in cell 0");

        let (child, stdout) = sleeper();
        let (_, info) = fake().await.unwrap();
        let (id, _) = attach(&kernels, &info, Some(child)).await;
        let run = run_cells(&kernels, id.clone(), silent(), &mut nb, &[0], end);
        assert!(tokio::time::timeout(Duration::from_millis(100), run).await.is_err());
        assert!(!kernels.is_alive(&id));
        assert_ended(stdout).await;
    }

    /// With `NOTEDECK_PY_RUN` set to a Python that has ipykernel (nothing is installed).
    #[tokio::test]
    async fn real() {
        let Ok(python) = std::env::var("NOTEDECK_PY_RUN") else { return };
        let dir = crate::fsutil::tests::temp_dir("nbrun-real");
        let venv = ["-m", "venv", "--without-pip", "--system-site-packages"];
        assert!(Command::new(&python).args(venv).arg(dir.join(".venv")).status().unwrap().success());
        let (path, cache) = (dir.join("n.ipynb"), dir.join("cache"));
        std::fs::write(&path, "{}").unwrap();
        let kernels = KernelManager::default();
        let req = |cells: Option<Vec<usize>>, secs: u64| RunRequest {
            notebook_abs: &path,
            library_root: &dir,
            cache_dir: &cache,
            cells,
            timeout: Duration::from_secs(secs),
        };
        let mut nb = notebook(vec![
            code("import os, sys\nprint('hi')\nprint('there')\nopen('pid', 'w').write(str(os.getpid()))\n21 * 2"),
            code("from IPython.display import display, clear_output\nh = display('x', display_id=True)\nh.update('y')"),
            code("for i in range(3):\n    clear_output(wait=True)\n    print(i)"),
            code("1/0"),
            code("import os\nopen('s', 'w').write('started')\nwhile True: print('x' * 1000)"),
            code("import os; os._exit(3)"),
        ]);
        let runtime_files = || std::fs::read_dir(cache.join("jupyter/runtime")).unwrap().count();

        // Several times: what a kernel says while it starts comes at another moment each time.
        for _ in 0..6 {
            run(&kernels, &mut nb, req(Some(vec![0]), 60)).await.unwrap();
            assert_eq!(nb["cells"][0]["outputs"][0]["text"], "hi\nthere\n");
        }
        let done = run(&kernels, &mut nb, req(None, 60)).await.unwrap();
        println!("{done:?}\n{nb:#}");
        assert_eq!(done.ran, [0, 1, 2, 3]);
        assert!(done.stopped.unwrap().contains("ZeroDivisionError"));
        assert_eq!(nb["cells"][0]["outputs"][0]["text"], "hi\nthere\n");
        assert_eq!(nb["cells"][0]["outputs"][1]["data"]["text/plain"], "42");
        assert_eq!(nb["cells"][1]["outputs"][0]["data"]["text/plain"], "'y'");
        assert_eq!(nb["cells"][2]["outputs"], json!([{ "output_type": "stream", "name": "stdout", "text": "2\n" }]));
        crate::notebook::to_text(&nb).unwrap();
        assert_eq!(runtime_files(), 0);

        let start = std::time::Instant::now();
        let done = run(&kernels, &mut nb, req(Some(vec![4]), 25)).await.unwrap();
        println!("endless: {done:?} after {:?}, {}", start.elapsed(), prefix(&nb["cells"][4].to_string(), 600));
        assert!(done.stopped.unwrap().contains("time limit"));
        assert!(nb["cells"][4]["outputs"][0]["text"].as_str().unwrap().contains(CUT_NOTE));
        assert!(start.elapsed() < Duration::from_secs(31));

        let done = run(&kernels, &mut nb, req(Some(vec![5]), 60)).await.unwrap();
        println!("exit: {done:?}");
        assert!(done.stopped.unwrap().contains("died"));

        // Given up while the kernel starts, and while it runs.
        let _ = tokio::time::timeout(Duration::from_millis(900), run(&kernels, &mut nb, req(Some(vec![4]), 60))).await;
        let _ = tokio::time::timeout(Duration::from_secs(6), run(&kernels, &mut nb, req(Some(vec![4]), 60))).await;
        assert_eq!(runtime_files(), 0);
        // On Windows a folder that is a process's current one can't be removed.
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
