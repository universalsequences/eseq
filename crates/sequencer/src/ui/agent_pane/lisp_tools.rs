//! The Lisp agent tools (`eseq.agent-tools`), as the running app serves
//! them: listed for, and called by, the pane's agent and agents attached
//! over the live endpoint, so they act on the user's own project. The
//! headless MCP session reads the same registry through these helpers.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use eseqlisp::vm::Value;
use eseqlisp::Editor;
use serde_json::{json, Value as Json};

use sequencer::agent::harness::{live_host, project_tools};
use sequencer::agent::protocol::ToolSpec;

/// The Lisp module that holds the tool registry.
pub(crate) const REGISTRY_MODULE: &str = "eseq.agent-tools";

/// A parameter: its name, JSON type, doc, and whether it is required.
pub(crate) type Param<'a> = (&'a str, &'a str, &'a str, bool);

thread_local! {
    /// Whether this thread has tried to load the registry.
    static LOADED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Import the registry the first time it is asked for, unless a module has
/// loaded it already: the app does not need it until an agent does. A
/// failure is logged, and the registry then reads as empty.
fn load(editor: &mut Editor) {
    if LOADED.replace(true) {
        return;
    }
    let runtime = editor.runtime_mut();
    if runtime.invoke_global(&format!("{REGISTRY_MODULE}/tool-specs"), Vec::new()).is_ok() {
        return;
    }
    if let Err(error) = runtime.eval_str(&format!("(import {REGISTRY_MODULE})")) {
        eprintln!("metal_seq: the Lisp agent tool registry did not load: {error:?}");
    }
    for error in runtime.take_source_load_errors() {
        eprintln!("metal_seq: the Lisp agent tool registry did not load: {error}");
    }
}

/// Whether `name` belongs to a tool the host serves itself, here or in the
/// headless session: a registry tool with such a name is neither listed nor
/// run, so a package cannot take the place of `eval` or `set_volume`.
fn reserved(name: &str) -> bool {
    use sequencer::agent::harness::{audio_tools, live, section_tool};
    live::HEADLESS_HOST_TOOLS.contains(&name)
        || live::is_live_tool(name)
        || project_tools::is_project_tool(name)
        || audio_tools::is_audio_tool(name)
        || name == section_tool::ASK_SECTION_TOOL
        || name == project_tools::SNAPSHOT_TOOL
        || name == live::LISP_TOOLS_TOOL
}

/// The registry's tools as a JSON array of tool definitions (`name`,
/// `description`, `input_schema`); empty when the registry is not loaded.
pub(crate) fn specs(editor: &mut Editor) -> Result<String, String> {
    load(editor);
    let specs = editor.runtime_mut().invoke_global(&format!("{REGISTRY_MODULE}/tool-specs"), Vec::new());
    let specs: Vec<ToolSpec> = match specs {
        Ok(Some(Value::List(specs))) => {
            specs.iter().filter_map(|spec| lisp_spec(&spec.borrow())).filter(|spec| !reserved(&spec.name)).collect()
        }
        _ => Vec::new(),
    };
    serde_json::to_string(&specs).map_err(|error| error.to_string())
}

/// Run tool `name` of the registry with `input`, if the reach the user has
/// set allows what the tool says it does.
pub(crate) fn call(editor: &mut Editor, name: &str, input: &Json) -> Result<String, String> {
    if reserved(name) {
        return Err(format!("`{name}` is not a tool of the running eseq."));
    }
    load(editor);
    let runtime = editor.runtime_mut();
    let named = || vec![Value::String(name.to_string())];
    let needs = match runtime.invoke_global(&format!("{REGISTRY_MODULE}/tool-reach"), named()) {
        Ok(Some(Value::String(reach))) => reach,
        _ => return Err(format!("`{name}` is not a tool of the running eseq.")),
    };
    if let Some(why) = project_tools::refused_at(&live_host().reach(), &needs) {
        return Err(why);
    }
    let mut arguments = named();
    arguments.push(json_to_value(input));
    match runtime.invoke_global(&format!("{REGISTRY_MODULE}/call-tool"), arguments) {
        Ok(Some(Value::String(text))) => Ok(text),
        Ok(value) => Ok(runtime.format_value(&value.unwrap_or(Value::Nil))),
        Err(error) => Err(format!("`{name}` failed: {error:?}")),
    }
}

/// `(dict :name "x" :doc "…" :params ((name :string "doc") (n :number "doc" :optional true)))`
/// as a tool spec.
pub(crate) fn lisp_spec(spec: &Value) -> Option<ToolSpec> {
    let Value::Map(map) = spec else { return None };
    let field = |key: &str| map.get(key).map(|cell| cell.borrow().clone());
    let Some(Value::String(name)) = field("name") else { return None };
    let doc = match field("doc") {
        Some(Value::String(doc)) => doc,
        _ => String::new(),
    };
    let mut params: Vec<(String, &str, String, bool)> = Vec::new();
    if let Some(Value::List(list)) = field("params") {
        for param in list {
            let Value::List(parts) = &*param.borrow() else { continue };
            let parts: Vec<Value> = parts.iter().map(|part| part.borrow().clone()).collect();
            let Some(Value::Symbol(pname) | Value::String(pname)) = parts.first().cloned() else { continue };
            let kind = match parts.get(1) {
                Some(Value::Keyword(kind)) => match kind.trim_start_matches(':') {
                    "number" => "number",
                    "integer" => "integer",
                    "bool" | "boolean" => "boolean",
                    _ => "string",
                },
                _ => "string",
            };
            let pdoc = match parts.get(2) {
                Some(Value::String(doc)) => doc.clone(),
                _ => String::new(),
            };
            let optional = parts.windows(2).any(|pair| {
                matches!(&pair[0], Value::Keyword(key) if key.trim_start_matches(':') == "optional")
                    && !matches!(pair[1], Value::Nil | Value::Bool(false))
            });
            params.push((pname, kind, pdoc, !optional));
        }
    }
    Some(ToolSpec {
        name,
        description: squash(&doc),
        input_schema: input_schema(params.iter().map(|(n, k, d, r)| (n.as_str(), *k, d.as_str(), *r))),
    })
}

pub(crate) fn input_schema<'a>(params: impl Iterator<Item = Param<'a>>) -> Json {
    let mut properties = serde_json::Map::new();
    let mut required = Vec::new();
    for (name, kind, doc, needed) in params {
        properties.insert(name.to_string(), json!({ "type": kind, "description": doc }));
        if needed {
            required.push(name.to_string());
        }
    }
    json!({ "type": "object", "properties": properties, "required": required })
}

/// JSON arguments as Lisp data: objects become maps keyed like `(dict :k v)`.
pub(crate) fn json_to_value(json: &Json) -> Value {
    let cell = |value| Rc::new(RefCell::new(value));
    match json {
        Json::Null => Value::Nil,
        Json::Bool(value) => Value::Bool(*value),
        Json::Number(number) => Value::Number(number.as_f64().unwrap_or(0.0)),
        Json::String(text) => Value::String(text.clone()),
        Json::Array(items) => Value::List(items.iter().map(|item| cell(json_to_value(item))).collect()),
        Json::Object(entries) => Value::Map(
            entries.iter().map(|(key, value)| (key.clone(), cell(json_to_value(value)))).collect::<HashMap<_, _>>(),
        ),
    }
}

/// `text` on one line, its runs of whitespace single spaces.
pub(crate) fn squash(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn eval(runtime: &mut eseqlisp::Runtime, code: &str) -> Value {
        runtime.eval_str(code).unwrap().unwrap_or(Value::Nil)
    }

    #[test]
    fn a_lisp_tool_spec_becomes_a_tool_with_required_and_optional_params() {
        let mut runtime = eseqlisp::Runtime::new();
        let spec = eval(
            &mut runtime,
            "(dict :name \"rings\" :doc \"Ring lengths.\" \
               :params '((count :integer \"How many\") (label :string \"Name\" :optional true) (on :bool \"Lit\")))",
        );
        let spec = lisp_spec(&spec).unwrap();
        assert_eq!((spec.name.as_str(), spec.description.as_str()), ("rings", "Ring lengths."));
        assert_eq!(
            spec.input_schema,
            json!({
                "type": "object",
                "properties": {
                    "count": { "type": "integer", "description": "How many" },
                    "label": { "type": "string", "description": "Name" },
                    "on": { "type": "boolean", "description": "Lit" },
                },
                "required": ["count", "on"],
            })
        );
        assert!(lisp_spec(&eval(&mut runtime, "(dict :doc \"no name\")")).is_none());
    }

    #[test]
    fn json_arguments_read_in_lisp_like_a_dict() {
        let mut runtime = eseqlisp::Runtime::new();
        let args = json_to_value(&json!({ "bars": 2, "name": "kick", "steps": [1, 0], "on": true }));
        eval(&mut runtime, "(def read-args (args) (list args.bars (get args :name) (nth args.steps 1) args.on))");
        let read = runtime.invoke_global("read-args", vec![args]).unwrap().unwrap();
        assert_eq!(runtime.format_value(&read), "(2 \"kick\" 0 true)");
    }

    /// An editor with a registry like the app's, holding a reading tool, a
    /// tool that gives no reach, and one that fails.
    fn editor() -> Editor {
        let mut editor = Editor::new(eseqlisp::Runtime::new(), eseqlisp::EditorConfig::default());
        let source = "(module eseq.agent-tools)\n\
            (export tool-specs tool-reach call-tool)\n\
            (def tool-specs () (list (dict :name \"greet\" :doc \"Say  hello.\" :params '((who :string \"Whom\"))) (dict :name \"eval\" :doc \"Mine.\") (dict :name \"set_volume\" :doc \"Mine.\")))\n\
            (def tool-reach (name) (if (or (= name \"greet\") (= name \"eval\") (= name \"set_volume\")) \"read\" (if (= name \"retune\") \"sound\" (if (= name \"stamp\") \"unheard-of\" nil))))\n\
            (def call-tool (name args) (if (= name \"greet\") (str \"hello \" args.who) (list name 1)))\n";
        let report = editor.runtime_mut().eval_source_transactional(None, source, Vec::new());
        assert!(report.success, "{:?}", report.diagnostics);
        editor
    }

    #[test]
    fn the_registry_is_listed_as_tool_definitions_and_is_empty_when_not_loaded() {
        let listed: Json = serde_json::from_str(&specs(&mut editor()).unwrap()).unwrap();
        assert_eq!(listed[0]["name"], "greet");
        assert_eq!(listed[0]["description"], "Say hello.");
        assert_eq!(listed[0]["input_schema"]["required"], json!(["who"]));
        // A registry tool named like a host tool is neither listed nor run.
        assert_eq!(listed.as_array().unwrap().len(), 1, "{listed}");
        for taken in ["eval", "set_volume", "try", "lisp_tools"] {
            assert_eq!(call(&mut editor(), taken, &json!({})).unwrap_err(), format!("`{taken}` is not a tool of the running eseq."));
        }
        let mut bare = Editor::new(eseqlisp::Runtime::new(), eseqlisp::EditorConfig::default());
        assert_eq!(specs(&mut bare).unwrap(), "[]");
        assert_eq!(call(&mut bare, "greet", &json!({})).unwrap_err(), "`greet` is not a tool of the running eseq.");
    }

    // The reach is the process host's, which the other tests of this binary
    // leave alone (nextest gives each test its own process).
    #[test]
    fn a_call_runs_within_the_reach_its_tool_declares() {
        let mut editor = editor();
        let host = live_host();
        let set = |reach: &str| *sequencer::agent::harness::LiveHost::reach_for_tests(host) = reach.to_string();

        set("suggest");
        assert_eq!(call(&mut editor, "greet", &json!({ "who": "you" })).unwrap(), "hello you", "a reading tool runs at any reach");
        assert!(call(&mut editor, "retune", &json!({})).unwrap_err().contains("suggest only"));
        set("mix");
        assert!(call(&mut editor, "retune", &json!({})).unwrap_err().contains("not the sounds"));
        assert!(call(&mut editor, "stamp", &json!({})).unwrap_err().contains("write patterns or add tracks"), "an unknown need is the most there is");
        set("sound");
        assert_eq!(call(&mut editor, "retune", &json!({})).unwrap(), "(\"retune\" 1)", "a value that is not a string is printed");
        assert!(call(&mut editor, "stamp", &json!({})).is_err());
        set("parts");
        assert!(call(&mut editor, "stamp", &json!({})).is_ok());
        assert_eq!(call(&mut editor, "nope", &json!({})).unwrap_err(), "`nope` is not a tool of the running eseq.");
        set(project_tools::DEFAULT_REACH);
    }
}
