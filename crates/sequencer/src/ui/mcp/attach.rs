//! `metal_seq mcp --attach`: the bridge's line to the user's running eseq.
//! The live and project tools, and the Lisp agent tools the app has
//! registered, go to that app over its live endpoint (see
//! `agent_pane::endpoint`); renders and audio analysis run here, in the
//! bridge, so a long render never holds the app; every other tool stays with
//! the bridge's headless session, where it has one (macOS).
use std::cell::RefCell;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use sequencer::agent::harness::mcp_client::ToolResult;
use sequencer::agent::harness::{audio_tools, live, project_tools, LiveContext, LiveHost};
use serde_json::{json, Value as Json};

use crate::agent_pane::endpoint;

/// The live tools that draw the app's window to an image, which only the
/// macOS app can do yet.
fn draws_the_window(name: &str) -> bool {
    name == live::LOOK_TOOL || name == live::WHAT_DRAWS_LIVE_TOOL
}

/// Whether the running app can serve the tools that draw its window: it is
/// on this machine, so it was built for the same system as this bridge.
const APP_DRAWS_ITS_WINDOW: bool = cfg!(target_os = "macos");

/// What an attached session is told: added to the headless session's
/// instructions with `headless`, or the whole of them without one.
pub(crate) fn instructions(headless: bool) -> String {
    instructions_for(headless, APP_DRAWS_ITS_WINDOW)
}

fn instructions_for(headless: bool, window: bool) -> String {
    let look = if window { "`look`, " } else { "" };
    let tools = format!(
        "The live tools ({look}`read_buffer`, `view_state_live`, `try`, `keep_tried`, `edit_dsp`, \
`read_patch`, `edit_patch`, `read_ui`, `edit_ui`, …) and the project tools (`list_mixer`, \
`effect_params`, `set_volume`, `read_pattern`, `write_pattern`, `render_mix`, …) act on that \
app and its project, within the reach the user has set in the agent pane. So do the app's \
own agent tools, which its packages can add to: `track_names`, `find_sounds` and \
`add_sound_track` (find a preset by tag and add a track playing it), `set_tempo`, and \
`module_kinds` and `add_module` (add a sequencer such as jaki or spores)."
    );
    if headless {
        format!(
            "This session is also attached to the user's running eseq, the one they see and \
hear. {tools} Every other tool acts on this session's own headless copy, which the user never \
sees: use it to write and check modules, and the live tools to show or change what is on \
their screen."
        )
    } else {
        format!(
            "These tools act on the user's running eseq, the one they see and hear: a music \
sequencer whose UI, sequencers and extensions are written in eseqlisp, a small Lisp. {tools} \
This server has no headless copy of eseq on this system, so the tools that write and check \
modules away from the user's app (`eval`, `define_form`, `capture`, …) are not offered, and \
neither are the tools that take an image of the window."
        )
    }
}

/// The endpoint socket of the one running eseq to attach to, connected:
/// app `pid`'s, or else the only one listening in `dir`.
fn find(dir: &Path, pid: Option<u32>) -> Result<UnixStream, String> {
    const TURN_ON: &str = "in eseq, turn on `eseq.agent-pane/live-endpoint` (Customize), then start this again";
    // Only a folder that is this user's alone holds this user's apps: in a
    // shared temporary directory anyone could have made this one, and be
    // listening in it.
    if std::fs::symlink_metadata(dir).is_ok() {
        crate::private_socket::check_private(dir, "live").map_err(|error| {
            format!("Not attaching: {} is not a folder only you can use ({error}). Remove it, then turn the endpoint on in eseq again.", dir.display())
        })?;
    }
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
    /// The names of the app's Lisp agent tools, once asked for.
    lisp_tools: RefCell<Option<Vec<String>>>,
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
            lisp_tools: RefCell::new(None),
        })
    }

    /// Name the MCP client, as its `initialize` gave it, on every call.
    pub(crate) fn set_client(&self, name: &str) {
        self.line.borrow_mut().client = name.to_string();
    }

    /// Whether `name` is one of the attachment's own tools, whatever the
    /// app has registered.
    fn built_in(name: &str) -> bool {
        live::is_live_tool(name) || project_tools::is_project_tool(name) || audio_tools::is_audio_tool(name)
    }

    /// Whether `name` is a tool this attachment serves, not the headless
    /// session: one of its own, or one of the app's Lisp agent tools.
    pub(crate) fn serves(&self, name: &str) -> bool {
        Self::built_in(name) || self.lisp_tool_names().iter().any(|known| known == name)
    }

    /// The tools this attachment adds, as MCP lists them: its own, then the
    /// app's Lisp agent tools as they are now.
    pub(crate) fn tools(&self) -> Vec<Json> {
        let lisp = self.ask_lisp_tools();
        let mut tools = Self::tools_for(APP_DRAWS_ITS_WINDOW);
        tools.extend(lisp.iter().map(mcp_tool));
        tools
    }

    /// Ask the app for its Lisp agent tools and note their names. An app
    /// that does not answer, or a tool named like one of the attachment's
    /// own, adds nothing.
    fn ask_lisp_tools(&self) -> Vec<Json> {
        let answer = self.line.borrow_mut().call(live::LISP_TOOLS_TOOL, &json!({}));
        let text = answer.content.iter().find_map(|block| block["text"].as_str()).unwrap_or_default();
        let tools: Vec<Json> = if answer.is_error { Vec::new() } else { serde_json::from_str(text).unwrap_or_default() };
        let tools: Vec<Json> = tools.into_iter().filter(|tool| tool["name"].as_str().is_some_and(|name| !Self::built_in(name))).collect();
        *self.lisp_tools.borrow_mut() = Some(tools.iter().filter_map(|tool| tool["name"].as_str().map(str::to_string)).collect());
        tools
    }

    /// The names of the app's Lisp agent tools, asked for once if no list
    /// was made yet.
    fn lisp_tool_names(&self) -> Vec<String> {
        if self.lisp_tools.borrow().is_none() {
            self.ask_lisp_tools();
        }
        self.lisp_tools.borrow().clone().unwrap_or_default()
    }

    /// Those tools, with the ones that draw the app's window only when the
    /// app can (`window`).
    fn tools_for(window: bool) -> Vec<Json> {
        live::tools()
            .iter()
            .chain(&project_tools::tools())
            .chain(&audio_tools::tools())
            .filter(|tool| window || !tool["name"].as_str().is_some_and(draws_the_window))
            .map(mcp_tool)
            .collect()
    }

    /// The MCP result of tool `name`; None when the headless session serves
    /// it.
    pub(crate) fn call(&self, name: &str, input: &Json) -> Option<Json> {
        if !self.serves(name) {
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

    /// The tools `attached` lists when the app's Lisp registry answers `lisp`.
    fn listed(attached: &Attached, host: &'static LiveHost, lisp: Result<&'static str, &'static str>) -> Vec<String> {
        let serving = serve(host, move |action| {
            assert!(matches!(action, LiveAction::LispTools));
            lisp.map(str::to_string).map_err(str::to_string)
        });
        let tools = attached.tools();
        serving.join().unwrap();
        tools.iter().filter_map(|tool| tool["name"].as_str().map(str::to_string)).collect()
    }

    #[test]
    fn the_apps_lisp_tools_are_listed_and_called_on_the_app() {
        let (endpoint, host, dir) = app();
        let sockets = endpoint.path().parent().unwrap().to_path_buf();
        let attached = Attached::connect_in(&sockets, None, dir.path().join("bridge")).unwrap();
        let lisp = r#"[{"name":"find_sounds","description":"Find.","input_schema":{"type":"object"}},{"name":"look"},{"description":"nameless"}]"#;
        let names = listed(&attached, host, Ok(lisp));
        assert_eq!(names.iter().filter(|name| *name == "find_sounds").count(), 1);
        assert_eq!(names.iter().filter(|name| *name == "look").count(), usize::from(APP_DRAWS_ITS_WINDOW), "a Lisp tool cannot take a built-in name");
        assert_eq!(names.len(), Attached::tools_for(APP_DRAWS_ITS_WINDOW).len() + 1);
        assert!(attached.serves("find_sounds") && !attached.serves("eval"));

        let serving = serve(host, |action| {
            let LiveAction::LispTool { name, input } = action else { panic!("a Lisp tool call") };
            Ok(format!("{name} {}", input["all"]))
        });
        let result = attached.call("find_sounds", &json!({ "all": "role:bass" })).unwrap();
        serving.join().unwrap();
        assert_eq!(result["content"][0]["text"], "find_sounds \"role:bass\"");

        // The list is the app's as it is now: a tool it dropped is no longer served.
        assert!(!listed(&attached, host, Ok("[]")).contains(&"find_sounds".to_string()));
        assert_eq!(attached.call("find_sounds", &json!({})), None);
        // An app that cannot list them leaves the attachment's own.
        assert_eq!(listed(&attached, host, Err("no registry")).len(), Attached::tools_for(APP_DRAWS_ITS_WINDOW).len());
        drop(endpoint);
    }

    #[test]
    fn live_and_project_tools_go_to_the_app_and_the_rest_stay_headless() {
        let (endpoint, host, dir) = app();
        let sockets = endpoint.path().parent().unwrap().to_path_buf();
        let attached = Attached::connect_in(&sockets, None, dir.path().join("bridge")).unwrap();
        attached.set_client("claude-code");

        listed(&attached, host, Ok("[]"));
        assert_eq!(attached.call("eval", &json!({ "code": "1" })), None, "authoring tools are the headless session's");
        assert!(!attached.serves("capture") && attached.serves("look") && attached.serves("render_mix") && attached.serves("analyze_audio"));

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

        // A folder others can enter may hold anyone's socket: it is refused,
        // with or without a pid, and so is a link to a folder.
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&sockets, std::fs::Permissions::from_mode(0o755)).unwrap();
        for pid in [None, Some(pid)] {
            let open = Attached::connect_in(&sockets, pid, PathBuf::new()).err().unwrap();
            assert!(open.contains("Not attaching") && open.contains("private"), "{open}");
        }
        std::fs::set_permissions(&sockets, std::fs::Permissions::from_mode(0o700)).unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&sockets, &link).unwrap();
        assert!(Attached::connect_in(&link, None, PathBuf::new()).err().unwrap().contains("Not attaching"));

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
        let tools = Attached::tools_for(true);
        assert!(tools.iter().all(|tool| tool["name"].is_string() && tool["inputSchema"]["type"] == "object" && tool.get("input_schema").is_none()));
        let mut names: Vec<&str> = tools.iter().filter_map(|tool| tool["name"].as_str()).collect();
        assert!(names.iter().all(|name| Attached::built_in(name)), "every listed tool is served");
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

    #[test]
    fn the_tools_that_draw_the_window_are_offered_only_where_the_app_can() {
        let names = |window| -> Vec<String> {
            Attached::tools_for(window).iter().filter_map(|tool| tool["name"].as_str().map(str::to_string)).collect()
        };
        let (with, without) = (names(true), names(false));
        assert!(with.iter().any(|name| name == "look") && with.iter().any(|name| name == "what_draws_live"));
        assert!(!without.iter().any(|name| name == "look" || name == "what_draws_live"), "{without:?}");
        assert_eq!(with.len(), without.len() + 2);
        assert!(without.iter().any(|name| name == "read_buffer") && without.iter().any(|name| name == "render_mix"));

        assert!(instructions_for(true, true).contains("`look`") && instructions_for(true, true).contains("headless copy, which"));
        let alone = instructions_for(false, false);
        assert!(!alone.contains("`look`") && alone.contains("no headless copy") && alone.contains("`try`"), "{alone}");
    }
}
