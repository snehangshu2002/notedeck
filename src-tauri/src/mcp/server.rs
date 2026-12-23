//! `notedeck --mcp`: the program an AI client starts. It speaks MCP over stdin and stdout, so
//! nothing else may ever be printed there, and it ends when the client closes them.

use std::borrow::Cow;
use std::collections::HashSet;
use std::fs::File;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::Path;
use std::time::Duration;

use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation, ListToolsResult, PaginatedRequestParams, ServerCapabilities, Tool,
    ToolAnnotations,
};
use rmcp::service::RequestContext;
use rmcp::{ErrorData, RoleServer, ServerHandler, ServiceExt};
use notedeck_types::Config;
use serde_json::Value;

use super::defs::{self, Does};
use super::{call, link, Ctx, Part, Reply, OFF};
use crate::state::{AppDirs, AppState};
use crate::{google, spool};

/// Handle `--mcp` if it was given. Then this never returns.
pub fn main_hook() {
    if std::env::args_os().nth(1).is_none_or(|a| a != "--mcp") {
        return;
    }
    let Some(dirs) = AppDirs::outside_app() else {
        eprintln!("No home folder with NoteDeck's settings");
        std::process::exit(1);
    };
    let ended = tauri::async_runtime::block_on(async {
        match (Server { dirs }).serve(rmcp::transport::stdio()).await {
            Ok(running) => running.waiting().await.map(|_| ()).map_err(|e| e.to_string()),
            Err(rmcp::service::ServerInitializeError::ConnectionClosed(_)) => Ok(()), // nothing was asked
            Err(e) => Err(e.to_string()),
        }
    });
    // Not a plain return: a read of stdin can't be cancelled and would keep the process alive.
    match ended {
        Ok(_) => std::process::exit(0),
        Err(e) => {
            eprintln!("notedeck --mcp: {e}");
            std::process::exit(1);
        }
    }
}

struct Server {
    dirs: AppDirs,
}

fn tool(d: &defs::Def) -> Tool {
    let hints = ToolAnnotations::with_title(d.title)
        .read_only(d.does == Does::Read)
        .destructive(d.does == Does::Change)
        .open_world(d.runs_code);
    Tool::new(d.name, d.description, d.schema.clone()).with_title(d.title).with_annotations(hints)
}

fn result(reply: Reply) -> CallToolResult {
    let parts = reply
        .parts
        .into_iter()
        .map(|p| match p {
            Part::Text(t) => ContentBlock::text(t),
            Part::Image(data, media) => ContentBlock::image(data, media),
        })
        .collect();
    if reply.error { CallToolResult::error(parts) } else { CallToolResult::success(parts) }
}

impl ServerHandler for Server {
    fn get_info(&self) -> rmcp::model::ServerConfig {
        rmcp::model::ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("notedeck", env!("CARGO_PKG_VERSION")).with_title("NoteDeck"))
            .with_instructions(defs::INSTRUCTIONS)
    }

    async fn list_tools(&self, _: Option<PaginatedRequestParams>, _: RequestContext<RoleServer>) -> Result<ListToolsResult, ErrorData> {
        let now = settings(&self.dirs);
        Ok(ListToolsResult::with_all_items(defs::all().iter().filter(|d| (now.mcp_run_code || !d.runs_code) && (now.mcp_calendar || !d.calendar)).map(tool).collect()))
    }

    async fn call_tool(&self, request: CallToolRequestParams, context: RequestContext<RoleServer>) -> Result<CallToolResponse, ErrorData> {
        let dirs = self.dirs.clone();
        let name: Cow<'static, str> = request.name;
        let args = request.arguments.map(Value::Object).unwrap_or(Value::Null);
        let client = context.client_info().map(|i| i.name).unwrap_or_default();
        let reply = tokio::task::spawn_blocking(move || answer_for(&dirs, &client, &name, args)).await;
        Ok(result(reply.unwrap_or_else(|_| Reply::error("NoteDeck could not finish this call."))).into())
    }
}

/// The right to work on the libraries without the app, for one process at a time: the check of a
/// file's version and its save must not be mixed with another client's.
pub struct Turn(File);

impl Turn {
    /// Waits for the others. The system gives the lock back if a process dies.
    pub fn take(config_dir: &Path) -> Result<Self, String> {
        let file = File::options().read(true).write(true).create(true).truncate(false).open(config_dir.join("mcp.lock"));
        let file = file.map_err(|e| format!("Cannot use NoteDeck's settings folder: {e}"))?;
        file.lock().map_err(|e| format!("Cannot wait for another AI client: {e}"))?;
        Ok(Turn(file))
    }

    pub fn pause<T>(&self, f: impl FnOnce() -> T) -> T {
        let _ = self.0.unlock();
        let done = f();
        let _ = self.0.lock();
        done
    }
}

/// The settings as they are now. If they can't be read, access is off: the copy from the last
/// good start may be from before the user switched it off.
fn settings(dirs: &AppDirs) -> Config {
    let file = dirs.config.join("config.json");
    for _ in 0..3 {
        if let Some(c) = std::fs::read(&file).ok().and_then(|b| serde_json::from_slice(&b).ok()) {
            return c;
        }
        std::thread::sleep(Duration::from_millis(50)); // it may just be being replaced
    }
    Config::default()
}

#[cfg(test)]
pub fn answer(dirs: &AppDirs, tool: &str, args: Value) -> Reply {
    answer_for(dirs, "", tool, args)
}

/// One call: the running app answers it, or this process when there is none.
fn answer_for(dirs: &AppDirs, client: &str, tool: &str, args: Value) -> Reply {
    // Read every time: the user can close a library at any moment.
    let config = settings(dirs);
    if !config.mcp_enabled {
        return Reply::error(OFF);
    }
    if spool::app_running(&spool::dir(&dirs.config)) {
        // Never go on without the app here: it may hold unsaved text.
        return link::ask(&dirs.config, tool, args, client).unwrap_or_else(Reply::error);
    }
    let turn = match Turn::take(&dirs.config) {
        Ok(t) => t,
        Err(e) => return Reply::error(e),
    };
    // It may have been a long wait.
    if spool::app_running(&spool::dir(&dirs.config)) {
        return link::ask(&dirs.config, tool, args, client).unwrap_or_else(Reply::error);
    }
    let state = AppState::with(settings(dirs), dirs);
    let _ = state.google_data.set(google::data_dir(dirs));
    // The databases are closed again with `state`: Windows can't move a folder while one is open.
    guarded(|| call(&Ctx::new(&state, HashSet::new(), None).with_turn(turn).with_client(client), tool, args))
}

/// A parser that panics on a strange file must not take the server or the app with it.
pub fn guarded(f: impl FnOnce() -> Reply) -> Reply {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or_else(|_| Reply::error("NoteDeck failed on this call. The file may be damaged."))
}
