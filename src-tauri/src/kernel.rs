//! Jupyter kernel lifecycle manager over ZeroMQ (`jupyter-zmq-client`).
//!
//! Each running kernel gets a random HMAC-SHA256 connection file under
//! `<cache>/jupyter/runtime/` (mode `0600` on Unix), its own process group on
//! Unix (or `CREATE_NO_WINDOW` on Windows), and background tasks that forward
//! IOPub messages to the callback given at the start.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr};
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use jupyter_protocol::{
    ConnectionInfo, ExecuteRequest, InterruptRequest, JupyterKernelspec, JupyterMessage,
    JupyterMessageContent, KernelInfoRequest, ShutdownRequest, Transport,
};
use jupyter_zmq_client::{
    create_client_control_connection, create_client_iopub_connection,
    create_client_shell_connection_with_identity, list_kernelspecs_with_jupyter_paths,
    peek_ports_with_listeners, peer_identity_for_session, wait_for_iopub_welcome,
    DealerSendConnection, KernelspecDir,
};
use notedeck_types::{NbEvent, NbKernelChoice, NbKernelStartResult};
use tokio::sync::Mutex as TokioMutex;
use tokio::task::JoinHandle;
use uuid::Uuid;

use crate::{notebook, pyenv};

const KERNEL_INFO_TIMEOUT: Duration = Duration::from_secs(20);
const SHUTDOWN_GRACE: Duration = Duration::from_millis(1200);
const IOPUB_WELCOME_TIMEOUT: Duration = Duration::from_millis(300);

#[derive(Clone, Debug)]
struct ResolvedSpec {
    label: String,
    language: Option<String>,
    kernelspec: JupyterKernelspec,
    cwd: PathBuf,
}

struct RunningKernel {
    spec: ResolvedSpec,
    child: Mutex<Option<Child>>,
    shell_send: TokioMutex<DealerSendConnection>,
    control_send: TokioMutex<DealerSendConnection>,
    tasks: Mutex<Vec<JoinHandle<()>>>,
    conn_file: Option<PathBuf>,
}

impl RunningKernel {
    fn kill_and_cleanup(&self) {
        if let Ok(mut tasks) = self.tasks.lock() {
            for t in tasks.drain(..) {
                t.abort();
            }
        }
        if let Ok(mut guard) = self.child.lock() {
            if let Some(mut child) = guard.take() {
                kill_child_process(&mut child);
            }
        }
        if let Some(ref p) = self.conn_file {
            let _ = std::fs::remove_file(p);
        }
    }
}

impl Drop for RunningKernel {
    fn drop(&mut self) {
        self.kill_and_cleanup();
    }
}

/// Managed application state tracking all active Jupyter kernels.
#[derive(Clone, Default)]
pub struct KernelManager {
    kernels: Arc<Mutex<HashMap<String, Arc<RunningKernel>>>>,
    /// Kernel id -> label of the window whose notebook started it.
    windows: Arc<Mutex<HashMap<String, String>>>,
}

impl KernelManager {
    pub async fn start(
        &self,
        on_event: impl Fn(NbEvent) + Send + Sync + 'static,
        choice_id: &str,
        notebook_abs: &Path,
        library_root: &Path,
        cache_dir: &Path,
    ) -> Result<NbKernelStartResult, String> {
        let spec = resolve_choice(choice_id, notebook_abs, library_root, cache_dir).await?;
        let kernel_id = Uuid::new_v4().to_string();
        let label = spec.label.clone();
        let language = spec.language.clone();

        let runtime_dir = cache_dir.join("jupyter").join("runtime");
        let running = spawn_kernel(kernel_id.clone(), spec, &runtime_dir, on_event).await?;

        let mut map = self.kernels.lock().unwrap_or_else(|e| e.into_inner());
        map.insert(kernel_id.clone(), Arc::new(running));

        Ok(NbKernelStartResult {
            kernel_id,
            label,
            language,
        })
    }

    pub async fn execute(&self, kernel_id: &str, code: String) -> Result<String, String> {
        let kernel = self.get(kernel_id)?;
        let mut req = ExecuteRequest::new(code);
        req.allow_stdin = false;
        let msg: JupyterMessage = req.into();
        let msg_id = msg.header.msg_id.clone();

        let mut shell = kernel.shell_send.lock().await;
        shell
            .send(msg)
            .await
            .map_err(|e| format!("Failed to send execute_request: {e}"))?;
        Ok(msg_id)
    }

    pub async fn interrupt(&self, kernel_id: &str) -> Result<(), String> {
        let kernel = self.get(kernel_id)?;
        if kernel.spec.kernelspec.interrupt_mode.as_deref() == Some("message") {
            let msg: JupyterMessage = InterruptRequest {}.into();
            let mut ctrl = kernel.control_send.lock().await;
            ctrl.send(msg)
                .await
                .map_err(|e| format!("Failed to send interrupt_request: {e}"))?;
            return Ok(());
        }

        let pid = {
            let guard = kernel.child.lock().unwrap_or_else(|e| e.into_inner());
            guard.as_ref().map(|c| c.id())
        };
        let Some(pid) = pid else {
            return Err("Kernel process is not running".into());
        };
        interrupt_pid(pid)
    }

    pub async fn restart(
        &self,
        on_event: impl Fn(NbEvent) + Send + Sync + 'static,
        kernel_id: &str,
        cache_dir: &Path,
    ) -> Result<(), String> {
        let old = self.remove(kernel_id).ok_or_else(|| "Unknown kernel".to_string())?;
        let spec = old.spec.clone();
        graceful_shutdown(&old).await;

        let runtime_dir = cache_dir.join("jupyter").join("runtime");
        let fresh = spawn_kernel(kernel_id.to_string(), spec, &runtime_dir, on_event).await?;

        let mut map = self.kernels.lock().unwrap_or_else(|e| e.into_inner());
        map.insert(kernel_id.to_string(), Arc::new(fresh));
        Ok(())
    }

    pub async fn shutdown(&self, kernel_id: &str) -> Result<(), String> {
        self.windows.lock().unwrap_or_else(|e| e.into_inner()).remove(kernel_id);
        if let Some(kernel) = self.remove(kernel_id) {
            graceful_shutdown(&kernel).await;
        }
        Ok(())
    }

    pub fn set_window(&self, kernel_id: &str, label: &str) {
        self.windows.lock().unwrap_or_else(|e| e.into_inner()).insert(kernel_id.into(), label.into());
    }

    /// Kill the kernels of a window that was closed: its page is gone and can't do it.
    pub fn shutdown_window(&self, label: &str) {
        let ids: Vec<String> = {
            let mut map = self.windows.lock().unwrap_or_else(|e| e.into_inner());
            let ids = map.iter().filter(|(_, l)| *l == label).map(|(id, _)| id.clone()).collect();
            map.retain(|_, l| l != label);
            ids
        };
        for id in ids {
            if let Some(k) = self.remove(&id) {
                k.kill_and_cleanup();
            }
        }
    }

    /// Whether the kernel's process is still there. A crash is not announced on any channel.
    pub fn is_alive(&self, kernel_id: &str) -> bool {
        let Ok(kernel) = self.get(kernel_id) else { return false };
        let mut child = kernel.child.lock().unwrap_or_else(|e| e.into_inner());
        // Without a process of our own (tests) only the connection can tell.
        child.as_mut().is_none_or(|c| matches!(c.try_wait(), Ok(None)))
    }

    /// End a kernel at once, for callers that can't wait for `shutdown` (a `Drop`).
    pub fn kill(&self, kernel_id: &str) {
        self.windows.lock().unwrap_or_else(|e| e.into_inner()).remove(kernel_id);
        if let Some(k) = self.remove(kernel_id) {
            k.kill_and_cleanup();
        }
    }

    /// Add a kernel that is already listening, with a process that stands for it.
    #[cfg(test)]
    pub async fn attach(
        &self,
        info: &ConnectionInfo,
        child: Option<Child>,
        on_event: impl Fn(NbEvent) + Send + Sync + 'static,
    ) -> Result<String, String> {
        let spec = ResolvedSpec {
            label: "fake".into(),
            language: None,
            kernelspec: synthetic_python_spec("python", "fake"),
            cwd: PathBuf::new(),
        };
        let id = Uuid::new_v4().to_string();
        let process = KernelProcess { child, conn_file: None };
        let running = connect_kernel(id.clone(), spec, process, info, on_event).await?;
        self.kernels.lock().unwrap().insert(id.clone(), Arc::new(running));
        Ok(id)
    }

    /// How many kernels are running.
    pub fn count(&self) -> usize {
        self.kernels.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    /// Synchronously kill every running kernel and clean up connection files.
    /// Intended for `RunEvent::Exit`.
    pub fn shutdown_all(&self) {
        let all: Vec<Arc<RunningKernel>> = {
            let mut map = self.kernels.lock().unwrap_or_else(|e| e.into_inner());
            map.drain().map(|(_, k)| k).collect()
        };
        for k in all {
            k.kill_and_cleanup();
        }
    }

    fn get(&self, kernel_id: &str) -> Result<Arc<RunningKernel>, String> {
        self.kernels
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(kernel_id)
            .cloned()
            .ok_or_else(|| "Kernel is not running".to_string())
    }

    fn remove(&self, kernel_id: &str) -> Option<Arc<RunningKernel>> {
        self.kernels
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(kernel_id)
    }
}

async fn graceful_shutdown(kernel: &RunningKernel) {
    let msg: JupyterMessage = ShutdownRequest { restart: false }.into();
    if let Ok(mut ctrl) = kernel.control_send.try_lock() {
        let _ = tokio::time::timeout(Duration::from_millis(500), ctrl.send(msg)).await;
    }

    let deadline = tokio::time::Instant::now() + SHUTDOWN_GRACE;
    loop {
        let exited = {
            let mut guard = kernel.child.lock().unwrap_or_else(|e| e.into_inner());
            match guard.as_mut() {
                Some(child) => matches!(child.try_wait(), Ok(Some(_)) | Err(_)),
                None => true,
            }
        };
        if exited || tokio::time::Instant::now() >= deadline {
            break;
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    kernel.kill_and_cleanup();
}

// ------------------------------------------------------------------ kernel discovery

/// List kernel choices for a notebook in auto-pick order WITHOUT modifying
/// the notebook's `metadata.kernelspec`:
/// 1. Project venv (if it has `ipykernel`)
/// 2. Kernelspec matching `metadata.kernelspec.name`
/// 3. NoteDeck managed env (`<cache>/jupyter/env`), if ready
/// 4. Any other Python 3 kernelspec
/// 5. Other languages
pub async fn kernel_choices(
    notebook_abs: &Path,
    library_root: &Path,
    cache_dir: &Path,
) -> Vec<NbKernelChoice> {
    let nb_dir = notebook_abs.parent().unwrap_or(library_root);
    let preferred_name = read_notebook_kernelspec_name(notebook_abs);
    let specs = list_kernelspecs_with_jupyter_paths().await;

    let mut choices: Vec<NbKernelChoice> = Vec::new();

    // 1. Project venv with ipykernel
    if let Some(venv) = notebook::find_venv(nb_dir, library_root) {
        if venv.has_ipykernel {
            let py = venv.python.to_string_lossy().into_owned();
            choices.push(NbKernelChoice {
                id: format!("venv:{py}"),
                label: venv.label,
                kind: "venv".into(),
                python: Some(py),
                spec_name: None,
                language: Some("python".into()),
                has_ipykernel: true,
                is_default: false,
            });
        }
    }

    // 2. Kernelspec matching notebook metadata.kernelspec.name
    if let Some(ref pref) = preferred_name {
        if let Some(ks) = specs.iter().find(|s| &s.kernel_name == pref) {
            choices.push(choice_from_spec(ks));
        }
    }

    // 3. NoteDeck managed env
    let env_status = pyenv::status(cache_dir);
    if env_status.env_ready {
        if let Some(py) = env_status.env_python {
            choices.push(NbKernelChoice {
                id: "notedeck".into(),
                label: "Python (NoteDeck env)".into(),
                kind: "notedeck".into(),
                python: Some(py),
                spec_name: None,
                language: Some("python".into()),
                has_ipykernel: true,
                is_default: false,
            });
        }
    }

    // 4. Other python3 / python kernelspecs
    for ks in &specs {
        if preferred_name.as_deref() == Some(ks.kernel_name.as_str()) {
            continue;
        }
        if is_python_spec(ks) {
            choices.push(choice_from_spec(ks));
        }
    }

    // 5. Other languages
    for ks in &specs {
        if preferred_name.as_deref() == Some(ks.kernel_name.as_str()) {
            continue;
        }
        if !is_python_spec(ks) {
            choices.push(choice_from_spec(ks));
        }
    }

    if let Some(first) = choices.first_mut() {
        first.is_default = true;
    }
    choices
}

fn choice_from_spec(ks: &KernelspecDir) -> NbKernelChoice {
    let is_py = is_python_spec(ks);
    let label = if ks.kernelspec.display_name.trim().is_empty() {
        ks.kernel_name.clone()
    } else {
        ks.kernelspec.display_name.clone()
    };
    NbKernelChoice {
        id: format!("spec:{}", ks.kernel_name),
        label,
        kind: "kernelspec".into(),
        python: if is_py { ks.kernelspec.argv.first().cloned() } else { None },
        spec_name: Some(ks.kernel_name.clone()),
        language: (!ks.kernelspec.language.trim().is_empty()).then(|| ks.kernelspec.language.clone()),
        has_ipykernel: is_py,
        is_default: false,
    }
}

fn is_python_spec(ks: &KernelspecDir) -> bool {
    ks.kernelspec.language.eq_ignore_ascii_case("python")
        || ks.kernel_name.eq_ignore_ascii_case("python3")
}

fn read_notebook_kernelspec_name(notebook_abs: &Path) -> Option<String> {
    let text = std::fs::read_to_string(notebook_abs).ok()?;
    let val: serde_json::Value = serde_json::from_str(&text).ok()?;
    val.pointer("/metadata/kernelspec/name")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .filter(|s| !s.is_empty())
}

fn synthetic_python_spec(python: &str, display_name: &str) -> JupyterKernelspec {
    JupyterKernelspec {
        argv: vec![
            python.to_string(),
            "-m".into(),
            "ipykernel_launcher".into(),
            "-f".into(),
            "{connection_file}".into(),
        ],
        display_name: display_name.to_string(),
        language: "python".into(),
        metadata: None,
        interrupt_mode: Some("signal".into()),
        env: None,
    }
}

async fn resolve_choice(
    choice_id: &str,
    notebook_abs: &Path,
    library_root: &Path,
    cache_dir: &Path,
) -> Result<ResolvedSpec, String> {
    let cwd = notebook_abs
        .parent()
        .unwrap_or(library_root)
        .to_path_buf();

    if choice_id == "notedeck" {
        let status = pyenv::status(cache_dir);
        let py = status
            .env_python
            .filter(|_| status.env_ready)
            .ok_or_else(|| "NoteDeck Python environment is not set up yet".to_string())?;
        return Ok(ResolvedSpec {
            label: "Python (NoteDeck env)".into(),
            language: Some("python".into()),
            kernelspec: synthetic_python_spec(&py, "Python (NoteDeck env)"),
            cwd,
        });
    }

    if let Some(py_path) = choice_id.strip_prefix("venv:") {
        let venv = notebook::find_venv(&cwd, library_root)
            .ok_or_else(|| "Project virtual environment not found".to_string())?;
        let venv_py = venv.python.to_string_lossy();
        if venv_py != py_path {
            return Err("Requested virtual environment does not match this notebook's project".into());
        }
        // The user chose to run this Python, so now it can be asked.
        if !notebook::has_ipykernel(&venv.python) {
            return Err("Project virtual environment does not have ipykernel installed".into());
        }
        return Ok(ResolvedSpec {
            label: venv.label.clone(),
            language: Some("python".into()),
            kernelspec: synthetic_python_spec(&venv_py, &venv.label),
            cwd,
        });
    }

    if let Some(name) = choice_id.strip_prefix("spec:") {
        let specs = list_kernelspecs_with_jupyter_paths().await;
        let ks = specs
            .into_iter()
            .find(|s| s.kernel_name == name)
            .ok_or_else(|| format!("Kernel spec '{name}' not found"))?;
        let label = if ks.kernelspec.display_name.trim().is_empty() {
            ks.kernel_name.clone()
        } else {
            ks.kernelspec.display_name.clone()
        };
        let language = (!ks.kernelspec.language.trim().is_empty())
            .then(|| ks.kernelspec.language.clone());
        return Ok(ResolvedSpec {
            label,
            language,
            kernelspec: ks.kernelspec,
            cwd,
        });
    }

    Err(format!("Unknown kernel choice: {choice_id}"))
}

// ------------------------------------------------------------------ spawning & ZMQ

fn write_connection_file(dir: &Path, info: &ConnectionInfo) -> Result<PathBuf, String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("Cannot create runtime dir: {e}"))?;
    let path = dir.join(format!("kernel-{}.json", Uuid::new_v4()));
    let json = serde_json::to_string_pretty(info).map_err(|e| e.to_string())?;

    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    use std::io::Write;
    let mut file = opts
        .open(&path)
        .map_err(|e| format!("Cannot write connection file: {e}"))?;
    file.write_all(json.as_bytes())
        .map_err(|e| format!("Cannot write connection file: {e}"))?;
    Ok(path)
}

fn spawn_command(spec: &ResolvedSpec, conn_file: &Path) -> Result<Child, String> {
    if spec.kernelspec.argv.is_empty() {
        return Err("Kernel spec has empty argv".into());
    }
    let mut cmd = crate::proc::command(&spec.kernelspec.argv[0]);
    cmd.current_dir(&spec.cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    for arg in &spec.kernelspec.argv[1..] {
        if arg == "{connection_file}" {
            cmd.arg(conn_file);
        } else {
            cmd.arg(arg);
        }
    }
    if let Some(ref env) = spec.kernelspec.env {
        cmd.envs(env);
    }

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }

    cmd.spawn()
        .map_err(|e| format!("Failed to start kernel '{}': {e}", spec.label))
}

/// A kernel that is starting. Dropping it, also because the caller gave up waiting, ends the
/// process: a plain `Child` would go on running.
struct KernelProcess {
    child: Option<Child>,
    conn_file: Option<PathBuf>,
}

impl Drop for KernelProcess {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            kill_child_process(&mut child);
        }
        if let Some(p) = self.conn_file.take() {
            let _ = std::fs::remove_file(p);
        }
    }
}

async fn spawn_kernel(
    kernel_id: String,
    spec: ResolvedSpec,
    runtime_dir: &Path,
    on_event: impl Fn(NbEvent) + Send + Sync + 'static,
) -> Result<RunningKernel, String> {
    let ip: IpAddr = IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1));
    let (ports, listeners) = peek_ports_with_listeners(ip, 5)
        .await
        .map_err(|e| format!("Failed to allocate kernel ports: {e}"))?;

    let info = ConnectionInfo {
        ip: ip.to_string(),
        transport: Transport::TCP,
        shell_port: ports[0],
        iopub_port: ports[1],
        stdin_port: ports[2],
        control_port: ports[3],
        hb_port: ports[4],
        key: Uuid::new_v4().to_string(),
        signature_scheme: "hmac-sha256".into(),
        kernel_name: Some(spec.label.clone()),
    };

    let mut process = KernelProcess { child: None, conn_file: None };
    let conn_file = process.conn_file.insert(write_connection_file(runtime_dir, &info)?);
    let child_res = spawn_command(&spec, conn_file);
    // Drop port reservations immediately after spawn so the child can bind them.
    drop(listeners);
    process.child = Some(child_res?);
    connect_kernel(kernel_id, spec, process, &info, on_event).await
}

async fn connect_kernel(
    kernel_id: String,
    spec: ResolvedSpec,
    mut process: KernelProcess,
    info: &ConnectionInfo,
    on_event: impl Fn(NbEvent) + Send + Sync + 'static,
) -> Result<RunningKernel, String> {
    let session_id = Uuid::new_v4().to_string();
    let (shell_send, mut shell_recv, control_send, mut iopub) =
        connect_and_handshake(info, &session_id).await?;

    let on_event = Arc::new(on_event);
    let kid_iopub = kernel_id.clone();
    let on_event_iopub = on_event.clone();
    let iopub_task = tokio::spawn(async move {
        while let Ok(msg) = iopub.read().await {
            if let Some(ev) = map_iopub_message(&kid_iopub, &msg) {
                on_event_iopub(ev);
            }
        }
    });

    // Drain shell replies so the DEALER receive buffer never stalls.
    let shell_task = tokio::spawn(async move {
        while shell_recv.read().await.is_ok() {}
    });

    Ok(RunningKernel {
        spec,
        child: Mutex::new(process.child.take()),
        shell_send: TokioMutex::new(shell_send),
        control_send: TokioMutex::new(control_send),
        tasks: Mutex::new(vec![iopub_task, shell_task]),
        conn_file: process.conn_file.take(),
    })
}

async fn connect_and_handshake(
    info: &ConnectionInfo,
    session_id: &str,
) -> Result<
    (
        DealerSendConnection,
        jupyter_zmq_client::DealerRecvConnection,
        DealerSendConnection,
        jupyter_zmq_client::ClientIoPubConnection,
    ),
    String,
> {
    let identity = peer_identity_for_session(session_id)
        .map_err(|e| format!("Failed to create peer identity: {e}"))?;

    let shell = create_client_shell_connection_with_identity(info, session_id, identity)
        .await
        .map_err(|e| format!("Failed to connect shell channel: {e}"))?;
    let (mut shell_send, mut shell_recv) = shell.split();

    let control = create_client_control_connection(info, session_id)
        .await
        .map_err(|e| format!("Failed to connect control channel: {e}"))?;
    let (control_send, _control_recv) = control.split();

    let mut iopub = create_client_iopub_connection(info, "", session_id)
        .await
        .map_err(|e| format!("Failed to connect iopub channel: {e}"))?;

    let _ = wait_for_iopub_welcome(&mut iopub, IOPUB_WELCOME_TIMEOUT).await;

    // Wait for kernel_info_reply with timeout so we know the kernel is alive.
    let info_req: JupyterMessage = KernelInfoRequest {}.into();
    shell_send
        .send(info_req)
        .await
        .map_err(|e| format!("Failed to send kernel_info_request: {e}"))?;

    let reply = tokio::time::timeout(KERNEL_INFO_TIMEOUT, async {
        loop {
            let msg = shell_recv
                .read()
                .await
                .map_err(|e| format!("Kernel connection error during startup: {e}"))?;
            if matches!(msg.content, JupyterMessageContent::KernelInfoReply(_)) {
                return Ok::<(), String>(());
            }
        }
    })
    .await
    .map_err(|_| "Timed out waiting for kernel to start".to_string())??;
    let () = reply;

    Ok((shell_send, shell_recv, control_send, iopub))
}

// ------------------------------------------------------------------ IOPub mapping

/// Pure conversion from a Jupyter IOPub message into a NoteDeck wire event.
pub fn map_iopub_message(kernel_id: &str, msg: &JupyterMessage) -> Option<NbEvent> {
    let parent_msg_id = msg
        .parent_header
        .as_ref()
        .map(|h| h.msg_id.clone())
        .unwrap_or_default();

    let (kind, data) = match &msg.content {
        JupyterMessageContent::Status(s) => (
            "status",
            serde_json::json!({ "execution_state": s.execution_state.as_str() }),
        ),
        JupyterMessageContent::ExecuteInput(e) => ("execute_input", serde_json::to_value(e).ok()?),
        JupyterMessageContent::StreamContent(s) => ("stream", serde_json::to_value(s).ok()?),
        JupyterMessageContent::DisplayData(d) => ("display_data", serde_json::to_value(d).ok()?),
        JupyterMessageContent::ExecuteResult(r) => ("execute_result", serde_json::to_value(r).ok()?),
        JupyterMessageContent::ErrorOutput(err) => ("error", serde_json::to_value(err).ok()?),
        JupyterMessageContent::ClearOutput(c) => ("clear_output", serde_json::to_value(c).ok()?),
        JupyterMessageContent::UpdateDisplayData(u) => {
            ("update_display_data", serde_json::to_value(u).ok()?)
        }
        _ => return None,
    };

    Some(NbEvent {
        kernel: kernel_id.to_string(),
        parent_msg_id,
        kind: kind.to_string(),
        data,
    })
}

// ------------------------------------------------------------------ process helpers

#[cfg(unix)]
fn interrupt_pid(pid: u32) -> Result<(), String> {
    let pgid = -(pid as libc::pid_t);
    let rc = unsafe { libc::kill(pgid, libc::SIGINT) };
    if rc == 0 {
        Ok(())
    } else {
        // Fallback to direct PID if process group signaling failed.
        let rc2 = unsafe { libc::kill(pid as libc::pid_t, libc::SIGINT) };
        if rc2 == 0 {
            Ok(())
        } else {
            Err("Failed to interrupt kernel process".into())
        }
    }
}

#[cfg(windows)]
fn interrupt_pid(_pid: u32) -> Result<(), String> {
    Err("Interrupting this kernel is not supported on Windows. Please restart the kernel instead.".into())
}

fn kill_child_process(child: &mut Child) {
    #[cfg(unix)]
    {
        let pgid = -(child.id() as libc::pid_t);
        unsafe {
            let _ = libc::kill(pgid, libc::SIGKILL);
        }
    }
    let _ = child.kill();
    let _ = child.wait();
}

// ------------------------------------------------------------------ tests

#[cfg(test)]
pub(crate) mod testing {
    use jupyter_protocol::ConnectionInfo;
    use jupyter_zmq_client::test_kernel::{TestKernel, TestKernelConfig};
    use std::time::Duration;

    /// A running fake kernel. It frees its ports for a moment before it listens on them, and another
    /// test can take one: it then ends at once, and a client would wait for it in vain.
    pub async fn fake_kernel(config: impl Fn() -> TestKernelConfig) -> (tokio::task::AbortHandle, ConnectionInfo) {
        for _ in 0..10 {
            let (handle, info) = TestKernel::start_ephemeral(config()).await.unwrap();
            tokio::time::sleep(Duration::from_millis(50)).await;
            if !handle.is_finished() {
                return (handle.abort_handle(), info);
            }
        }
        panic!("the fake kernel found no free ports");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jupyter_protocol::{
        ClearOutput, DisplayData, ErrorOutput, ExecuteInput, ExecuteResult, ExecutionCount,
        Media, MediaType, Status, StreamContent, UpdateDisplayData,
    };

    #[test]
    fn map_iopub_message_handles_all_kinds() {
        let parent: JupyterMessage = ExecuteRequest::new("1+1".into()).into();
        let pid = parent.header.msg_id.clone();

        let status = Status::busy().as_child_of(&parent);
        let ev = map_iopub_message("k1", &status).unwrap();
        assert_eq!(ev.kernel, "k1");
        assert_eq!(ev.parent_msg_id, pid);
        assert_eq!(ev.kind, "status");
        assert_eq!(ev.data["execution_state"], "busy");

        let input = ExecuteInput {
            code: "1+1".into(),
            execution_count: ExecutionCount::new(3),
        }
        .as_child_of(&parent);
        let ev = map_iopub_message("k1", &input).unwrap();
        assert_eq!(ev.kind, "execute_input");
        assert_eq!(ev.data["execution_count"], 3);

        let stream = StreamContent::stdout("hello\n").as_child_of(&parent);
        let ev = map_iopub_message("k1", &stream).unwrap();
        assert_eq!(ev.kind, "stream");
        assert_eq!(ev.data["name"], "stdout");
        assert_eq!(ev.data["text"], "hello\n");

        let dd = DisplayData::from(MediaType::Plain("plot".into())).as_child_of(&parent);
        let ev = map_iopub_message("k1", &dd).unwrap();
        assert_eq!(ev.kind, "display_data");
        assert_eq!(ev.data["data"]["text/plain"], "plot");

        let er = ExecuteResult {
            execution_count: ExecutionCount::new(3),
            data: Media::from(MediaType::Plain("2".into())),
            metadata: Default::default(),
            transient: None,
        }
        .as_child_of(&parent);
        let ev = map_iopub_message("k1", &er).unwrap();
        assert_eq!(ev.kind, "execute_result");
        assert_eq!(ev.data["data"]["text/plain"], "2");

        let err = ErrorOutput {
            ename: "ZeroDivisionError".into(),
            evalue: "division by zero".into(),
            traceback: vec!["line 1".into()],
        }
        .as_child_of(&parent);
        let ev = map_iopub_message("k1", &err).unwrap();
        assert_eq!(ev.kind, "error");
        assert_eq!(ev.data["ename"], "ZeroDivisionError");

        let clear = ClearOutput { wait: true }.as_child_of(&parent);
        let ev = map_iopub_message("k1", &clear).unwrap();
        assert_eq!(ev.kind, "clear_output");
        assert_eq!(ev.data["wait"], true);

        let upd = UpdateDisplayData {
            data: Media::from(MediaType::Plain("updated".into())),
            metadata: Default::default(),
            transient: Default::default(),
        }
        .as_child_of(&parent);
        let ev = map_iopub_message("k1", &upd).unwrap();
        assert_eq!(ev.kind, "update_display_data");
        assert_eq!(ev.data["data"]["text/plain"], "updated");

        // Unrelated shell message is ignored on IOPub.
        let req: JupyterMessage = KernelInfoRequest {}.into();
        assert!(map_iopub_message("k1", &req).is_none());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn listing_kernels_does_not_run_the_librarys_python() {
        use std::os::unix::fs::PermissionsExt;
        let dir = crate::fsutil::tests::temp_dir("kernel-list");
        let (nb, venv, ran) = (dir.join("n.ipynb"), dir.join("venv"), dir.join("ran"));
        std::fs::write(&nb, "{}").unwrap();
        std::fs::create_dir_all(venv.join("bin")).unwrap();
        std::fs::write(venv.join("pyvenv.cfg"), "home = /usr/bin\n").unwrap();
        let python = venv.join("bin/python");
        std::fs::write(&python, format!("#!/bin/sh\ntouch '{}'\n", ran.display())).unwrap();
        std::fs::set_permissions(&python, std::fs::Permissions::from_mode(0o755)).unwrap();
        let venvs = |choices: Vec<NbKernelChoice>| choices.into_iter().filter(|c| c.kind == "venv").collect::<Vec<_>>();

        assert!(venvs(kernel_choices(&nb, &dir, &dir.join("cache")).await).is_empty(), "no ipykernel in it");
        std::fs::create_dir_all(venv.join("lib/python3.12/site-packages/ipykernel")).unwrap();
        let found = venvs(kernel_choices(&nb, &dir, &dir.join("cache")).await);
        assert_eq!(found.len(), 1);
        assert!(!ran.exists(), "opening a notebook must not run anything from the library");

        // Running a cell does.
        resolve_choice(&found[0].id, &nb, &dir, &dir.join("cache")).await.unwrap();
        assert!(ran.exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn fake_kernel_execute_streams_and_idles() {
        use jupyter_zmq_client::TestKernelConfig;

        let (handle, conn_info) = testing::fake_kernel(TestKernelConfig::default).await;
        tokio::time::sleep(Duration::from_millis(50)).await;

        let session_id = Uuid::new_v4().to_string();
        let (mut shell_send, _shell_recv, _control_send, mut iopub) =
            connect_and_handshake(&conn_info, &session_id)
                .await
                .unwrap();

        let mut req = ExecuteRequest::new("hello fake".into());
        req.allow_stdin = false;
        let msg: JupyterMessage = req.into();
        let req_id = msg.header.msg_id.clone();
        shell_send.send(msg).await.unwrap();

        let mut events = Vec::new();
        loop {
            let m = tokio::time::timeout(Duration::from_secs(5), iopub.read())
                .await
                .expect("timeout waiting for iopub")
                .unwrap();
            if let Some(ev) = map_iopub_message("fake", &m) {
                if ev.parent_msg_id == req_id {
                    let is_idle = ev.kind == "status" && ev.data["execution_state"] == "idle";
                    events.push(ev);
                    if is_idle {
                        break;
                    }
                }
            }
        }

        assert!(events.iter().any(|e| e.kind == "execute_input"));
        assert!(events
            .iter()
            .any(|e| e.kind == "stream" && e.data["text"] == "hello fake"));
        assert!(events
            .iter()
            .any(|e| e.kind == "status" && e.data["execution_state"] == "idle"));

        handle.abort();
    }

    #[tokio::test]
    async fn real() {
        if std::env::var("NOTEDECK_PY_KERNEL").as_deref() != Ok("1") {
            return;
        }
        let uv = pyenv::find_uv().expect("uv required for NOTEDECK_PY_KERNEL=1");
        let tmp = std::env::temp_dir().join(format!("nd-pykernel-test-{}", Uuid::new_v4()));
        let env_dir = tmp.join("env");
        let runtime_dir = tmp.join("runtime");
        std::fs::create_dir_all(&tmp).unwrap();

        assert!(std::process::Command::new(&uv)
            .args(["venv", "--seed"])
            .arg(&env_dir)
            .status()
            .unwrap()
            .success());
        let python = if cfg!(windows) {
            env_dir.join("Scripts").join("python.exe")
        } else {
            env_dir.join("bin").join("python")
        };
        assert!(std::process::Command::new(&uv)
            .args(["pip", "install", "--python"])
            .arg(&python)
            .arg("ipykernel")
            .status()
            .unwrap()
            .success());

        let spec = ResolvedSpec {
            label: "test-py".into(),
            language: Some("python".into()),
            kernelspec: synthetic_python_spec(&python.to_string_lossy(), "test-py"),
            cwd: tmp.clone(),
        };
        let events = Arc::new(Mutex::new(Vec::<NbEvent>::new()));
        let events_cb = events.clone();
        let kernel = spawn_kernel("real-k".into(), spec, &runtime_dir, move |ev| {
            events_cb.lock().unwrap().push(ev);
        })
        .await
        .unwrap();

        // print(1+1)
        let msg: JupyterMessage = ExecuteRequest::new("print(1+1)".into()).into();
        let id1 = msg.header.msg_id.clone();
        kernel.shell_send.lock().await.send(msg).await.unwrap();
        wait_for_idle(&events, &id1).await;
        assert!(events.lock().unwrap().iter().any(|e| {
            e.parent_msg_id == id1
                && e.kind == "stream"
                && e.data["text"].as_str().unwrap_or("").contains("2")
        }));

        // 1/0
        let msg: JupyterMessage = ExecuteRequest::new("1/0".into()).into();
        let id2 = msg.header.msg_id.clone();
        kernel.shell_send.lock().await.send(msg).await.unwrap();
        wait_for_idle(&events, &id2).await;
        assert!(events.lock().unwrap().iter().any(|e| {
            e.parent_msg_id == id2
                && e.kind == "error"
                && e.data["ename"] == "ZeroDivisionError"
        }));

        // interrupt long sleep
        let msg: JupyterMessage = ExecuteRequest::new("import time; time.sleep(30)".into()).into();
        let id3 = msg.header.msg_id.clone();
        kernel.shell_send.lock().await.send(msg).await.unwrap();
        tokio::time::sleep(Duration::from_millis(500)).await;
        let pid = kernel.child.lock().unwrap().as_ref().unwrap().id();
        interrupt_pid(pid).unwrap();
        wait_for_idle(&events, &id3).await;
        assert!(events.lock().unwrap().iter().any(|e| {
            e.parent_msg_id == id3
                && e.kind == "error"
                && e.data["ename"] == "KeyboardInterrupt"
        }));

        graceful_shutdown(&kernel).await;
        let _ = std::fs::remove_dir_all(&tmp);
    }

    async fn wait_for_idle(events: &Arc<Mutex<Vec<NbEvent>>>, parent_id: &str) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
        while tokio::time::Instant::now() < deadline {
            let done = events.lock().unwrap().iter().any(|e| {
                e.parent_msg_id == parent_id
                    && e.kind == "status"
                    && e.data["execution_state"] == "idle"
            });
            if done {
                return;
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
        panic!("timed out waiting for idle for {parent_id}");
    }
}
