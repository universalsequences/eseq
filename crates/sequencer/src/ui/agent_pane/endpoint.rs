//! The live endpoint: a private Unix socket through which another process of
//! this user makes the agent's live and project tool calls on the running
//! app. One JSON line per call: `{id, client, tool, input}` in, `{id, result}`
//! out, or `{id, error}` for a line that is not a call. The calls go on the
//! process's live host, which the UI thread drains every frame, as the pane's
//! own do, under the name the client gave: what it tries and changes is kept
//! apart from the pane's agent's. Nothing listens until the user sets
//! [`OPTION`].
use std::collections::HashMap;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use eseqlisp::backend::EventLoopWaker;
use eseqlisp::vm::Value;
use eseqlisp::{Editor, HostEvent};
use sequencer::agent::harness::{call_live_tool, client_key, live_host, project_tools, LiveContext, LiveHost, SessionConfig};
use serde_json::{json, Value as Json};

use crate::private_socket;

/// The `defcustom` (in ui/agent-pane.lisp) that turns the endpoint on.
pub(crate) const OPTION: &str = "eseq.agent-pane/live-endpoint";

/// The longest request line: an `edit_ui` carries a whole ui.lisp.
const MAX_LINE: u64 = 1 << 20;

/// How many clients may be connected at once.
const MAX_CLIENTS: usize = 8;

/// How long a client may take to read an answer before it is dropped.
const WRITE_TIMEOUT: Duration = Duration::from_secs(5);

/// The clients connected now, so that stopping can hang up on them.
type Clients = Arc<Mutex<HashMap<u64, UnixStream>>>;

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// This user's folder for live endpoints; the app's is `<pid>.sock` in it.
/// Off macOS it is in the user's runtime folder when the system gives one
/// (`XDG_RUNTIME_DIR`), where no other user can make entries; the temporary
/// directory there is shared by every user.
pub(crate) fn socket_directory() -> PathBuf {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from);
    socket_directory_in(runtime.filter(|_| cfg!(not(target_os = "macos"))))
}

fn socket_directory_in(runtime: Option<PathBuf>) -> PathBuf {
    match runtime.filter(|dir| dir.is_absolute() && dir.is_dir()) {
        Some(runtime) => runtime.join("eseq-live"),
        None => private_socket::directory("eseq-live"),
    }
}

/// Whoever is on the other end of the socket, as the tools see them.
struct Caller {
    host: &'static LiveHost,
    /// Set when the endpoint stops: calls still waiting give up.
    stop: Arc<AtomicBool>,
    renders_dir: PathBuf,
}

/// A caller making one call, under the name it gave.
struct Named<'a> {
    caller: &'a Caller,
    client: String,
}

impl LiveContext for Named<'_> {
    fn host(&self) -> &LiveHost {
        self.caller.host
    }

    fn cancel(&self) -> &AtomicBool {
        &self.caller.stop
    }

    fn renders_dir(&self) -> PathBuf {
        self.caller.renders_dir.clone()
    }

    fn client(&self) -> Option<&str> {
        Some(&self.client)
    }

    fn changed(&self) {
        // The pane lists the renders and mix changes the host keeps.
        super::refresh();
    }
}

/// The answer to one request line.
fn answer(line: &[u8], caller: &Caller) -> Json {
    let request: Json = match serde_json::from_slice(line) {
        Ok(request) => request,
        Err(error) => return json!({ "id": null, "error": format!("the request is not JSON: {error}") }),
    };
    let id = request.get("id").cloned().unwrap_or(Json::Null);
    let fail = |why: String| json!({ "id": id, "error": why });
    if !request.is_object() {
        return fail("a request is an object: {id, client, tool, input}".to_string());
    }
    let Some(tool) = request["tool"].as_str() else {
        return fail("`tool` is required".to_string());
    };
    if !(request["client"].is_null() || request["client"].is_string()) {
        return fail("`client` is a string".to_string());
    }
    let input = match &request["input"] {
        Json::Null => json!({}),
        input if input.is_object() => input.clone(),
        _ => return fail("`input` is an object".to_string()),
    };
    if caller.stop.load(Ordering::Relaxed) {
        return fail("the live endpoint was turned off".to_string());
    }
    // A render's files belong to whoever renders: the attached server asks
    // for a snapshot and renders in its own folder, never in the pane's.
    if [project_tools::RENDER_MIX_TOOL, project_tools::RENDER_BANDS_TOOL].contains(&tool) {
        return fail(format!("`{tool}` does not run over the socket: ask for `{}` and render it yourself", project_tools::SNAPSHOT_TOOL));
    }
    let named = Named { caller, client: client_key(request["client"].as_str().unwrap_or_default()) };
    // Any other name is one of the app's Lisp agent tools, or the app says
    // it is not.
    let result = call_live_tool(&named, tool, &input)
        .unwrap_or_else(|| sequencer::agent::harness::live::call_lisp_tool(&named, tool, &input));
    json!({ "id": id, "result": { "content": result.content, "is_error": result.is_error } })
}

fn respond(stream: &mut UnixStream, response: &Json) -> io::Result<()> {
    serde_json::to_writer(&mut *stream, response)?;
    stream.write_all(b"\n")
}

/// Answer `stream`'s requests, one line at a time, until it hangs up.
fn serve(mut stream: UnixStream, caller: &Caller) {
    let _ = stream.set_write_timeout(Some(WRITE_TIMEOUT));
    let Ok(reading) = stream.try_clone() else { return };
    let mut reader = BufReader::new(reading);
    loop {
        let mut line = Vec::new();
        match (&mut reader).take(MAX_LINE + 1).read_until(b'\n', &mut line) {
            Ok(0) | Err(_) => return,
            Ok(_) => {}
        }
        if line.len() as u64 > MAX_LINE {
            let _ = respond(&mut stream, &json!({ "id": null, "error": "the request is too large" }));
            return;
        }
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        if respond(&mut stream, &answer(&line, caller)).is_err() {
            return;
        }
    }
}

/// The listening endpoint; dropping it hangs up and removes the socket.
pub(crate) struct Endpoint {
    path: PathBuf,
    host: &'static LiveHost,
    stop: Arc<AtomicBool>,
    clients: Clients,
    listener: Option<std::thread::JoinHandle<()>>,
}

impl Endpoint {
    /// Listen for this app: `<pid>.sock` in [`socket_directory`], serving
    /// the process's live host. `waker` ends the event loop's idle wait
    /// when a call is queued.
    pub(crate) fn start(waker: Option<EventLoopWaker>) -> io::Result<Self> {
        let state_dir = sequencer::app_paths::app_paths().user_data_root().join("agent");
        let renders_dir = SessionConfig::for_this_app(state_dir).map_err(io::Error::other)?.renders_dir();
        let wake = waker.map(|waker| Box::new(move || {
            waker.wake();
        }) as Box<dyn Fn() + Send + Sync>);
        Self::start_in(&socket_directory(), live_host(), renders_dir, wake)
    }

    pub(crate) fn start_in(
        dir: &Path,
        host: &'static LiveHost,
        renders_dir: PathBuf,
        wake: Option<Box<dyn Fn() + Send + Sync>>,
    ) -> io::Result<Self> {
        let path = dir.join(format!("{}.sock", std::process::id()));
        let socket = private_socket::bind(dir, &path, "live")?;
        let stop = Arc::new(AtomicBool::new(false));
        let clients = Clients::default();
        let listener = {
            let (stop, clients) = (Arc::clone(&stop), Arc::clone(&clients));
            std::thread::Builder::new().name("agent-live-endpoint".into()).spawn(move || {
                accept(&socket, host, &stop, &clients, &renders_dir);
            })
        };
        let listener = match listener {
            Ok(listener) => listener,
            Err(error) => {
                let _ = std::fs::remove_file(&path);
                return Err(error);
            }
        };
        host.set_waker(wake);
        Ok(Self { path, host, stop, clients, listener: Some(listener) })
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }
}

/// Accept clients until `stop`, each served on a thread of its own.
fn accept(socket: &UnixListener, host: &'static LiveHost, stop: &Arc<AtomicBool>, clients: &Clients, renders_dir: &Path) {
    let mut next = 0u64;
    for connection in socket.incoming() {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        let Ok(mut stream) = connection else {
            // Out of descriptors, say: do not spin on the error.
            std::thread::sleep(Duration::from_millis(100));
            continue;
        };
        let Ok(held) = stream.try_clone() else { continue };
        let id = next;
        next += 1;
        {
            let mut open = lock(clients);
            if open.len() >= MAX_CLIENTS {
                let _ = stream.set_write_timeout(Some(WRITE_TIMEOUT));
                let _ = respond(&mut stream, &json!({ "id": null, "error": "too many clients are connected" }));
                continue;
            }
            open.insert(id, held);
            // Stopping hangs up on the clients it finds here; one that
            // arrived as it did is turned away now, under the same lock.
            if stop.load(Ordering::Relaxed) {
                open.remove(&id);
                let _ = stream.shutdown(std::net::Shutdown::Both);
                break;
            }
        }
        let caller = Caller { host, stop: Arc::clone(stop), renders_dir: renders_dir.to_path_buf() };
        let serving = Arc::clone(clients);
        let spawned = std::thread::Builder::new().name("agent-live-client".into()).spawn(move || {
            serve(stream, &caller);
            lock(&serving).remove(&id);
        });
        if spawned.is_err() {
            lock(clients).remove(&id);
        }
    }
}

impl Drop for Endpoint {
    fn drop(&mut self) {
        self.host.set_waker(None);
        let clients = lock(&self.clients);
        // Set under the lock, so a client is either found here or sees it.
        self.stop.store(true, Ordering::Relaxed);
        for client in clients.values() {
            let _ = client.shutdown(std::net::Shutdown::Both);
        }
        drop(clients);
        // Wake accept so the listener ends. When the socket's file is gone
        // nothing can reach the listener to wake it, or to use it: leave it.
        let woken = UnixStream::connect(&self.path).is_ok();
        if let Some(thread) = self.listener.take().filter(|_| woken) {
            let _ = thread.join();
        }
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Whether the user has turned the endpoint on.
pub(crate) fn wanted(editor: &Editor) -> bool {
    matches!(editor.runtime().state_value(OPTION), Some(Value::Bool(true)))
}

/// Keeps the endpoint as the user's setting says: listening while it is on.
pub(crate) struct Switch {
    waker: Option<EventLoopWaker>,
    on: bool,
    endpoint: Option<Endpoint>,
}

impl Switch {
    pub(crate) fn new(waker: Option<EventLoopWaker>) -> Self {
        Self { waker, on: false, endpoint: None }
    }

    /// Once per frame: start or stop listening when the setting changed.
    pub(crate) fn sync(&mut self, editor: &mut Editor) {
        let on = wanted(editor);
        if on == self.on {
            return;
        }
        self.on = on;
        self.endpoint = None;
        if !on {
            editor.handle_host_event(HostEvent::Status("The agent live endpoint is off.".to_string()));
            return;
        }
        match Endpoint::start(self.waker.clone()) {
            Ok(endpoint) => {
                editor.handle_host_event(HostEvent::Status(format!(
                    "The agent live endpoint is listening on {}.",
                    endpoint.path().display()
                )));
                self.endpoint = Some(endpoint);
            }
            Err(error) => {
                editor.handle_host_event(HostEvent::Error(format!("The agent live endpoint could not start: {error}")));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sequencer::agent::harness::LiveAction;
    use std::os::unix::fs::MetadataExt;

    /// An endpoint on a host and in a folder of its own.
    fn endpoint() -> (Endpoint, &'static LiveHost, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let host: &'static LiveHost = Box::leak(Box::new(LiveHost::new()));
        let sockets = dir.path().join("sockets");
        let endpoint = Endpoint::start_in(&sockets, host, dir.path().join("renders"), None).unwrap();
        (endpoint, host, dir)
    }

    fn connect(endpoint: &Endpoint) -> (UnixStream, BufReader<UnixStream>) {
        let stream = UnixStream::connect(endpoint.path()).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let reader = BufReader::new(stream.try_clone().unwrap());
        (stream, reader)
    }

    fn exchange(stream: &mut UnixStream, reader: &mut BufReader<UnixStream>, request: &str) -> Json {
        stream.write_all(request.as_bytes()).unwrap();
        stream.write_all(b"\n").unwrap();
        let mut response = String::new();
        reader.read_line(&mut response).unwrap();
        serde_json::from_str(&response).unwrap()
    }

    /// The app: answer the next queued call with what it asked for.
    fn app(host: &'static LiveHost) -> std::thread::JoinHandle<()> {
        std::thread::spawn(move || loop {
            if let Some(request) = host.take_requests().pop() {
                assert!(!request.abandoned());
                assert_eq!(request.client(), Some("test"), "the call goes under its client's name");
                let LiveAction::ReadBuffer { buffer, .. } = &request.action else { panic!("a read_buffer") };
                let text = format!("text of {buffer}");
                request.reply(Ok(text));
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        })
    }

    #[test]
    fn a_call_on_the_socket_is_queued_for_the_app_and_answered() {
        let (endpoint, host, _dir) = endpoint();
        assert_eq!(std::fs::metadata(endpoint.path()).unwrap().mode() & 0o777, 0o600);
        assert_eq!(std::fs::metadata(endpoint.path().parent().unwrap()).unwrap().mode() & 0o777, 0o700);
        let (mut stream, mut reader) = connect(&endpoint);
        for id in [1, 2] {
            let serving = app(host);
            let request = json!({ "id": id, "client": "test", "tool": "read_buffer", "input": { "buffer": "*scratch*" } });
            let response = exchange(&mut stream, &mut reader, &request.to_string());
            serving.join().unwrap();
            assert_eq!(response["id"], id);
            assert_eq!(response["result"]["is_error"], false);
            assert_eq!(response["result"]["content"][0]["text"], "text of *scratch*");
        }
    }

    #[test]
    fn renders_and_calls_after_stopping_are_refused_without_being_queued() {
        let (endpoint, host, _dir) = endpoint();
        let (mut stream, mut reader) = connect(&endpoint);
        for tool in ["render_mix", "render_bands"] {
            let refused = exchange(&mut stream, &mut reader, &format!(r#"{{"id": 1, "tool": "{tool}"}}"#));
            assert!(refused["error"].as_str().unwrap().contains("does not run over the socket"), "{refused}");
        }
        let stopped = Caller { host, stop: Arc::new(AtomicBool::new(true)), renders_dir: PathBuf::new() };
        let refused = answer(br#"{"id": 2, "tool": "try", "input": {"code": "(def a () 1)"}}"#, &stopped);
        assert_eq!(refused["error"], "the live endpoint was turned off");
        assert!(host.take_requests().is_empty());
        drop(endpoint);
    }

    #[test]
    fn the_socket_folder_is_the_runtime_folder_where_there_is_one() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(socket_directory_in(Some(dir.path().to_path_buf())), dir.path().join("eseq-live"));
        let fallback = private_socket::directory("eseq-live");
        assert_eq!(socket_directory_in(None), fallback);
        assert_eq!(socket_directory_in(Some(dir.path().join("missing"))), fallback);
        assert_eq!(socket_directory_in(Some(PathBuf::from("relative"))), fallback);
    }

    #[test]
    fn any_other_tool_name_is_asked_of_the_apps_lisp_tools() {
        let (endpoint, host, _dir) = endpoint();
        let (mut stream, mut reader) = connect(&endpoint);
        let app = std::thread::spawn(move || {
            for _ in 0..2 {
                let request = loop {
                    if let Some(request) = host.take_requests().pop() {
                        break request;
                    }
                    std::thread::sleep(Duration::from_millis(5));
                };
                assert_eq!(request.client(), Some("test"));
                let result = match &request.action {
                    LiveAction::LispTools => Ok(r#"[{"name":"find_sounds"}]"#.to_string()),
                    LiveAction::LispTool { name, input } if name == "find_sounds" => Ok(format!("sounds tagged {}", input["all"])),
                    LiveAction::LispTool { name, .. } => Err(format!("`{name}` is not a tool of the running eseq.")),
                    _ => panic!("a Lisp tool call"),
                };
                request.reply(result);
            }
        });
        let listed = exchange(&mut stream, &mut reader, r#"{"id": 1, "client": "test", "tool": "lisp_tools"}"#);
        assert_eq!(listed["result"]["content"][0]["text"], r#"[{"name":"find_sounds"}]"#);
        let found = exchange(&mut stream, &mut reader, r#"{"id": 2, "client": "test", "tool": "find_sounds", "input": {"all": "role:bass"}}"#);
        assert_eq!(found["result"], json!({ "content": [{ "type": "text", "text": "sounds tagged \"role:bass\"" }], "is_error": false }));
        app.join().unwrap();
    }

    #[test]
    fn a_line_that_is_not_a_call_gets_an_error_and_queues_nothing() {
        let (endpoint, host, _dir) = endpoint();
        let (mut stream, mut reader) = connect(&endpoint);
        let error = |response: Json| response["error"].as_str().expect("an error").to_string();
        assert!(error(exchange(&mut stream, &mut reader, "not json")).contains("not JSON"));
        assert!(error(exchange(&mut stream, &mut reader, "[1]")).contains("an object"));
        let response = exchange(&mut stream, &mut reader, r#"{"id": "a", "input": {}}"#);
        assert_eq!(response["id"], "a");
        assert_eq!(error(response), "`tool` is required");
        assert_eq!(error(exchange(&mut stream, &mut reader, r#"{"id": 1, "tool": "look", "input": 3}"#)), "`input` is an object");
        assert_eq!(error(exchange(&mut stream, &mut reader, r#"{"id": 1, "tool": "look", "client": 3}"#)), "`client` is a string");
        // A tool's own refusal is a result, as the pane's agent sees it.
        let refused = exchange(&mut stream, &mut reader, r#"{"id": 2, "tool": "read_buffer"}"#);
        assert_eq!(refused["result"]["is_error"], true);
        assert!(host.take_requests().is_empty());
    }

    #[test]
    fn stopping_hangs_up_gives_up_waiting_calls_and_removes_the_socket() {
        let (endpoint, host, _dir) = endpoint();
        let path = endpoint.path().to_path_buf();
        assert!(matches!(
            Endpoint::start_in(path.parent().unwrap(), host, PathBuf::new(), None),
            Err(error) if error.kind() == io::ErrorKind::AddrInUse
        ));
        let (mut stream, mut reader) = connect(&endpoint);
        stream.write_all(b"{\"id\": 1, \"tool\": \"keep_tried\"}\n").unwrap();
        // The app is slow to take the call: it waits until the endpoint stops.
        let mut queued = Vec::new();
        while queued.is_empty() {
            std::thread::sleep(Duration::from_millis(5));
            queued = host.take_requests();
        }
        drop(endpoint);
        let mut rest = Vec::new();
        let _ = reader.read_to_end(&mut rest);
        // The waiting call looks at the stop flag every 100 ms.
        std::thread::sleep(Duration::from_millis(500));
        assert!(queued.pop().unwrap().abandoned(), "the app must skip a call nobody waits for");
        assert!(!path.exists());
        assert!(UnixStream::connect(&path).is_err());
    }

    #[test]
    fn the_endpoint_is_off_until_the_option_is_set() {
        let mut editor = Editor::new(eseqlisp::Runtime::new(), eseqlisp::EditorConfig::default());
        assert!(!wanted(&editor), "no option, no endpoint");
        let mut switch = Switch::new(None);
        switch.sync(&mut editor);
        assert!(switch.endpoint.is_none());
    }
}
