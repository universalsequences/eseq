//! The alez.viz package: visualizers drawn by fragment shaders over array
//! states (docs/defwidget-array-states-spec.md). Its sound views take live
//! audio feeds, its control views lists built from the project.

use super::views::{distro, widget_keyed};
use super::*;
use eseqlisp::vm::format_lisp_value;

const REFER_VIZ: &str = "(import eseq.kinds :refer (track tracks))
     (def view alez.viz.ui/viz-view)
     (def step-of (t i) (let ((tr (track t))) (nth tr.steps i)))";

impl Harness {
    fn viz_render(&mut self) {
        self.drain();
        self.sync();
        self.show_all();
    }

    fn viz_widget(&self, key: &str) -> HashMap<String, Value> {
        let (tree, _) = self.buffer_tree("*viz*");
        widget_keyed(&tree, key).unwrap_or_else(|| panic!("no {key}"))
    }
}

fn viz() -> Harness {
    let mut h = distro();
    h.eval("(import alez.viz.ui)");
    h.viz_render();
    h.viz_render();
    h
}

/// One key of a feed dict, printed.
fn feed_field(widget: &HashMap<String, Value>, array: &str, field: &str) -> String {
    let Value::Map(feed) = &widget[array] else {
        panic!("{array} is no feed: {}", format_lisp_value(&widget[array]));
    };
    feed.get(field).map_or("nil".into(), |cell| format_lisp_value(&cell.borrow()))
}

/// Importing the module installs the Viz tab. The sound faces carry feeds
/// for the watched source (the master, then a track once its button sets
/// `watch`); a lane carries its track's steps as lists.
#[test]
fn importing_viz_installs_its_tab_with_feeds_and_step_lists() {
    let mut h = viz();
    let tabs = format_lisp_value(&h.eval("(eseq.seq-step-tabs/seq-main-step-tabs)"));
    assert!(tabs.contains("Viz") && tabs.contains("*viz*"), "tabs: {tabs}");

    let scope = h.viz_widget("viz-scope");
    assert_eq!(feed_field(&scope, "wave", "feed"), ":scope");
    assert_eq!(feed_field(&scope, "wave", "source"), ":master");
    assert_eq!(feed_field(&h.viz_widget("viz-bars"), "bins", "feed"), ":spectrum");
    assert_eq!(feed_field(&h.viz_widget("viz-fall"), "spec", "feed"), ":waterfall");
    // The ring takes two arrays: a spectrum and a scope.
    let ring = h.viz_widget("viz-ring");
    assert_eq!(feed_field(&ring, "bins", "feed"), ":spectrum");
    assert_eq!(feed_field(&ring, "wave", "feed"), ":scope");

    // Watching track 1 re-runs the sound views with that track's selector.
    h.eval_with(REFER_VIZ, "(set! view.watch 1)");
    h.viz_render();
    let source = feed_field(&h.viz_widget("viz-scope"), "wave", "source");
    assert!(source.contains(":track") && source.contains('1'), "source: {source}");

    // A lane's lists follow its track's steps.
    h.eval_with(
        REFER_VIZ,
        "(let ((s (step-of 1 3)))
           (do (set! s.active true) (set! s.transpose 7) (set! s.velocity 0.5)))",
    );
    h.viz_render();
    let lane = h.viz_widget("viz-lane-1");
    let nth = |array: &str, index: usize| match &lane[array] {
        Value::List(items) => items[index].borrow().clone(),
        other => panic!("{array}: {}", format_lisp_value(other)),
    };
    assert_eq!(nth("gate", 3), Value::Number(1.0));
    assert_eq!(nth("pitch", 3), Value::Number(7.0));
    assert_eq!(nth("vel", 3), Value::Number(0.5));
    assert_eq!(nth("gate", 2), Value::Number(0.0));

    h.eval("(alez.viz.ui/hide)");
    let tabs = format_lisp_value(&h.eval("(eseq.seq-step-tabs/seq-main-step-tabs)"));
    assert!(!tabs.contains("*viz*"), "hide unregisters the tab");
}
