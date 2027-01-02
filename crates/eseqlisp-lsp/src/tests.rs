use crate::server::{Server, path_to_uri, uri_to_path};
use crate::syntax;
use crate::workspace::{Target, Workspace};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

const KIT: &str = "(module t.kit)
(export pad track ring)
;; Pads a value.
(def pad (x &optional (by 1)) (+ x by))
(def secret () 1)
(defmacro ring (name) `(def ,name 1))
(def-kind track
  :key (index)
  :host ((volume :number :doc \"Fader\") (name :string)))
";

fn server(files: &[(&str, &str)]) -> Server {
    let mut workspace = Workspace::new(None, Vec::new());
    for (name, text) in files {
        workspace.set_text(&path(name), text.to_string());
    }
    Server { workspace, stale: false }
}

fn path(name: &str) -> PathBuf {
    Path::new("/t").join(name)
}

const CORE: &str = "(defmacro cond (&rest clauses) nil)";

/// Messages in `main.lisp`, read alongside [`KIT`].
fn problems(text: &str) -> Vec<String> {
    let server = server(&[("core.lisp", CORE), ("kit.lisp", KIT), ("main.lisp", text)]);
    server.workspace.diagnostics(&path("main.lisp")).into_iter().map(|d| d.message).collect()
}

/// Sends a request at the `^` in `text`, which is removed first.
fn ask(method: &str, text: &str) -> Value {
    let at = text.find('^').expect("a ^ marks the cursor");
    let text = text.replacen('^', "", 1);
    let line = text[..at].matches('\n').count();
    let column = at - text[..at].rfind('\n').map_or(0, |found| found + 1);
    let server = server(&[("kit.lisp", KIT), ("main.lisp", &text)]);
    let params = json!({
        "textDocument": {"uri": path_to_uri(&path("main.lisp"))},
        "position": {"line": line, "character": column},
    });
    server.request(&format!("textDocument/{method}"), &params).expect("handled")
}

fn labels(text: &str) -> Vec<String> {
    let reply = ask("completion", text);
    reply["items"].as_array().into_iter().flatten().map(|item| item["label"].as_str().unwrap().to_string()).collect()
}

#[test]
fn clean_code_has_no_problems() {
    let text = "(module t.main)
(import t.kit :as kit :refer (track ring))
(ring made)
(def area (w h &key (scale 1) on) (* w h scale made))
(def go (xs)
  (let ((t (track 0)) ((note vel) (first xs)))
    (cond ((= note vel) (kit/pad t.volume))
          (else (-> 1 (kit/pad 2) (+ 3))))))
(map |x| (area x 2 :scale 3) '(1 undefined-but-quoted))";
    assert_eq!(problems(text), Vec::<String>::new());
}

#[test]
fn wrong_names_and_calls_are_reported() {
    let text = "(module t.main)
(import t.kit :as kit :refer (secret missing))
(def f (a) (nope a))
(f 1 2)
(kit/gone)
(kti/pad 1)
(t.kit/secret)
(bind \"x\")
(f SEQ.tracks)";
    let found = problems(text);
    for (index, wanted) in [
        "does not export `secret`",
        "does not define `missing`",
        "`nope` is not defined",
        "`f` takes 1 argument(s), got 2",
        "does not define `gone`",
        "`kti` is not an import alias",
        "`secret` is private to `t.kit`",
        "`bind` is not defined",
        "`SEQ.tracks` was removed",
    ]
    .iter()
    .enumerate()
    {
        assert!(found[index].contains(wanted), "{wanted:?} should be problem {index} of {found:#?}");
    }
    assert_eq!(found.len(), 9, "{found:#?}");
}

#[test]
fn only_header_keys_belong_to_the_header() {
    assert_eq!(problems("(def f (x) :doc \"Hi\" x)"), Vec::<String>::new());
    assert_eq!(problems("(def f (x) :foo nope x)"), ["`nope` is not defined"]);
}

#[test]
fn syntax_errors_land_on_the_broken_form() {
    let text = "(def a (x)\n  (+ x 1)\n\n(def b 2)\n(def c 0xZZ)\n(def d \"open)";
    let parsed = syntax::parse(text);
    let at = |needle: &str| text.find(needle).unwrap();
    let errors: Vec<(usize, &str)> = parsed.errors.iter().map(|e| (e.start, e.message.as_str())).collect();
    assert!(errors.contains(&(0, "this `(` is never closed")), "{errors:?}");
    assert!(errors.contains(&(at("(def c"), "malformed number")), "{errors:?}");
    assert!(errors.contains(&(at("\"open"), "string is never closed")), "{errors:?}");
    // The form after the unclosed one is still read on its own.
    assert!(parsed.forms.iter().any(|form| form.origin.primary_span.start_byte == at("(def b")));
}

#[test]
fn guessed_definitions_may_name_each_other() {
    for text in ["(foo foo)", "(foo bar)\n(bar foo)", "(module m)\n(foo foo)"] {
        assert!(!problems(text).is_empty(), "{text}");
    }
}

#[test]
fn kinds_read_whatever_follows_key() {
    problems("(def-kind x :key (é");
    for (key, wanted) in [("nil", "x"), ("()", "x"), ("(a b)", "(x a b)")] {
        let hover = ask("hover", &format!("(def-kind x^ :key {key})"));
        let hover = hover["contents"]["value"].as_str().unwrap().to_string();
        assert!(hover.contains(&format!("\n{wanted}\n")), "{hover}");
    }
}

#[test]
fn a_stale_offset_inside_a_character_rounds_down() {
    assert_eq!(syntax::LineIndex::new("a—b").position("a—b", 2), (0, 1));
}

#[test]
fn a_local_does_not_capture_a_namespace() {
    assert_eq!(problems("(let ((q 1)) q.kit/pad)"), ["no file declares module `q.kit`"]);
}

#[test]
fn an_error_in_a_balanced_file_is_reported_once() {
    assert_eq!(syntax::parse("(do\n(def a 1)\n(def b (list '5)))").errors.len(), 1);
}

#[test]
fn a_balanced_file_may_hold_nested_forms_in_column_zero() {
    assert!(syntax::parse("(do\n(def a 1)\n(def b 2))").errors.is_empty());
}

#[test]
fn definition_finds_locals_shadowing_imports_and_fields() {
    let line = |reply: &Value| (reply["uri"].as_str().unwrap().to_string(), reply["range"]["start"]["line"].as_u64().unwrap());
    let kit = path_to_uri(&path("kit.lisp"));
    let main = path_to_uri(&path("main.lisp"));
    assert_eq!(line(&ask("definition", "(import t.kit :as k)\n(k/p^ad 1)")), (kit.clone(), 3));
    assert_eq!(line(&ask("definition", "(import t.k^it)")), (kit.clone(), 0));
    assert_eq!(line(&ask("definition", "(def x 1)\n(def f (x)\n  x^)")), (main, 1));
    let field = ask("definition", "(import t.kit :refer (track))\n(let ((t (track 0))) t.vol^ume)");
    assert_eq!(line(&field[0]), (kit, 8));
}

#[test]
fn references_cross_files_and_respect_shadowing() {
    let found = ask("references", "(import t.kit :refer (pad))\n(p^ad 1)\n(let ((pad 2)) pad)");
    let found: Vec<(bool, u64)> = found
        .as_array()
        .unwrap()
        .iter()
        .map(|at| (at["uri"].as_str().unwrap().ends_with("kit.lisp"), at["range"]["start"]["line"].as_u64().unwrap()))
        .collect();
    // The export, the definition, the :refer and the one real call.
    assert_eq!(found, [(true, 1), (true, 3), (false, 0), (false, 1)]);
}

#[test]
fn completion_fits_the_position() {
    assert_eq!(labels("(import t.k^)"), ["t.kit"]);
    assert_eq!(labels("(import t.kit :refer (p^))"), ["pad"]);
    assert_eq!(labels("(import t.kit :as k)\n(k/^"), ["k/pad", "k/ring", "k/track"]);
    assert_eq!(labels("(def f (&key wide tall) 1)\n(f :wi^)"), [":wide"]);
    assert_eq!(labels("(import t.kit :refer (track))\n(let ((t (track 0))) t.v^"), ["t.volume"]);
    assert_eq!(labels("(def f (alpha beta) (+ alp^"), ["alpha"]);
    assert!(labels("(label \"hi\" :font^)").contains(&":font-size".to_string()));
    assert!(labels("; a comment la^").is_empty());
}

#[test]
fn hover_and_signature_help_show_docs() {
    let hover = ask("hover", "(import t.kit :as k)\n(k/p^ad 1)")["contents"]["value"].as_str().unwrap().to_string();
    assert!(hover.contains("(pad x &optional (by 1))") && hover.contains("Pads a value."), "{hover}");
    let help = ask("signatureHelp", "(import t.kit :as k)\n(k/pad 1 ^)");
    assert_eq!(help["signatures"][0]["label"], "(pad x &optional (by 1))");
    assert_eq!(help["signatures"][0]["activeParameter"], 1);
    assert!(ask("hover", "(le^t ((a 1)) a)")["contents"]["value"].as_str().unwrap().contains("Bind locals"));
}

#[test]
fn incremental_edits_count_utf16_columns() {
    let mut server = server(&[("main.lisp", "(def a \"🎹é\") (b)")]);
    let uri = path_to_uri(&path("main.lisp"));
    // The piano is two UTF-16 units, so `b` is column 15.
    let change = json!({
        "textDocument": {"uri": uri},
        "contentChanges": [{"range": {"start": {"line": 0, "character": 15}, "end": {"line": 0, "character": 16}}, "text": "abs"}],
    });
    assert!(server.notification("textDocument/didChange", &change).is_empty() && server.stale);
    let published = server.publish_all();
    assert_eq!(server.workspace.files[&path("main.lisp")].text, "(def a \"🎹é\") (abs)");
    assert_eq!(published[0]["params"]["diagnostics"], json!([]));
}

#[test]
fn dgenlisp_files_are_left_alone() {
    let mut server = server(&[]);
    let open = |file: &str| json!({"textDocument": {"uri": path_to_uri(&path(file)), "text": "(param cutoff"}});
    for (file, reports) in [("Synth/dsp.lisp", 0), ("defmacros/gain2/macro.lisp", 0), ("Synth/ui.lisp", 1)] {
        server.notification("textDocument/didOpen", &open(file));
        assert_eq!(server.publish_all().len(), reports, "{file}");
    }
}

#[test]
fn uris_round_trip_spaces_and_unicode() {
    let file = Path::new("/a b/Jürgen #1.lisp");
    assert_eq!(path_to_uri(file), "file:///a%20b/J%C3%BCrgen%20%231.lisp");
    assert_eq!(uri_to_path(&path_to_uri(file)).as_deref(), Some(file));
}

/// The app's own source: natives found in Rust, and the shipped Lisp, which
/// works, resolving without a single unknown-name error.
#[test]
fn shipped_content_resolves() {
    let repo = crate::find_repo(Some(Path::new(env!("CARGO_MANIFEST_DIR")))).expect("run from the eseq checkout");
    let workspace = Workspace::new(Some(&repo), Vec::new());
    let mixer = repo.join("content/ui/mixer.lisp");
    assert!(matches!(workspace.lookup(&mixer, "host-command"), Target::Native(_)));
    assert!(workspace.natives["seq-set-track-param"].source.is_some());
    assert!(workspace.natives["graph-node-value"].removed);
    let errors: Vec<String> = workspace
        .files
        .keys()
        .flat_map(|path| {
            let problems = workspace.diagnostics(path).into_iter();
            problems
                .filter(|d| d.severity == crate::workspace::Severity::Error)
                .map(move |d| format!("{}: {}", path.display(), d.message))
        })
        .collect();
    assert_eq!(errors, Vec::<String>::new());
}
