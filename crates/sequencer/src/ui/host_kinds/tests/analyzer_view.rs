//! The Analyzer kind (content/packages/alez.analyzer): a `def-kind` whose view is
//! one strip of live views (waterfall, phase, scope, spectrum) of the master
//! or the current track. New Tab lists it; each one made is an instance with
//! its own `watch`.

use super::views::{distro, widget_keyed};
use super::*;
use crate::values::map_value;
use eseqlisp::vm::format_lisp_value;

const KEYS: [&str; 4] = ["analyzer-waterfall", "analyzer-phase", "analyzer-scope", "analyzer-spectrum"];

/// The id `instance-create` takes for the kind, as `seq-package-kind-choices`
/// (New Tab's list) gives it.
fn analyzer_kind(h: &mut Harness) -> String {
    let choice = h.eval(
        "(first (filter (lambda (k) (and (= (get k :name) \"analyzer\") (get k :view?)))
                        (seq-package-kind-choices)))",
    );
    let Value::Map(fields) = &choice else {
        panic!("New Tab does not list the analyzer kind: {}", format_lisp_value(&choice));
    };
    assert_eq!(*fields["module"].borrow(), Value::String("alez.analyzer.kind".into()));
    let id = fields["kind"].borrow().clone();
    match id {
        Value::String(id) => id,
        other => panic!("kind id: {other:?}"),
    }
}

/// Make an analyzer; its id and view buffer.
fn create(h: &mut Harness, kind: &str, number: usize) -> (u64, String) {
    let before = crate::host_commands::instances::instance_ids(&h.app);
    h.command("instance-create", map_value([("kind", Value::String(kind.to_string()))]));
    let created = crate::host_commands::instances::instance_ids(&h.app);
    let id = *created.difference(&before).next().expect("an instance");
    render(h);
    render(h);
    (id, sequencer::lisp_host::instance_view_buffer_name("analyzer", &format!("analyzer {number}")))
}

fn render(h: &mut Harness) {
    h.drain();
    h.sync();
    h.show_all();
}

fn source(h: &Harness, buffer: &str, key: &str) -> String {
    let (tree, _) = h.buffer_tree(buffer);
    let widget = widget_keyed(&tree, key).unwrap_or_else(|| panic!("no {key} in {buffer}"));
    format_lisp_value(&widget["source"])
}

/// What a Master / Track button's click does on instance `id`.
fn watch(h: &mut Harness, id: u64, value: &str) {
    h.eval(&format!("(let ((a (instance-ref {id}))) (set! a.watch \"{value}\"))"));
    render(h);
}

/// New Tab offers the kind; an instance's four views watch the master until
/// Track is picked, then follow the current track. A second instance keeps
/// its own choice.
#[test]
fn analyzer_kind_makes_instances_that_each_follow_their_watched_source() {
    let mut h = distro();
    // New Tab lists the kind off the package's manifest, before any import.
    let kind = analyzer_kind(&mut h);
    assert_eq!(kind, "alez/analyzer:analyzer");
    h.eval("(import alez.analyzer.kind)");
    let (first, first_buffer) = create(&mut h, &kind, 1);

    for key in KEYS {
        assert_eq!(source(&h, &first_buffer, key), ":master", "{key}");
    }
    // The scope holds its trace still, and the spectrum labels its peak.
    let (tree, _) = h.buffer_tree(&first_buffer);
    let scope = widget_keyed(&tree, "analyzer-scope").unwrap();
    assert_eq!(scope["trigger"], Value::Bool(true));
    assert!(matches!((&scope["frames"], &scope["window"]),
        (Value::Number(frames), Value::Number(window)) if *frames >= *window * 3.0));
    assert_eq!(widget_keyed(&tree, "analyzer-spectrum").unwrap()["peak-readout"], Value::Bool(true));

    h.eval("(set! selection.track (track 1))");
    watch(&mut h, first, "track");
    for key in KEYS {
        let source = source(&h, &first_buffer, key);
        assert!(source.contains(":track") && source.contains('1'), "{key}: {source}");
    }
    // It follows the selection.
    h.eval("(set! selection.track (track 0))");
    render(&mut h);
    let followed = source(&h, &first_buffer, "analyzer-scope");
    assert!(followed.contains(":track") && followed.contains('0'), "{followed}");

    // A second analyzer starts on the master and leaves the first alone.
    let (second, second_buffer) = create(&mut h, &kind, 2);
    assert_ne!(first, second);
    assert_eq!(source(&h, &second_buffer, "analyzer-waterfall"), ":master");
    assert!(source(&h, &first_buffer, "analyzer-waterfall").contains(":track"));

    watch(&mut h, first, "master");
    assert_eq!(source(&h, &first_buffer, "analyzer-waterfall"), ":master");
}
