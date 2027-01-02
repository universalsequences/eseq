//! `metal_seq mcp --attach`: the bridge's line to the user's running eseq.
//! The live and project tools go to that app over its live endpoint (see
//! `agent_pane::endpoint`); renders and audio analysis run here, in the
//! bridge, so a long render never holds the app; every other tool stays with
//! the bridge's headless session.
use std::cell::RefCell;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use sequencer::agent::harness::mcp_client::ToolResult;
use sequencer::agent::harness::{audio_tools, live, project_tools, LiveContext, LiveHost};
use serde_json::{json, Value as Json};

use crate::agent_pane::endpoint;

/// What an attached session's instructions add to the headless ones.
pub(crate) const INSTRUCTIONS: &str = "This session is also attached to the user's running \
eseq, the one they see and hear. The live tools (`look`, `read_buffer`, `view_state_live`, \
`try`, `keep_tried`, `edit_dsp`, `read_patch`, `edit_patch`, `read_ui`, `edit_ui`, …) and the \
project tools (`list_mixer`, `effect_params`, `set_volume`, `read_pattern`, `write_pattern`, \
`render_mix`, …) act on that app and its project, within the reach the user has set in the \
agent pane. Every other tool acts on this session's own headless copy, which the user never \
sees: use it to write and check modules, and the live tools to show or change what is on \
their screen.";

/// The endpoint socket of the one running eseq to attach to, connected:
/// app `pid`'s, or else the only one listening in `dir`.
fn find(dir: &Path, pid: Option<u32>) -> Result<UnixStream, String> {
    const TURN_ON: &str = "in eseq, turn on `eseq.agent-pane/live-endpoint` (Customize), then start this again";
    if let Some(pid) = pid {
        return UnixStream::connect(dir.join(format!("{pid}.sock")))
            .map_err(|error| format!("Cannot reach the live endpoint of eseq {pid} ({error}): is it running? If it is, {TURN_ON}."));
    }
    let mut listening: Vec<(u32, UnixStream)> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            let pid = path.file_name()?.to_str()?.strip_suffix(".sock")?.parse().ok()?;
            Some((pid, UnixStream::connect(path).ok()?))
        })
        .collect();
    listening.sort_by_key(|(pid, _)| *pid);
    match listening.len() {
        0 => Err(format!("No running eseq has its live endpoint on: {TURN_ON}.")),
        1 => Ok(listening.remove(0).1),
        _ => {
            let pids: Vec<String> = listening.iter().map(|(pid, _)| pid.to_string()).collect();
            Err(format!("More than one eseq has its live endpoint on: name one with --pid ({}).", pids.join(", ")))
        }
    }
}

/// The line to the app: one call at a time.
struct Line {
    writer: UnixStream,
    reader: BufReader<UnixStream>,
    next_id: u64,
    client: String,
}

impl Line {
    /// Make call `tool` on the app and wait for its answer.
    fn call(&mut self, tool: &str, input: &Json) -> ToolResult {
        self.request(tool, input).unwrap_or_else(|why| {
            ToolResult::error(format!("{why} Is eseq still running with its live endpoint on? Restart this server to attach again."))
        })
    }

    fn request(&mut self, tool: &str, input: &Json) -> Result<ToolResult, String> {
        self.next_id += 1;
        let id = self.next_id;
        let request = json!({ "id": id, "client": self.client, "tool": tool, "input": input });
        serde_json::to_writer(&mut self.writer, &request).map_err(|error| format!("Could not send the call to eseq: {error}."))?;
        self.writer.write_all(b"\n").map_err(|error| format!("Could not send the call to eseq: {error}."))?;
        let mut line = String::new();
        match self.reader.read_line(&mut line) {
            Ok(0) => return Err("eseq closed the live endpoint.".to_string()),
            Ok(_) => {}
            Err(error) => return Err(format!("Lost the answer from eseq: {error}.")),
        }
        let response: Json = serde_json::from_str(&line).map_err(|error| format!("eseq's answer could not be read: {error}."))?;
        if let Some(error) = response["error"].as_str() {
            return Ok(ToolResult::error(error));
        }
        if response["id"] != id {
            return Err("eseq answered a different call.".to_string());
        }
        let result = &response["result"];
        Ok(ToolResult {
            content: result["content"].as_array().cloned().unwrap_or_default(),
            is_error: result["is_error"].as_bool().unwrap_or(false),
            images: Vec::new(),
        })
    }
}

/// What the tools that run in the bridge keep: its renders.
struct Local {
    host: LiveHost,
    cancel: AtomicBool,
    renders_dir: PathBuf,
}

impl LiveContext for Local {
    fn host(&self) -> &LiveHost {
        &self.host
    }

    fn cancel(&self) -> &AtomicBool {
        &self.cancel
    }

    fn renders_dir(&self) -> PathBuf {
        self.renders_dir.clone()
    }

    fn changed(&self) {}
}

/// Remove the render folders in `root` that bridges no longer running left.
fn clear_stale_renders(root: &Path) {
    for entry in std::fs::read_dir(root).into_iter().flatten().flatten() {
        let pid = entry.file_name().to_str().and_then(|name| name.parse::<i32>().ok());
        // Signal 0 only asks whether the process is there.
        let gone = pid.is_some_and(|pid| unsafe { libc::kill(pid, 0) } != 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH));
        if gone {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

/// A tool definition as MCP lists it, from its Messages API form.
fn mcp_tool(tool: &Json) -> Json {
    json!({ "name": tool["name"], "description": tool["description"], "inputSchema": tool["input_schema"] })
}

/// A tool result as MCP returns it, from its Messages API form.
fn mcp_result(result: ToolResult) -> Json {
    let content: Vec<Json> = result
        .content
        .iter()
        .map(|block| match block["type"].as_str() {
            Some("image") => json!({ "type": "image", "mimeType": block["source"]["media_type"], "data": block["source"]["data"] }),
            _ => block.clone(),
        })
        .collect();
    json!({ "content": content, "isError": result.is_error })
}

/// The bridge's attachment to one running eseq.
pub(crate) struct Attached {
    line: RefCell<Line>,
    local: Local,
}

impl Attached {
    /// Attach to the running eseq `pid`, or to the only one with its live
    /// endpoint on.
    pub(crate) fn connect(pid: Option<u32>) -> Result<Self, String> {
        let renders = sequencer::app_paths::app_paths().user_data_root().join("agent").join("attach-renders");
        clear_stale_renders(&renders);
        Self::connect_in(&endpoint::socket_directory(), pid, renders.join(std::process::id().to_string()))
    }

    pub(crate) fn connect_in(dir: &Path, pid: Option<u32>, renders_dir: PathBuf) -> Result<Self, String> {
        let writer = find(dir, pid)?;
        let reader = BufReader::new(writer.try_clone().map_err(|error| error.to_string())?);
        Ok(Self {
            line: RefCell::new(Line { writer, reader, next_id: 0, client: "mcp".to_string() }),
            local: Local { host: LiveHost::new(), cancel: AtomicBool::new(false), renders_dir },
        })
    }

    /// Name the MCP client, as its `initialize` gave it, on every call.
    pub(crate) fn set_client(&self, name: &str) {
        self.line.borrow_mut().client = name.to_string();
    }

    /// Whether `name` is a tool this attachment serves, not the headless
    /// session.
    pub(crate) fn serves(name: &str) -> bool {
        live::is_live_tool(name) || project_tools::is_project_tool(name) || audio_tools::is_audio_tool(name)
    }

    /// The tools this attachment adds, as MCP lists them.
    pub(crate) fn tools() -> Vec<Json> {
        live::tools().iter().chain(&project_tools::tools()).chain(&audio_tools::tools()).map(mcp_tool).collect()
    }

    /// The MCP result of tool `name`; None when the headless session serves
    /// it.
    pub(crate) fn call(&self, name: &str, input: &Json) -> Option<Json> {
        if !Self::serves(name) {
            return None;
        }
        if audio_tools::is_audio_tool(name) {
            return Some(mcp_result(audio_tools::call(name, input)));
        }
        // The app writes the project out; the render runs here.
        let snapshot = |dir: &Path| {
            let mut asked = input.clone();
            asked["dir"] = json!(dir);
            self.line.borrow_mut().call(project_tools::SNAPSHOT_TOOL, &asked)
        };
        let result = project_tools::call_render(&self.local, name, input, &snapshot)
            .unwrap_or_else(|| self.line.borrow_mut().call(name, input));
        Some(mcp_result(result))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_pane::endpoint::Endpoint;
    use sequencer::agent::harness::{LiveAction, ProjectAction};
    use std::time::Duration;

    /// A running app's endpoint, on a host and in a folder of its own.
    fn app() -> (Endpoint, &'static LiveHost, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let host: &'static LiveHost = Box::leak(Box::new(LiveHost::new()));
        let endpoint = Endpoint::start_in(&dir.path().join("sockets"), host, dir.path().join("renders"), None).unwrap();
        (endpoint, host, dir)
    }

    /// The app's UI thread, for one call: answer it with `answer`.
    fn serve(host: &'static LiveHost, answer: impl FnOnce(&LiveAction) -> Result<String, String> + Send + 'static) -> std::thread::JoinHandle<()> {
        std::thread::spawn(move || loop {
            if let Some(request) = host.take_requests().pop() {
                assert!(!request.abandoned());
                let result = answer(&request.action);
                request.reply(result);
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        })
    }

    #[test]
    fn live_and_project_tools_go_to_the_app_and_the_rest_stay_headless() {
        let (endpoint, host, dir) = app();
        let sockets = endpoint.path().parent().unwrap().to_path_buf();
        let attached = Attached::connect_in(&sockets, None, dir.path().join("bridge")).unwrap();
        attached.set_client("claude-code");

        assert_eq!(attached.call("eval", &json!({ "code": "1" })), None, "authoring tools are the headless session's");
        assert!(!Attached::serves("capture") && Attached::serves("look") && Attached::serves("render_mix") && Attached::serves("analyze_audio"));

        let serving = serve(host, |action| {
            let LiveAction::ReadBuffer { buffer, .. } = action else { panic!("a read_buffer") };
            Ok(format!("text of {buffer}"))
        });
        let result = attached.call("read_buffer", &json!({ "buffer": "*scratch*" })).unwrap();
        serving.join().unwrap();
        assert_eq!(result, json!({ "content": [{ "type": "text", "text": "text of *scratch*" }], "isError": false }));

        let serving = serve(host, |action| {
            assert!(matches!(action, LiveAction::Project(ProjectAction::Mixer)));
            Ok(json!({ "tracks": [] }).to_string())
        });
        let result = attached.call("list_mixer", &json!({})).unwrap();
        serving.join().unwrap();
        assert_eq!(result["isError"], false);

        // A tool's own refusal comes back as its result.
        let refused = attached.call("read_buffer", &json!({})).unwrap();
        assert_eq!(refused["isError"], true);

        // The app quits: the next call says so rather than hanging.
        drop(endpoint);
        let lost = attached.call("list_mixer", &json!({})).unwrap();
        assert_eq!(lost["isError"], true);
        assert!(lost["content"][0]["text"].as_str().unwrap().contains("Restart this server"), "{lost}");
    }

    #[test]
    fn a_render_asks_the_app_for_a_snapshot_and_runs_in_the_bridge() {
        let (endpoint, host, dir) = app();
        let sockets = endpoint.path().parent().unwrap().to_path_buf();
        let renders = dir.path().join("bridge");
        let attached = Attached::connect_in(&sockets, None, renders.clone()).unwrap();
        let asked_in = renders.clone();
        let serving = serve(host, move |action| {
            let LiveAction::Project(ProjectAction::Snapshot { dir, section }) = action else { panic!("a snapshot") };
            assert!(dir.starts_with(&asked_in) && dir.is_dir(), "the bridge made {}", dir.display());
            assert_eq!(*section, sequencer::agent::harness::RenderSection::Scene { bars: 2.0 });
            Err("no project here".to_string())
        });
        let result = attached.call("render_mix", &json!({ "section": "scene", "bars": 2 })).unwrap();
        serving.join().unwrap();
        assert_eq!(result["isError"], true);
        assert_eq!(result["content"][0]["text"], "no project here");
        // Nothing was rendered, so the bridge has nothing to read bands from.
        let bands = attached.call("render_bands", &json!({ "track": 1 })).unwrap();
        assert_eq!(bands["isError"], true);
        assert!(host.take_requests().is_empty(), "render_bands reads the bridge's own renders");
    }

    #[test]
    fn attaching_needs_exactly_one_endpoint_or_a_pid() {
        let dir = tempfile::tempdir().unwrap();
        let sockets = dir.path().join("sockets");
        let none = Attached::connect_in(&sockets, None, PathBuf::new()).err().unwrap();
        assert!(none.contains("No running eseq has its live endpoint on"), "{none}");

        let host: &'static LiveHost = Box::leak(Box::new(LiveHost::new()));
        let endpoint = Endpoint::start_in(&sockets, host, PathBuf::new(), None).unwrap();
        let pid = std::process::id();
        assert!(Attached::connect_in(&sockets, None, PathBuf::new()).is_ok());
        assert!(Attached::connect_in(&sockets, Some(pid), PathBuf::new()).is_ok());
        let missing = Attached::connect_in(&sockets, Some(1), PathBuf::new()).err().unwrap();
        assert!(missing.contains("eseq 1"), "{missing}");

        // A second app's endpoint beside it.
        let other = sockets.join("1.sock");
        let _second = crate::private_socket::bind(&sockets, &other, "live").unwrap();
        let two = Attached::connect_in(&sockets, None, PathBuf::new()).err().unwrap();
        assert!(two.contains("--pid") && two.contains(&format!("1, {pid}")), "{two}");
        assert!(Attached::connect_in(&sockets, Some(pid), PathBuf::new()).is_ok());
        drop(endpoint);
    }

    #[test]
    fn tools_and_results_take_their_mcp_form() {
        let tools = Attached::tools();
        assert!(tools.iter().all(|tool| tool["name"].is_string() && tool["inputSchema"]["type"] == "object" && tool.get("input_schema").is_none()));
        let mut names: Vec<&str> = tools.iter().filter_map(|tool| tool["name"].as_str()).collect();
        assert!(names.iter().all(|name| Attached::serves(name)), "every listed tool is served");
        assert!(!names.contains(&project_tools::SNAPSHOT_TOOL));
        let listed = names.len();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), listed, "no tool is listed twice");

        let result = ToolResult::ok("seen").with_png(vec![1, 2, 3]);
        let mcp = mcp_result(result);
        assert_eq!(mcp["content"][0], json!({ "type": "image", "mimeType": "image/png", "data": "AQID" }));
        assert_eq!(mcp["content"][1], json!({ "type": "text", "text": "seen" }));
    }

    #[test]
    fn stale_render_folders_are_cleared_and_live_ones_kept() {
        let dir = tempfile::tempdir().unwrap();
        let mine = dir.path().join(std::process::id().to_string());
        // No process has the largest pid Linux and macOS allow.
        let stale = dir.path().join("99999999");
        let other = dir.path().join("notes");
        for folder in [&mine, &stale, &other] {
            std::fs::create_dir_all(folder).unwrap();
        }
        clear_stale_renders(dir.path());
        assert!(mine.exists() && other.exists() && !stale.exists());
    }
}
