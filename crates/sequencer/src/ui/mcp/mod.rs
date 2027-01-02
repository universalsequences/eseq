//! `metal_seq mcp`: eseq's agent tools over the Model Context Protocol, for
//! any MCP client (Claude Code, Codex, …) and as the test bench for the
//! in-app agent, which calls the same tools (bead eseq-maxc.7).
//!
//! One headless app (the `capture` boot: engine, project, UI runtime,
//! editor) lives for the whole session, so definitions, instances and
//! buffers persist between calls. The transport is JSON-RPC 2.0 over stdio,
//! one message per line; only `initialize`, `ping`, `tools/list` and
//! `tools/call` are served.
//!
//! `metal_seq mcp --attach` also attaches to the user's running eseq (see
//! [`attach`]): the live and project tools then act on that app, and the
//! rest stay with the headless one. The headless app needs the Metal capture
//! path, so off macOS there is none: only `--attach` runs there, and the
//! session has the attachment's tools alone.

mod attach;
mod stdio;
#[cfg(target_os = "macos")]
pub(crate) mod tools;

use std::io::{BufRead, Write};
use std::path::PathBuf;

use serde_json::{json, Value as Json};

use attach::Attached;

const USAGE: &str = "usage: metal_seq mcp [--project SAVED_PROJECT_JSON] [--attach [--pid PID]]";

#[derive(Debug, Default, PartialEq)]
pub(crate) struct McpArgs {
    project: Option<PathBuf>,
    /// Attach to the user's running eseq for the live and project tools.
    attach: bool,
    /// Which running eseq, when more than one has its live endpoint on.
    pid: Option<u32>,
}

impl McpArgs {
    pub(crate) fn parse_env() -> Result<Option<Self>, String> {
        Self::parse(std::env::args().skip(1))
    }

    fn parse(mut args: impl Iterator<Item = String>) -> Result<Option<Self>, String> {
        if args.next().as_deref() != Some("mcp") {
            return Ok(None);
        }
        let mut parsed = Self::default();
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "--project" => {
                    let path = args.next().ok_or("--project requires a saved project path")?;
                    parsed.project = Some(std::path::absolute(path).map_err(|error| error.to_string())?);
                }
                "--attach" => parsed.attach = true,
                "--pid" => {
                    let pid = args.next().ok_or("--pid requires the process id of a running eseq")?;
                    parsed.pid = Some(pid.parse().map_err(|_| format!("--pid: `{pid}` is not a process id"))?);
                }
                _ => return Err(USAGE.to_string()),
            }
        }
        if parsed.pid.is_some() && !parsed.attach {
            return Err(format!("--pid goes with --attach\n{USAGE}"));
        }
        Ok(Some(parsed))
    }
}

const PROTOCOL_VERSIONS: &[&str] = &[sequencer::agent::harness::mcp_client::MCP_PROTOCOL_VERSION, "2025-03-26", "2024-11-05"];

/// The session's own headless app, as the protocol uses it.
trait Headless {
    /// Its tools, as MCP lists them.
    fn list(&mut self) -> Vec<Json>;
    /// The MCP result of its tool `name`.
    fn call(&mut self, name: &str, arguments: &Json) -> Json;
}

/// The response to one message, or None for a notification. With `attached`,
/// the tools it serves are listed too, and called on it.
fn handle(headless: &mut dyn Headless, attached: Option<&Attached>, instructions: &str, message: &Json) -> Option<Json> {
    let id = message.get("id")?.clone();
    let Some(method) = message.get("method").and_then(Json::as_str) else {
        return Some(error_response(id, -32600, "invalid request: no method"));
    };
    let params = message.get("params").cloned().unwrap_or(Json::Null);
    let result = match method {
        "initialize" => {
            let requested = params.get("protocolVersion").and_then(Json::as_str);
            let version = requested
                .filter(|version| PROTOCOL_VERSIONS.contains(version))
                .unwrap_or(PROTOCOL_VERSIONS[0]);
            if let (Some(attached), Some(client)) = (attached, params["clientInfo"]["name"].as_str()) {
                attached.set_client(client);
            }
            json!({
                "protocolVersion": version,
                "capabilities": { "tools": { "listChanged": false } },
                "serverInfo": { "name": "eseq", "version": env!("CARGO_PKG_VERSION") },
                "instructions": instructions,
            })
        }
        "ping" => json!({}),
        "tools/list" => {
            let mut tools = headless.list();
            if let Some(attached) = attached {
                // Asked first: it is what tells which names are the app's.
                let theirs = attached.tools();
                tools.retain(|tool| !tool["name"].as_str().is_some_and(|name| attached.serves(name)));
                tools.extend(theirs);
            }
            json!({ "tools": tools })
        }
        "tools/call" => {
            let Some(name) = params.get("name").and_then(Json::as_str) else {
                return Some(error_response(id, -32602, "tools/call needs a tool name"));
            };
            let arguments = params.get("arguments").cloned().unwrap_or_else(|| json!({}));
            match attached.and_then(|attached| attached.call(name, &arguments)) {
                Some(result) => result,
                None => headless.call(name, &arguments),
            }
        }
        _ => return Some(error_response(id, -32601, &format!("method not found: {method}"))),
    };
    Some(json!({ "jsonrpc": "2.0", "id": id, "result": result }))
}

fn error_response(id: Json, code: i64, message: &str) -> Json {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

/// Serve the protocol: one JSON-RPC message per line of `input`, each
/// response a line of `out`, until `input` ends.
fn serve(
    headless: &mut dyn Headless,
    attached: Option<&Attached>,
    instructions: &str,
    input: impl BufRead,
    mut out: impl Write,
) -> std::io::Result<()> {
    for line in input.lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let response = match serde_json::from_str::<Json>(&line) {
            // A batch (protocol 2025-03-26) answers with an array of the
            // requests' responses.
            Ok(Json::Array(batch)) => {
                let responses: Vec<Json> =
                    batch.iter().filter_map(|message| handle(headless, attached, instructions, message)).collect();
                (!responses.is_empty()).then(|| Json::Array(responses))
            }
            Ok(message) => handle(headless, attached, instructions, &message),
            Err(error) => Some(error_response(Json::Null, -32700, &format!("parse error: {error}"))),
        };
        if let Some(response) = response {
            serde_json::to_writer(&mut out, &response)?;
            out.write_all(b"\n")?;
            out.flush()?;
        }
    }
    Ok(())
}

/// No headless app: what a session has where one cannot boot. Every tool is
/// the attachment's.
#[cfg_attr(target_os = "macos", allow(dead_code))]
struct NoHeadless;

impl Headless for NoHeadless {
    fn list(&mut self) -> Vec<Json> {
        Vec::new()
    }

    fn call(&mut self, name: &str, _arguments: &Json) -> Json {
        let text = format!("`{name}` is not a tool of this session: it has the running eseq's tools only.");
        json!({ "content": [{ "type": "text", "text": text }], "isError": true })
    }
}

/// Off macOS the session is the attachment alone.
#[cfg(not(target_os = "macos"))]
pub(crate) fn run(args: McpArgs) -> Result<(), Box<dyn std::error::Error>> {
    if !args.attach {
        return Err("metal_seq mcp boots a headless eseq on the Metal capture path, which is macOS-only for now. \
`metal_seq mcp --attach` runs here: it serves the tools of the eseq you have open."
            .into());
    }
    if args.project.is_some() {
        return Err("--project opens a project in the headless eseq, which is macOS-only for now. \
With --attach the tools act on the project open in your running eseq."
            .into());
    }
    let out = std::io::BufWriter::new(stdio::take_stdout()?);
    let attached = Attached::connect(args.pid)?;
    eprintln!("eseq mcp: ready");
    serve(&mut NoHeadless, Some(&attached), &attach::instructions(false), std::io::stdin().lock(), out)?;
    Ok(())
}

#[cfg(target_os = "macos")]
pub(crate) use server::run;

#[cfg(target_os = "macos")]
mod server {
    use std::io::BufWriter;

    use serde_json::Value as Json;

    use super::super::capture::{parse_capture_source, HeadlessSession};
    use super::{attach, serve, stdio, tools, Attached, Headless, McpArgs};

    const INSTRUCTIONS: &str = "These tools run against a live, headless eseq: a music \
sequencer whose UI, sequencers and extensions are written in eseqlisp, a small Lisp. The \
session keeps its state between calls.\n\
\n\
Before writing code, read `guide` (topic `sequencer` for sequencers, `eseqlisp` for the \
language). Never guess a name: find it with `apropos`, read it with `describe`, and read a \
module with `outline`, then `form_source` for the forms you need. To find where something \
is drawn, set or called, `search_source` searches every module's source.\n\
\n\
Your work lives on disk, in a Local module: start it with `create_module`, then add or \
replace one top-level form at a time with `define_form`, which writes the file and reloads \
the module (a failed reload restores the file and returns the errors). `eval` is for \
questions and experiments; nothing it defines is saved, and `write_module` replaces a whole \
file.\n\
\n\
Check your work here rather than as the guides describe for the command line: `new_instance` \
makes an instance of your kind; `simulate` runs its tick for a few bars and lists every hit \
(instead of asking the user to press Play); `capture` draws its panel and reports clipped, \
offscreen and overlapping widgets (instead of `eseq sequencer check`), and with `click` and \
`keys` it operates the panel so you can confirm an edit changed the document. Fix what they \
report before calling the work done.";

    impl Headless for HeadlessSession {
        fn list(&mut self) -> Vec<Json> {
            tools::list(self)
        }

        fn call(&mut self, name: &str, arguments: &Json) -> Json {
            tools::call(self, name, arguments).into_json()
        }
    }

    pub(crate) fn run(args: McpArgs) -> Result<(), Box<dyn std::error::Error>> {
        let out = BufWriter::new(stdio::take_stdout()?);
        // Before the headless boot: a missing app is reported at once.
        let attached = if args.attach { Some(Attached::connect(args.pid)?) } else { None };
        let (setup, project) = match &args.project {
            Some(path) => ("(capture-project)\n", format!("The session opened the project {}.", path.display())),
            None => (
                sequencer::authoring_kit::SEQUENCER_CHECK_PROJECT,
                "The session starts with four empty sampler tracks: Kick, Snare, Hat, Perc.".to_string(),
            ),
        };
        let instructions = match &attached {
            Some(_) => format!("{project}\n\n{INSTRUCTIONS}\n\n{}", attach::instructions(true)),
            None => format!("{project}\n\n{INSTRUCTIONS}"),
        };
        // Boot evaluates the setup source as if it lived at this path; the
        // file itself is never read.
        let script = std::env::temp_dir().join("eseq-mcp-setup.lisp");
        let parsed = parse_capture_source(setup)?;
        let mut session = HeadlessSession::boot(&script, &parsed, args.project.as_deref(), 0, false)?;
        tools::load_lisp_tools(&mut session);
        eprintln!("eseq mcp: ready");

        serve(&mut session, attached.as_ref(), &instructions, std::io::stdin().lock(), out)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A headless session with one tool of its own and one the app also has.
    struct Fake;

    impl Headless for Fake {
        fn list(&mut self) -> Vec<Json> {
            vec![json!({ "name": "eval" }), json!({ "name": "look" })]
        }

        fn call(&mut self, name: &str, _arguments: &Json) -> Json {
            json!({ "content": [{ "type": "text", "text": format!("headless {name}") }], "isError": false })
        }
    }

    fn request(method: &str, params: Json) -> Json {
        json!({ "jsonrpc": "2.0", "id": 7, "method": method, "params": params })
    }

    #[test]
    fn attach_and_pid_are_parsed_and_pid_needs_attach() {
        let parse = |args: &[&str]| McpArgs::parse(args.iter().map(|arg| arg.to_string()));
        assert_eq!(parse(&["capture"]), Ok(None));
        assert_eq!(parse(&["mcp"]), Ok(Some(McpArgs::default())));
        assert_eq!(parse(&["mcp", "--attach"]), Ok(Some(McpArgs { attach: true, ..McpArgs::default() })));
        assert_eq!(parse(&["mcp", "--attach", "--pid", "412"]), Ok(Some(McpArgs { attach: true, pid: Some(412), ..McpArgs::default() })));
        assert!(parse(&["mcp", "--pid", "412"]).unwrap_err().contains("--pid goes with --attach"));
        assert!(parse(&["mcp", "--attach", "--pid", "eseq"]).unwrap_err().contains("not a process id"));
        assert_eq!(parse(&["mcp", "--live"]), Err(USAGE.to_string()));
    }

    #[test]
    fn without_an_attachment_every_tool_is_the_headless_sessions() {
        let listed = handle(&mut Fake, None, "", &request("tools/list", Json::Null)).unwrap();
        assert_eq!(listed["result"]["tools"], json!([{ "name": "eval" }, { "name": "look" }]));
        let called = handle(&mut Fake, None, "", &request("tools/call", json!({ "name": "look" }))).unwrap();
        assert_eq!(called["result"]["content"][0]["text"], "headless look");
        assert_eq!(handle(&mut Fake, None, "", &json!({ "method": "notifications/initialized" })), None);
    }

    #[test]
    fn an_attachment_lists_and_serves_its_tools_ahead_of_the_headless_ones() {
        use crate::agent_pane::endpoint::Endpoint;
        use sequencer::agent::harness::{LiveAction, LiveHost};
        let dir = tempfile::tempdir().unwrap();
        let host: &'static LiveHost = Box::leak(Box::new(LiveHost::new()));
        let sockets = dir.path().join("sockets");
        let _endpoint = Endpoint::start_in(&sockets, host, PathBuf::new(), None).unwrap();
        let attached = Attached::connect_in(&sockets, None, PathBuf::new()).unwrap();

        let app = std::thread::spawn(move || {
            for _ in 0..2 {
                let call = loop {
                    if let Some(call) = host.take_requests().pop() {
                        break call;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(5));
                };
                assert!(!call.abandoned());
                let result = match &call.action {
                    LiveAction::LispTools => r#"[{"name":"find_sounds"}]"#,
                    LiveAction::Keep => "kept",
                    _ => panic!("the tool list, then keep_tried"),
                };
                call.reply(Ok(result.to_string()));
            }
        });

        let started = handle(&mut Fake, Some(&attached), "how", &request("initialize", json!({ "clientInfo": { "name": "claude-code" } }))).unwrap();
        assert_eq!(started["result"]["instructions"], "how");

        let listed = handle(&mut Fake, Some(&attached), "", &request("tools/list", Json::Null)).unwrap();
        let names: Vec<&str> = listed["result"]["tools"].as_array().unwrap().iter().filter_map(|tool| tool["name"].as_str()).collect();
        assert_eq!(names[0], "eval");
        assert_eq!(
            names.iter().filter(|name| **name == "look").count(),
            usize::from(cfg!(target_os = "macos")),
            "the app's look replaces the headless one, where the app has one"
        );
        assert!(names.contains(&"list_mixer") && names.contains(&"analyze_audio"));
        assert!(names.contains(&"find_sounds"), "the app's Lisp tools are listed too");

        let headless = handle(&mut Fake, Some(&attached), "", &request("tools/call", json!({ "name": "eval" }))).unwrap();
        assert_eq!(headless["result"]["content"][0]["text"], "headless eval");

        let live = handle(&mut Fake, Some(&attached), "", &request("tools/call", json!({ "name": "keep_tried" }))).unwrap();
        app.join().unwrap();
        assert_eq!(live["result"], json!({ "content": [{ "type": "text", "text": "kept" }], "isError": false }));
    }

    #[test]
    fn a_session_with_no_headless_app_serves_the_attachments_tools_alone() {
        use crate::agent_pane::endpoint::Endpoint;
        use sequencer::agent::harness::{LiveAction, LiveHost};
        let dir = tempfile::tempdir().unwrap();
        let host: &'static LiveHost = Box::leak(Box::new(LiveHost::new()));
        let sockets = dir.path().join("sockets");
        let _endpoint = Endpoint::start_in(&sockets, host, PathBuf::new(), None).unwrap();
        let attached = Attached::connect_in(&sockets, None, PathBuf::new()).unwrap();
        let app = std::thread::spawn(move || {
            for _ in 0..2 {
                let call = loop {
                    if let Some(call) = host.take_requests().pop() {
                        break call;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(5));
                };
                assert_eq!(call.client(), Some("codex"));
                let result = match &call.action {
                    LiveAction::LispTools => r#"[{"name":"set_tempo"}]"#,
                    LiveAction::Keep => "kept",
                    _ => panic!("the tool list, then keep_tried"),
                };
                call.reply(Ok(result.to_string()));
            }
        });

        let input = [
            request("initialize", json!({ "clientInfo": { "name": "Codex" } })),
            json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
            request("tools/list", Json::Null),
            request("tools/call", json!({ "name": "keep_tried" })),
            request("tools/call", json!({ "name": "eval", "arguments": { "code": "1" } })),
        ]
        .map(|message| message.to_string())
        .join("\n\n")
            + "\nnot json\n";
        let mut out = Vec::new();
        serve(&mut NoHeadless, Some(&attached), "how", input.as_bytes(), &mut out).unwrap();
        app.join().unwrap();

        let answers: Vec<Json> = String::from_utf8(out).unwrap().lines().map(|line| serde_json::from_str(line).unwrap()).collect();
        assert_eq!(answers.len(), 5, "a notification gets no answer");
        assert_eq!(answers[0]["result"]["instructions"], "how");
        let names: Vec<&str> = answers[1]["result"]["tools"].as_array().unwrap().iter().filter_map(|tool| tool["name"].as_str()).collect();
        assert!(names.contains(&"try") && names.contains(&"list_mixer") && names.contains(&"render_mix"), "{names:?}");
        assert!(names.contains(&"set_tempo"), "the app's Lisp tools are listed too");
        assert!(!names.contains(&"eval"), "no headless tools without a headless app");
        assert_eq!(answers[2]["result"], json!({ "content": [{ "type": "text", "text": "kept" }], "isError": false }));
        assert_eq!(answers[3]["result"]["isError"], true);
        assert!(answers[3]["result"]["content"][0]["text"].as_str().unwrap().contains("`eval` is not a tool of this session"));
        assert_eq!(answers[4]["error"]["code"], -32700);
    }
}
