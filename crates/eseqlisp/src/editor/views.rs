//! Views: whole tile layouts kept under a name and swapped in by
//! `select-view`, like a terminal multiplexer's tabs.
//!
//! Buffers are shared by every view; a view only owns its split tree (and
//! the tiles' own state in it: scroll, cached layouts, focus, ratios). The
//! tree of the view being left is stashed whole and comes back untouched.
//!
//! The view named `main` belongs to the factory layout code, which calls
//! `set-layout` whenever panels open or close. While another view is
//! showing, those calls must not rebuild it, so the latest one is held and
//! applied when `main` comes back.

use super::*;
use crate::runtime::LayoutSpec;
use std::cell::RefCell;

/// The view the factory layout code drives with `set-layout`.
pub const MAIN_VIEW: &str = "main";

pub(super) struct StoredView {
    pub(super) content: TileNode,
    active_tile: TileId,
    outer_gap: f32,
}

fn apply_remembered_ratios(node: &mut TileNode, remembered: &HashMap<String, f32>) {
    if let TileNode::Split(split) = node {
        if let Some(ratio) = split.remember_key.as_ref().and_then(|key| remembered.get(key)) {
            split.ratio = *ratio;
        }
        apply_remembered_ratios(&mut split.a, remembered);
        apply_remembered_ratios(&mut split.b, remembered);
    }
}

impl Editor {
    /// Name of the view showing in the window.
    pub fn current_view(&self) -> &str {
        &self.current_view
    }

    /// `set-layout`: rebuild `main` now, or once it shows again.
    pub(super) fn apply_set_layout(&mut self, spec: LayoutSpec) {
        if self.current_view == MAIN_VIEW {
            self.apply_layout_spec(spec);
        } else {
            self.main_view_pending_layout = Some(spec);
        }
    }

    /// Show view `name`: its stashed tree if it has one, else a new tree
    /// built from `spec`, else a single tile showing the active buffer. A
    /// `spec` for a view that has a tree rebuilds it (remembered split
    /// ratios and tile layouts carry over, as with `set-layout`).
    pub(super) fn select_view(&mut self, name: String, spec: Option<LayoutSpec>) {
        if name == self.current_view {
            if let Some(spec) = spec {
                self.apply_layout_spec(spec);
            }
            return;
        }
        let previous_active_buffer_id = self
            .tile_root
            .find_leaf(self.active_tile)
            .and_then(|leaf| self.buffers.get(leaf.buffer_idx))
            .map(|buffer| buffer.id);
        let active_buffer_idx = self.active_buffer_idx();
        let placeholder = TileNode::Leaf(TileLeaf::new(self.alloc_tile_id(), active_buffer_idx));
        let mut content = std::mem::replace(&mut self.tile_root.content, placeholder);
        // A stashed view's rendered frames are stale by the time it comes back
        // (its layouts are rechecked against their buffers' trees then).
        for id in content.leaf_ids() {
            if let Some(leaf) = content.find_leaf_mut(id) {
                leaf.cached_inactive_frame = None;
            }
        }
        let leaving = StoredView {
            content,
            active_tile: self.active_tile,
            outer_gap: self.tile_outer_gap,
        };
        let previous = std::mem::replace(&mut self.current_view, name.clone());
        self.stored_views.insert(previous, leaving);

        // A spec given here, else main's layout deferred while it was away.
        let rebuild =
            spec.or_else(|| (name == MAIN_VIEW).then(|| self.main_view_pending_layout.take()).flatten());
        let mut preferred = None;
        if let Some(stored) = self.stored_views.remove(&name) {
            self.tile_root.content = stored.content;
            // A split with a remembered ratio is the same split in every
            // view that has it (the sidebar's column): it comes back at the
            // width it was last dragged to, in whichever view that was.
            apply_remembered_ratios(&mut self.tile_root.content, &self.remembered_split_ratios);
            self.tile_outer_gap = stored.outer_gap;
            preferred = Some(stored.active_tile);
        } else if rebuild.is_none() {
            self.tile_outer_gap = 0.0;
        }
        if let Some(rebuild) = rebuild {
            self.apply_layout_spec(rebuild);
            preferred = None;
        }
        self.settle_after_root_change(preferred, previous_active_buffer_id);
        if let Some((width, height)) = self.cached_tiled_frame_size {
            self.update_tile_rects(width as u16, height as u16);
        }
        self.sync_visible_effect_buffers();
        self.mark_needs_redraw();
    }

    /// Publishes each view's content buffers for `view-buffers`, and notes
    /// (for the `"view-tiles-changed"` hook) when the showing view's list
    /// changed: a tile switched buffer, split, closed or moved in.
    pub(super) fn publish_view_buffers(&mut self) {
        let names_of = |editor: &Self, node: &TileNode| -> Vec<String> {
            node.leaf_ids()
                .into_iter()
                .filter_map(|id| node.find_leaf(id))
                .filter_map(|leaf| editor.buffers.get(leaf.buffer_idx).map(|b| b.name.clone()))
                .collect()
        };
        let mut views: HashMap<String, Vec<String>> = self
            .stored_views
            .iter()
            .map(|(name, stored)| (name.clone(), names_of(self, &stored.content)))
            .collect();
        let showing = names_of(self, &self.tile_root.content);
        views.insert(self.current_view.clone(), showing.clone());
        let mut shared = self.runtime.shared.borrow_mut();
        if shared.view_buffer_names != views {
            shared.view_buffer_names = views;
            drop(shared);
            self.view_tiles_changed = true;
        }
    }

    /// Publishes every view's split tree for `view-arrangement` when the
    /// showing one changed shape: a tile moved, a split was regrouped or its
    /// divider dragged, a tile switched buffer, or another view came up.
    pub(super) fn publish_view_arrangements(&mut self) {
        fn fold(node: &TileNode, stamp: &mut u64) {
            let mut mix = |value: u64| *stamp = (*stamp ^ value).wrapping_mul(0x0000_0100_0000_01b3);
            match node {
                TileNode::Leaf(leaf) => {
                    mix(1);
                    mix(leaf.buffer_idx as u64);
                }
                TileNode::Split(split) => {
                    mix(2);
                    mix(matches!(split.dir, SplitDir::Vertical) as u64);
                    mix(u64::from(split.ratio.to_bits()));
                    fold(&split.a, stamp);
                    fold(&split.b, stamp);
                }
            }
        }
        let mut stamp = 0xcbf2_9ce4_8422_2325u64;
        for byte in self.current_view.bytes() {
            stamp = (stamp ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3);
        }
        stamp = (stamp ^ self.stored_views.len() as u64).wrapping_mul(0x0000_0100_0000_01b3);
        stamp = (stamp ^ self.buffers.len() as u64).wrapping_mul(0x0000_0100_0000_01b3);
        fold(&self.tile_root.content, &mut stamp);
        if self.runtime_context_cache.arrangement_stamp == Some(stamp) {
            return;
        }
        self.runtime_context_cache.arrangement_stamp = Some(stamp);
        let mut arrangements: HashMap<String, Value> = self
            .stored_views
            .iter()
            .map(|(name, stored)| (name.clone(), self.arrangement_of(&stored.content)))
            .collect();
        arrangements.insert(self.current_view.clone(), self.arrangement_of(&self.tile_root.content));
        self.runtime.shared.borrow_mut().view_arrangements = arrangements;
    }

    /// `node` as a layout body: a buffer name, or `(:cols ratio a ratio b)`
    /// / `(:rows …)` with the split's live ratio.
    fn arrangement_of(&self, node: &TileNode) -> Value {
        let cell = |value: Value| Rc::new(RefCell::new(value));
        match node {
            TileNode::Leaf(leaf) => self
                .buffers
                .get(leaf.buffer_idx)
                .map_or(Value::Nil, |buffer| Value::String(buffer.name.clone())),
            TileNode::Split(split) => {
                let dir = match split.dir {
                    SplitDir::Vertical => "cols",
                    SplitDir::Horizontal => "rows",
                };
                // Four places: an f32 ratio widened to f64 carries noise digits.
                let ratio = (f64::from(split.ratio.clamp(0.0, 1.0)) * 10_000.0).round() / 10_000.0;
                Value::List(vec![
                    cell(Value::Keyword(dir.to_string())),
                    cell(Value::Number(ratio)),
                    cell(self.arrangement_of(&split.a)),
                    cell(Value::Number(((1.0 - ratio) * 10_000.0).round() / 10_000.0)),
                    cell(self.arrangement_of(&split.b)),
                ])
            }
        }
    }

    /// Runs the `"view-tiles-changed"` hook once after the tiles changed.
    pub(super) fn run_view_tiles_hook(&mut self) {
        if !std::mem::take(&mut self.view_tiles_changed) {
            return;
        }
        if let Err(error) = self.runtime.eval_str(r#"(run-hook "view-tiles-changed")"#) {
            self.show_transient_message(format!("view-tiles-changed: {error:?}"));
        }
    }

    /// A buffer was removed: stashed views' leaves follow the shifted
    /// indices, and one left pointing past the end shows the first buffer.
    pub(super) fn remap_stored_views_after_removal(&mut self, removed_idx: usize) {
        let count = self.buffers.len();
        for stored in self.stored_views.values_mut() {
            Self::fix_leaf_indices(&mut stored.content, removed_idx);
            for id in stored.content.leaf_ids() {
                if let Some(leaf) = stored.content.find_leaf_mut(id)
                    && leaf.buffer_idx >= count
                {
                    leaf.buffer_idx = 0;
                }
            }
        }
    }

    /// Forget a stashed view. The view showing cannot be deleted.
    pub(super) fn delete_view(&mut self, name: &str) -> Result<(), String> {
        if name == self.current_view {
            return Err(format!("'{name}' is showing; select another view first"));
        }
        self.stored_views.remove(name);
        Ok(())
    }

    /// Names of the views with a tree: the one showing and every stashed one.
    pub fn view_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self.stored_views.keys().cloned().collect();
        names.push(self.current_view.clone());
        names.sort();
        names
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::Runtime;

    fn eval(editor: &mut Editor, source: &str) {
        editor.runtime_mut().eval_str(source).expect("eval");
        editor.refresh_runtime_side_effects();
    }

    fn shown_buffers(editor: &Editor) -> Vec<String> {
        editor
            .tile_root
            .content_leaf_ids()
            .into_iter()
            .filter_map(|id| editor.tile_root.find_leaf(id))
            .map(|leaf| editor.buffers[leaf.buffer_idx].name.clone())
            .collect()
    }

    fn editor() -> Editor {
        let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
        editor.set_layout_viewport(80, 30);
        editor.update_tile_rects(80, 30);
        eval(
            &mut editor,
            r#"
            (effect-buffer "*a*" (box :width 4 :height 4))
            (effect-buffer "*b*" (box :width 4 :height 4))
            (effect-buffer "*c*" (box :width 4 :height 4))
            (set-layout (list :cols 0.5 "*a*" 0.5 "*b*"))
            "#,
        );
        editor
    }

    #[test]
    fn a_view_keeps_its_own_tree_and_comes_back_untouched() {
        let mut editor = editor();
        assert_eq!(editor.current_view(), MAIN_VIEW);
        let main_ids = editor.tile_root.content_leaf_ids();

        eval(&mut editor, r#"(select-view "viz" (list :rows 0.3 "*c*" 0.7 "*a*"))"#);
        assert_eq!(editor.current_view(), "viz");
        assert_eq!(shown_buffers(&editor), ["*c*", "*a*"]);

        eval(&mut editor, r#"(select-view "main")"#);
        assert_eq!(shown_buffers(&editor), ["*a*", "*b*"]);
        assert_eq!(editor.tile_root.content_leaf_ids(), main_ids, "the same tiles, not a rebuild");

        eval(&mut editor, r#"(select-view "viz")"#);
        assert_eq!(shown_buffers(&editor), ["*c*", "*a*"]);
        assert_eq!(editor.view_names(), ["main", "viz"]);

        // A spec for a stashed view rebuilds it on the way in.
        eval(&mut editor, r#"(select-view "main") (select-view "viz" "*b*")"#);
        assert_eq!(shown_buffers(&editor), ["*b*"]);
    }

    /// A sidebar's column is in every view's tree under one `:remember` key:
    /// dragged in one view, it is that wide in the others too.
    #[test]
    fn a_remembered_split_dragged_in_one_view_is_that_wide_in_the_others() {
        let mut editor = editor();
        let root = |editor: &Editor| match &editor.tile_root.content {
            TileNode::Split(split) => (split.id, split.dir, split.ratio),
            TileNode::Leaf(_) => panic!("a split"),
        };
        let drag_to = |editor: &mut Editor, col: f32| {
            let (id, dir, _) = root(editor);
            let whole = crate::layout::Rect { row: 0.0, col: 0.0, width: 100.0, height: 100.0 };
            editor.update_tile_split_ratio(id, dir, whole, col, 0.0);
        };
        eval(&mut editor, r#"(select-view "one" (list :cols :remember "side" 0.2 "*c*" 0.8 "*a*"))"#);
        drag_to(&mut editor, 30.0);
        let one = root(&editor).2;
        eval(&mut editor, r#"(select-view "two" (list :cols :remember "side" 0.2 "*c*" 0.8 "*b*"))"#);
        assert_eq!(root(&editor).2, one, "a view built later starts at the dragged width");
        drag_to(&mut editor, 45.0);
        let two = root(&editor).2;
        assert_ne!(two, one);
        eval(&mut editor, r#"(select-view "one")"#);
        assert_eq!(shown_buffers(&editor), ["*c*", "*a*"]);
        assert_eq!(root(&editor).2, two, "the first view comes back at the width dragged in the second");
    }

    #[test]
    fn a_tile_moves_beside_another_and_a_new_buffer_docks_as_a_tile() {
        use crate::tile::TileDropEdge;
        let mut editor = editor();
        editor.update_tile_rects(80, 30);
        let rect_of = |editor: &Editor, name: &str| {
            let idx = editor.buffers.iter().position(|b| b.name == name).unwrap();
            let id = editor.tile_root.content.find_leaf_by_buffer_idx(idx).unwrap().id;
            (id, editor.tile_rect(id).unwrap())
        };
        // *b* onto the left half of *a*.
        let (a, a_rect) = rect_of(&editor, "*a*");
        let drop = editor.tile_drop_at("*b*", a_rect.col + 0.5, a_rect.row + a_rect.height * 0.5);
        assert_eq!(drop, Some((a, TileDropEdge::Left)));
        editor.move_tile("*b*", a, TileDropEdge::Left);
        assert_eq!(shown_buffers(&editor), ["*b*", "*a*"]);
        // A tile cannot drop onto itself.
        let (b, b_rect) = rect_of(&editor, "*b*");
        assert_eq!(editor.tile_drop_at("*b*", b_rect.col + 0.5, b_rect.row + 0.5), None);
        let _ = b;
        // *c* is not in the view: it comes in as a new tile under *a*.
        editor.move_tile("*c*", a, TileDropEdge::Bottom);
        assert_eq!(shown_buffers(&editor), ["*b*", "*a*", "*c*"]);
    }

    #[test]
    fn a_click_on_a_draggable_tab_selects_it() {
        use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
        let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
        editor.set_layout_viewport(60, 20);
        editor.update_tile_rects(60, 20);
        eval(
            &mut editor,
            r#"
            (def picked 0)
            (effect-buffer "*rail*"
              (v-stack :width :fill :height :fill
                (tab :key "rail-tab" :label "jaki 1" :width 20
                  :drag-type "tile" :drag-payload (dict :buffer "*rail*")
                  :on-select (lambda () (set! picked (+ picked 1))))))
            (set-window-buffer "*rail*")
            "#,
        );
        let _ = crate::ui::frame::build_tiled_render_frame_borderless(&mut editor, 60, 20);
        let rect = editor.tile_rect(editor.active_tile).unwrap();
        let (col, row) = (rect.col + 4.0, rect.row + 1.0);
        for kind in [MouseEventKind::Down(MouseButton::Left), MouseEventKind::Up(MouseButton::Left)] {
            let event = MouseEvent { kind, column: col as u16, row: row as u16, modifiers: KeyModifiers::NONE };
            editor.handle_tiled_mouse_precise(event, col, row, 0);
        }
        editor.refresh_runtime_side_effects();
        let picked = editor.runtime_mut().eval_str("picked").unwrap().unwrap_or(Value::Nil);
        assert_eq!(picked, Value::Number(1.0), "the release selects the tab");
    }

    #[test]
    fn dragging_a_tile_header_moves_the_tile() {
        use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
        let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
        editor.set_layout_viewport(80, 30);
        editor.update_tile_rects(80, 30);
        eval(
            &mut editor,
            r#"
            (effect-buffer "*a*" (box :width 4 :height 4))
            (effect-buffer "*b*" (box :width 4 :height 4))
            (effect-buffer "*a-header*"
              (h-stack :width :fill :height :fill
                (box :key "a-handle" :width :fill :height :fill
                  :on-click (lambda (event) nil)
                  :drag-type "tile" :drag-payload (dict :buffer "*a*"))))
            (set-layout (list :cols 0.5 "*a*" 0.5 "*b*"))
            (set-buffer-header "*a*" "*a-header*" :rows 2)
            "#,
        );
        editor.update_tile_rects(80, 30);
        let _ = crate::ui::frame::build_tiled_render_frame_borderless(&mut editor, 80, 30);
        let tile_of = |editor: &Editor, name: &str| {
            let idx = editor.buffers.iter().position(|b| b.name == name).unwrap();
            let id = editor.tile_root.content.find_leaf_by_buffer_idx(idx).unwrap().id;
            editor.tile_rect(id).unwrap()
        };
        let a = tile_of(&editor, "*a*");
        let b = tile_of(&editor, "*b*");
        // Press in *a*'s header, drag to *b*'s right edge, release.
        let path = [
            (MouseEventKind::Down(MouseButton::Left), a.col + 6.0, a.row + 1.0),
            (MouseEventKind::Drag(MouseButton::Left), a.col + 12.0, a.row + 3.0),
            (MouseEventKind::Drag(MouseButton::Left), b.col + b.width - 2.0, b.row + b.height * 0.5),
            (MouseEventKind::Up(MouseButton::Left), b.col + b.width - 2.0, b.row + b.height * 0.5),
        ];
        for (kind, col, row) in path {
            let event = MouseEvent { kind, column: col as u16, row: row as u16, modifiers: KeyModifiers::NONE };
            editor.handle_tiled_mouse_precise(event, col, row, 0);
        }
        assert_eq!(shown_buffers(&editor), ["*b*", "*a*"], "*a* moved to *b*'s right");
    }

    #[test]
    fn a_rail_tab_dragged_onto_another_reaches_its_on_drop_with_the_half() {
        use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
        let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
        editor.set_layout_viewport(80, 30);
        editor.update_tile_rects(80, 30);
        eval(
            &mut editor,
            r#"
            (def log (list))
            (effect-buffer "*a*" (box :width 4 :height 4))
            (effect-buffer "*rail*"
              (v-stack :width :fill :height :fill :gap 0.25
                (each (list "one" "two") |n|
                  (tab :key (str "rail-" n) :label n :width 15 :height 2
                    :drag-type "view-tab" :drag-payload (dict :view n)
                    :drop-types (list "view-tab")
                    :on-drop (lambda (e) (set! log (append log (list n (get (get e :payload) :view) (> (get e :v) 0.5)))))))))
            (set-layout (list :cols 0.7 "*a*" 0.3 (list :buf "*rail*" :borderless true)))
            "#,
        );
        editor.update_tile_rects(80, 30);
        let _ = crate::ui::frame::build_tiled_render_frame_borderless(&mut editor, 80, 30);
        let rail = editor.tile_rect(editor.tile_root.content_leaf_ids()[1]).unwrap();
        let (content_col, content_row, _, _) = editor.tile_content_area(editor.tile_root.content_leaf_ids()[1], 0).unwrap();
        let (c, r) = (content_col as f32, content_row as f32);
        let _ = rail;
        // Press on "one" (rows 0..2), drag to the lower half of "two" (2.25..4.25).
        let path = [
            (MouseEventKind::Down(MouseButton::Left), c + 4.0, r + 1.0),
            (MouseEventKind::Drag(MouseButton::Left), c + 4.0, r + 2.0),
            (MouseEventKind::Drag(MouseButton::Left), c + 4.0, r + 3.8),
        ];
        for (kind, col, row) in path {
            let event = MouseEvent { kind, column: col as u16, row: row as u16, modifiers: KeyModifiers::NONE };
            editor.handle_tiled_mouse_precise(event, col, row, 0);
        }
        let ghost = editor.tile_drag_ghost_tab().expect("the tab follows the pointer");
        assert_eq!(ghost.label, "one");
        assert!((ghost.rect.width - 15.0).abs() < 0.01, "tab-sized: {}", ghost.rect.width);
        assert!((ghost.rect.col - c).abs() < 0.01, "held where it was grabbed: {} vs {c}", ghost.rect.col);
        let (col, row) = (c + 4.0, r + 3.8);
        let event = MouseEvent { kind: MouseEventKind::Up(MouseButton::Left), column: col as u16, row: row as u16, modifiers: KeyModifiers::NONE };
        editor.handle_tiled_mouse_precise(event, col, row, 0);
        editor.refresh_runtime_side_effects();
        assert!(editor.tile_drag_ghost_tab().is_none());
        let log = editor.runtime_mut().eval_str("log").unwrap().unwrap_or(Value::Nil);
        assert_eq!(crate::vm::format_lisp_value(&log), r#"("two" "one" true)"#);
    }

    #[test]
    fn right_clicking_a_rail_tab_reaches_its_on_right_click() {
        use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
        let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
        editor.set_layout_viewport(80, 30);
        editor.update_tile_rects(80, 30);
        eval(
            &mut editor,
            r#"
            (def log (list))
            (effect-buffer "*a*" (box :width 4 :height 4))
            (effect-buffer "*rail*"
              (v-stack :width :fill :height :fill :gap 0.25
                (tab :key "rail-one" :label "one" :width 15
                  :drag-type "view-tab" :drag-payload (dict :view "one")
                  :on-select (lambda () (set! log (append log (list "select"))))
                  :on-close (lambda () (set! log (append log (list "close"))))
                  :on-right-click (lambda (e) (set! log (append log (list "menu")))))))
            (set-layout (list :cols 0.25 (list :buf "*rail*" :borderless true) 0.75 "*a*"))
            "#,
        );
        editor.update_tile_rects(80, 30);
        let _ = crate::ui::frame::build_tiled_render_frame_borderless(&mut editor, 80, 30);
        let rail = editor.tile_rect(editor.tile_root.content_leaf_ids()[0]).unwrap();
        let (col, row) = (rail.col + 4.0, rail.row + 0.9);
        for kind in [MouseEventKind::Down(MouseButton::Right), MouseEventKind::Up(MouseButton::Right)] {
            let event = MouseEvent { kind, column: col as u16, row: row as u16, modifiers: KeyModifiers::NONE };
            editor.handle_tiled_mouse_precise(event, col, row, 0);
        }
        editor.refresh_runtime_side_effects();
        let log = editor.runtime_mut().eval_str("log").unwrap().unwrap_or(Value::Nil);
        assert_eq!(crate::vm::format_lisp_value(&log), "(\"menu\")");
    }

    #[test]
    fn the_close_button_of_a_draggable_rail_tab_hits_where_it_draws() {
        use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
        let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
        editor.set_layout_viewport(80, 30);
        editor.update_tile_rects(80, 30);
        eval(
            &mut editor,
            r#"
            (def log (list))
            (effect-buffer "*a*" (box :width 4 :height 4))
            (effect-buffer "*rail*"
              (v-stack :width :fill :height :fill :gap 0.6 :padding 0.4
                (label "views")
                (tab :key "rail-main" :label "main" :width 15)
                (tab :key "rail-one" :label "one" :width 15
                  :drag-type "view-tab" :drag-payload (dict :view "one")
                  :on-select (lambda () (set! log (append log (list "select"))))
                  :on-close (lambda () (set! log (append log (list "close")))))))
            (set-layout (list :cols 0.7 "*a*" 0.3 (list :buf "*rail*" :borderless true)))
            "#,
        );
        editor.update_tile_rects(80, 30);
        let _ = crate::ui::frame::build_tiled_render_frame_borderless(&mut editor, 80, 30);
        // The rail sits right of *a*, away from the window's origin.
        let rail_id = editor.tile_root.content_leaf_ids()[1];
        let rail = editor.tile_rect(rail_id).unwrap();
        assert!(rail.col > 10.0);
        // The tab's close button, in screen cells, from its laid-out rect.
        let idx = editor.buffers.iter().position(|b| b.name == "*rail*").unwrap();
        let leaf = editor.tile_root.content.find_leaf_by_buffer_idx(idx).unwrap();
        fn find(node: &crate::layout::LayoutNode, key: &str) -> Option<crate::layout::Rect> {
            if node.stable_key.as_deref().is_some_and(|k| k.ends_with(key)) {
                return Some(node.rect);
            }
            node.children.iter().find_map(|c| find(c, key))
        }
        let tab = find(leaf.cached_layout.as_ref().unwrap(), "rail-one").expect("tab laid out");
        let layout = crate::tile::tile_tab_layout_in(tab, "one", None, None, true, false, true);
        let close = layout.close_rect.expect("closable");
        let (content_col, content_row, _, _) = editor.tile_content_area(rail_id, 0).unwrap();
        let col = content_col as f32 + close.col + close.width * 0.5;
        let row = content_row as f32 + close.row + close.height * 0.5;
        let _ = rail;
        for kind in [MouseEventKind::Down(MouseButton::Left), MouseEventKind::Up(MouseButton::Left)] {
            let event = MouseEvent { kind, column: col as u16, row: row as u16, modifiers: KeyModifiers::NONE };
            editor.handle_tiled_mouse_precise(event, col, row, 0);
        }
        editor.refresh_runtime_side_effects();
        let log = editor.runtime_mut().eval_str("log").unwrap().unwrap_or(Value::Nil);
        assert_eq!(crate::vm::format_lisp_value(&log), "(\"close\")");
    }

    #[test]
    fn a_stashed_view_keeps_its_buffers_when_an_earlier_buffer_is_removed() {
        let mut editor = editor();
        eval(
            &mut editor,
            r#"
            (effect-buffer "*a*" (box :width 4 :height 4))
            (effect-buffer "*b*" (box :width 4 :height 4))
            (effect-buffer "*c*" (box :width 4 :height 4))
            (set-layout (list :cols 0.5 "*b*" 0.5 "*c*"))
            (select-view "other" "*c*")
            (select-view "main")
            "#,
        );
        assert!(editor.remove_buffer_by_name("*a*"));
        eval(&mut editor, r#"(select-view "other")"#);
        assert_eq!(shown_buffers(&editor), ["*c*"], "still *c*, not the buffer after it");
    }

    #[test]
    fn view_buffers_follow_the_tiles_and_the_hook_hears_a_switch() {
        let mut editor = editor();
        eval(
            &mut editor,
            r#"
            (def heard 0)
            (add-hook "view-tiles-changed" "test" (lambda () (set! heard (+ heard 1))))
            (effect-buffer "*a*" (box :width 4 :height 4))
            (effect-buffer "*b*" (box :width 4 :height 4))
            (effect-buffer "*c*" (box :width 4 :height 4))
            (set-layout (list :cols 0.5 "*a*" 0.5 "*b*"))
            "#,
        );
        editor.refresh_runtime_side_effects();
        let list = |editor: &mut Editor, src: &str| {
            let value = editor.runtime_mut().eval_str(src).unwrap().unwrap_or(Value::Nil);
            crate::vm::format_lisp_value(&value)
        };
        assert_eq!(list(&mut editor, r#"(view-buffers "main")"#), r#"("*a*" "*b*")"#);
        let before = list(&mut editor, "heard");
        eval(&mut editor, r#"(select-view "other" "*c*")"#);
        assert_eq!(list(&mut editor, r#"(view-buffers "other")"#), r#"("*c*")"#);
        assert_eq!(list(&mut editor, r#"(view-buffers "main")"#), r#"("*a*" "*b*")"#, "a stashed view keeps its list");
        eval(&mut editor, r#"(set-window-buffer "*a*")"#);
        assert_eq!(list(&mut editor, r#"(view-buffers "other")"#), r#"("*a*")"#);
        assert_ne!(list(&mut editor, "heard"), before, "the hook ran");
        assert_eq!(list(&mut editor, r#"(view-buffers "nowhere")"#), "nil");
    }

    #[test]
    fn view_arrangement_reports_the_tree_as_it_stands() {
        let mut editor = editor();
        eval(&mut editor, r#"(select-view "other" (list :rows 0.25 "*a*" 0.75 "*c*"))"#);
        let show = |editor: &mut Editor, src: &str| {
            let value = editor.runtime_mut().eval_str(src).unwrap().unwrap_or(Value::Nil);
            crate::vm::format_lisp_value(&value)
        };
        assert_eq!(show(&mut editor, r#"(view-arrangement "other")"#), r#"(:rows 0.25 "*a*" 0.75 "*c*")"#);
        assert_eq!(
            show(&mut editor, r#"(view-arrangement "main")"#),
            r#"(:cols 0.5 "*a*" 0.5 "*b*")"#,
            "a stashed view keeps its tree"
        );
        // A regrouping that keeps the buffers in the same order (and a new
        // ratio) is still a new arrangement.
        eval(&mut editor, r#"(select-view "main")"#);
        eval(&mut editor, r#"(set-layout (list :rows 0.3 "*a*" 0.7 "*b*"))"#);
        assert_eq!(
            show(&mut editor, r#"(view-arrangement "main")"#),
            r#"(:rows 0.3 "*a*" 0.7 "*b*")"#,
            "same buffers, same order, new shape"
        );
        assert_eq!(show(&mut editor, r#"(view-arrangement "nowhere")"#), "nil");
    }

    /// The `:label`s in the layout a tile shows `buffer` with, after a frame.
    fn shown_labels(editor: &mut Editor, buffer: &str) -> Vec<String> {
        fn walk(node: &crate::layout::LayoutNode, out: &mut Vec<String>) {
            if let Some(Value::String(label)) = node.props.get("label") {
                out.push(label.clone());
            }
            node.children.iter().for_each(|child| walk(child, out));
        }
        let _ = crate::ui::frame::build_tiled_render_frame_borderless(editor, 80, 30);
        let idx = editor.buffers.iter().position(|b| b.name == buffer).unwrap();
        let leaf = editor.tile_root.content.find_leaf_by_buffer_idx(idx).unwrap();
        let mut out = Vec::new();
        if let Some(layout) = leaf.cached_layout.as_ref() {
            walk(layout, &mut out);
        }
        out
    }

    #[test]
    fn a_shared_rail_comes_back_current_in_a_view_that_was_away() {
        let mut editor = editor();
        eval(
            &mut editor,
            r#"
            (defstate names (list "main" "a"))
            (effect-buffer "*rail*"
              (v-stack :width :fill :height :fill
                (each names |n| (tab :key (str "t-" n) :label n :width 15))))
            (effect-buffer "*a*" (box :width 4 :height 4))
            (effect-buffer "*b*" (box :width 4 :height 4))
            (set-layout (list :cols 0.25 (list :buf "*rail*" :borderless true) 0.75 "*a*"))
            "#,
        );
        editor.update_tile_rects(80, 30);
        assert_eq!(shown_labels(&mut editor, "*rail*"), ["main", "a"]);
        eval(&mut editor, r#"(select-view "other" (list :cols 0.25 (list :buf "*rail*" :borderless true) 0.75 "*b*"))"#);
        assert_eq!(shown_labels(&mut editor, "*rail*"), ["main", "a"]);
        eval(&mut editor, r#"(set! names (list "main" "b"))"#);
        editor.refresh_runtime_side_effects();
        assert_eq!(shown_labels(&mut editor, "*rail*"), ["main", "b"], "the view showing follows");
        // seq-layout relays main out while it is away (applied on return).
        eval(&mut editor, r#"(set-layout (list :cols 0.25 (list :buf "*rail*" :borderless true) 0.75 "*a*"))"#);
        eval(&mut editor, r#"(select-view "main")"#);
        assert_eq!(shown_labels(&mut editor, "*rail*"), ["main", "b"], "main's rail is not the old one");
    }

    #[test]
    fn a_shared_rail_that_was_the_active_tile_comes_back_current() {
        let mut editor = editor();
        eval(
            &mut editor,
            r#"
            (defstate names (list "main" "a"))
            (effect-buffer "*rail*"
              (v-stack :width :fill :height :fill
                (each names |n| (tab :key (str "t-" n) :label n :width 15))))
            (effect-buffer "*a*" (box :width 4 :height 4))
            (effect-buffer "*b*" (box :width 4 :height 4))
            (set-layout (list :cols 0.25 (list :buf "*rail*" :borderless true) 0.75 "*a*"))
            "#,
        );
        editor.update_tile_rects(80, 30);
        assert_eq!(shown_labels(&mut editor, "*rail*"), ["main", "a"]);
        // Leaving main from its rail (a click there) makes the rail active.
        let rail = editor.tile_root.content_leaf_ids()[0];
        editor.route_event_to_tile(rail, 0, true, |_| ());
        eval(&mut editor, r#"(select-view "other" (list :cols 0.25 (list :buf "*rail*" :borderless true) 0.75 "*b*"))"#);
        eval(&mut editor, r#"(set! names (list "main" "b" "c"))"#);
        editor.refresh_runtime_side_effects();
        assert_eq!(shown_labels(&mut editor, "*rail*"), ["main", "b", "c"]);
        eval(&mut editor, r#"(select-view "main")"#);
        assert_eq!(shown_labels(&mut editor, "*rail*"), ["main", "b", "c"], "main's rail is not the old one");
    }

    #[test]
    fn a_tile_header_dropped_on_a_rail_tab_reaches_its_on_drop() {
        use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
        let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
        editor.set_layout_viewport(80, 30);
        editor.update_tile_rects(80, 30);
        eval(
            &mut editor,
            r#"
            (def log (list))
            (effect-buffer "*a*" (box :width 4 :height 4))
            (effect-buffer "*a-header*"
              (h-stack :width :fill :height :fill
                (box :key "a-handle" :width :fill :height :fill
                  :on-click (lambda (event) nil)
                  :drag-type "tile" :drag-payload (dict :buffer "*a*"))))
            (effect-buffer "*rail*"
              (v-stack :width :fill :height :fill
                (tab :key "rail-viz" :label "viz" :width 15
                  :drop-types (list "tile")
                  :on-drop (lambda (event)
                             (set! log (append log (list (get (get event :payload) :buffer))))))))
            (set-layout (list :cols 0.25 (list :buf "*rail*" :borderless true) 0.75 "*a*"))
            (set-buffer-header "*a*" "*a-header*" :rows 2)
            "#,
        );
        editor.update_tile_rects(80, 30);
        let _ = crate::ui::frame::build_tiled_render_frame_borderless(&mut editor, 80, 30);
        let rail = editor.tile_rect(editor.tile_root.content_leaf_ids()[0]).unwrap();
        let a = editor.tile_rect(editor.tile_root.content_leaf_ids()[1]).unwrap();
        let path = [
            (MouseEventKind::Down(MouseButton::Left), a.col + 6.0, a.row + 1.0),
            (MouseEventKind::Drag(MouseButton::Left), a.col + 12.0, a.row + 3.0),
            (MouseEventKind::Drag(MouseButton::Left), rail.col + 4.0, rail.row + 0.9),
        ];
        for (kind, col, row) in path {
            let event = MouseEvent { kind, column: col as u16, row: row as u16, modifiers: KeyModifiers::NONE };
            editor.handle_tiled_mouse_precise(event, col, row, 0);
        }
        assert!(crate::widget_render::active_drop_hover_target().is_some(), "the tab would take it");
        let ghost = editor.tile_drag_ghost_tab().expect("the tile's tab follows the pointer");
        assert_eq!(ghost.label, "*a*", "no :label in the payload: the buffer's name");
        assert!(ghost.rect.col < rail.col + 4.0 && rail.col + 4.0 < ghost.rect.col + ghost.rect.width);
        let (col, row) = (rail.col + 4.0, rail.row + 0.9);
        let event = MouseEvent {
            kind: MouseEventKind::Up(MouseButton::Left), column: col as u16, row: row as u16,
            modifiers: KeyModifiers::NONE,
        };
        editor.handle_tiled_mouse_precise(event, col, row, 0);
        editor.refresh_runtime_side_effects();
        let log = editor.runtime_mut().eval_str("log").unwrap().unwrap_or(Value::Nil);
        assert_eq!(crate::vm::format_lisp_value(&log), "(\"*a*\")");
        assert_eq!(shown_buffers(&editor), ["*rail*", "*a*"], "the tile stays put");
        assert!(editor.tile_drag_ghost_tab().is_none(), "the tab goes with the release");
    }

    #[test]
    fn dragging_a_tab_from_another_tile_docks_its_buffer() {
        use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
        let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
        editor.set_layout_viewport(80, 30);
        editor.update_tile_rects(80, 30);
        eval(
            &mut editor,
            r#"
            (effect-buffer "*a*" (box :width 4 :height 4))
            (effect-buffer "*c*" (box :width 4 :height 4))
            (effect-buffer "*rail*"
              (v-stack :width :fill :height :fill
                (tab :key "rail-c" :label "c" :width 15
                  :drag-type "tile" :drag-payload (dict :buffer "*c*"))))
            (set-layout (list :cols 0.25 (list :buf "*rail*" :borderless true) 0.75 "*a*"))
            "#,
        );
        editor.update_tile_rects(80, 30);
        let _ = crate::ui::frame::build_tiled_render_frame_borderless(&mut editor, 80, 30);
        let rail = editor.tile_rect(editor.tile_root.content_leaf_ids()[0]).unwrap();
        let a = editor.tile_rect(editor.tile_root.content_leaf_ids()[1]).unwrap();
        let path = [
            (MouseEventKind::Down(MouseButton::Left), rail.col + 4.0, rail.row + 1.0),
            (MouseEventKind::Drag(MouseButton::Left), rail.col + 9.0, rail.row + 4.0),
            (MouseEventKind::Drag(MouseButton::Left), a.col + a.width * 0.5, a.row + a.height - 1.0),
            (MouseEventKind::Up(MouseButton::Left), a.col + a.width * 0.5, a.row + a.height - 1.0),
        ];
        for (kind, col, row) in path {
            let event = MouseEvent { kind, column: col as u16, row: row as u16, modifiers: KeyModifiers::NONE };
            editor.handle_tiled_mouse_precise(event, col, row, 0);
        }
        assert_eq!(shown_buffers(&editor), ["*rail*", "*a*", "*c*"], "*c* docked under *a*");
    }

    #[test]
    fn clicking_one_of_several_draggable_tabs_selects_only_it() {
        use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
        let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
        editor.set_layout_viewport(60, 20);
        editor.update_tile_rects(60, 20);
        eval(
            &mut editor,
            r#"
            (def log (list))
            (def items (list "one" "two"))
            (effect-buffer "*rail*"
              (v-stack :width :fill :height :fill :gap 0.25
                (each items |name|
                  (tab :key (str "rail-" name) :label name :width 20
                    :drag-type "tile" :drag-payload (dict :buffer name)
                    :on-select (lambda () (set! log (append log (list (str "select " name)))))
                    :on-close (lambda () (set! log (append log (list (str "close " name)))))))))
            (set-window-buffer "*rail*")
            "#,
        );
        let _ = crate::ui::frame::build_tiled_render_frame_borderless(&mut editor, 60, 20);
        let rect = editor.tile_rect(editor.active_tile).unwrap();
        let (col, row) = (rect.col + 4.0, rect.row + 0.9);
        for kind in [MouseEventKind::Down(MouseButton::Left), MouseEventKind::Up(MouseButton::Left)] {
            let event = MouseEvent { kind, column: col as u16, row: row as u16, modifiers: KeyModifiers::NONE };
            editor.handle_tiled_mouse_precise(event, col, row, 0);
        }
        editor.refresh_runtime_side_effects();
        let log = editor.runtime_mut().eval_str("log").unwrap().unwrap_or(Value::Nil);
        assert_eq!(crate::vm::format_lisp_value(&log), "(\"select one\")");
    }

    #[test]
    fn set_layout_from_another_view_waits_for_main() {
        let mut editor = editor();
        eval(&mut editor, r#"(select-view "viz" "*c*")"#);
        eval(&mut editor, r#"(set-layout (list :rows 0.5 "*b*" 0.5 "*c*"))"#);
        assert_eq!(shown_buffers(&editor), ["*c*"], "viz is not rebuilt");
        eval(&mut editor, r#"(select-view "main")"#);
        assert_eq!(shown_buffers(&editor), ["*b*", "*c*"]);
    }

    #[test]
    fn a_new_view_without_a_spec_shows_the_active_buffer_and_the_showing_view_cannot_go() {
        let mut editor = editor();
        let active = editor.buffers[editor.active_buffer_idx()].name.clone();
        eval(&mut editor, r#"(select-view "scratch")"#);
        assert_eq!(shown_buffers(&editor), [active]);
        assert!(editor.delete_view("scratch").is_err());
        eval(&mut editor, r#"(select-view "main") (delete-view "scratch")"#);
        assert_eq!(editor.view_names(), ["main"]);
    }

    #[test]
    fn resizing_near_a_tile_header_resizes_instead_of_dragging_the_tile() {
        use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
        let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
        editor.set_layout_cell_dimensions(9.0, 18.0);
        editor.set_layout_viewport(80, 30);
        editor.update_tile_rects(80, 30);
        eval(
            &mut editor,
            r#"
            (effect-buffer "*a*" (box :width 4 :height 4))
            (effect-buffer "*b*" (box :width 4 :height 4))
            (effect-buffer "*b-header*"
              (h-stack :width :fill :height :fill
                (tab :key "b-handle" :label "b" :width 12 :height 2
                  :drag-type "tile" :drag-payload (dict :buffer "*b*"))))
            (set-layout (list :rows :gap 1 0.5 "*a*" 0.5 "*b*"))
            (set-buffer-header "*b*" "*b-header*" :rows 2)
            "#,
        );
        editor.update_tile_rects(80, 30);
        let _ = crate::ui::frame::build_tiled_render_frame_borderless(&mut editor, 80, 30);
        let tile_id_of = |editor: &Editor, name: &str| {
            let idx = editor.buffers.iter().position(|b| b.name == name).unwrap();
            editor.tile_root.content.find_leaf_by_buffer_idx(idx).unwrap().id
        };
        let send = |editor: &mut Editor, kind: MouseEventKind, col: f32, row: f32| {
            let event = MouseEvent { kind, column: col as u16, row: row as u16, modifiers: KeyModifiers::NONE };
            editor.handle_tiled_mouse_precise(event, col, row, 0);
        };
        let b_id = tile_id_of(&editor, "*b*");
        let b_header = editor.tile_rect(editor.tile_root.header_of(b_id).unwrap()).unwrap();
        let initial_ratio = match &editor.tile_root.content {
            crate::tile::TileNode::Split(split) => split.ratio,
            _ => panic!("expected horizontal split"),
        };

        // Just inside the top edge of *b*'s header, where the resize cursor shows:
        // dragging must resize the split rather than starting a tile header drag.
        let edge_col = b_header.col + 4.0;
        let edge_row = b_header.row + 0.05;
        send(&mut editor, MouseEventKind::Moved, edge_col, edge_row);
        assert_eq!(editor.widget_cursor(), crate::widget_render::WidgetCursor::NsResize);
        send(&mut editor, MouseEventKind::Down(MouseButton::Left), edge_col, edge_row);
        send(&mut editor, MouseEventKind::Drag(MouseButton::Left), edge_col, edge_row - 4.0);
        assert!(editor.tile_drag_ghost_tab().is_none(), "resizing must not drag the tile header");
        send(&mut editor, MouseEventKind::Up(MouseButton::Left), edge_col, edge_row - 4.0);

        let resized_ratio = match &editor.tile_root.content {
            crate::tile::TileNode::Split(split) => split.ratio,
            _ => panic!("expected horizontal split"),
        };
        assert!(resized_ratio < initial_ratio - 0.05, "ratio should shrink: {initial_ratio} -> {resized_ratio}");
        assert_eq!(shown_buffers(&editor), ["*a*", "*b*"], "tile order must remain unchanged");

        // Truly on top of *b*'s header grab region: no resize cursor, and dragging moves *b*.
        editor.update_tile_rects(80, 30);
        let _ = crate::ui::frame::build_tiled_render_frame_borderless(&mut editor, 80, 30);
        let a = editor.tile_rect(tile_id_of(&editor, "*a*")).unwrap();
        let b_header = editor.tile_rect(editor.tile_root.header_of(b_id).unwrap()).unwrap();
        let grab_col = b_header.col + 4.0;
        let grab_row = b_header.row + b_header.height * 0.5;
        send(&mut editor, MouseEventKind::Moved, grab_col, grab_row);
        assert_ne!(editor.widget_cursor(), crate::widget_render::WidgetCursor::NsResize);
        send(&mut editor, MouseEventKind::Down(MouseButton::Left), grab_col, grab_row);
        send(&mut editor, MouseEventKind::Drag(MouseButton::Left), a.col + 2.0, a.row + a.height * 0.5);
        assert!(editor.tile_drag_ghost_tab().is_some(), "header grab must start the move-panel flow");
        send(&mut editor, MouseEventKind::Up(MouseButton::Left), a.col + 2.0, a.row + a.height * 0.5);
        assert_eq!(shown_buffers(&editor), ["*b*", "*a*"], "*b* moved to *a*'s left");
    }

    #[test]
    fn vertical_split_gap_and_edge_near_header_resizes_while_header_grab_moves() {
        use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
        let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
        editor.set_layout_cell_dimensions(9.0, 18.0);
        editor.set_layout_viewport(80, 30);
        editor.update_tile_rects(80, 30);
        eval(
            &mut editor,
            r#"
            (effect-buffer "*a*" (box :width 4 :height 4))
            (effect-buffer "*b*" (box :width 4 :height 4))
            (effect-buffer "*b-header*"
              (h-stack :width :fill :height :fill
                (tab :key "b-handle" :label "b" :width 12 :height 2
                  :drag-type "tile" :drag-payload (dict :buffer "*b*"))))
            (set-layout (list :cols :gap 1 0.5 "*a*" 0.5 "*b*"))
            (set-buffer-header "*b*" "*b-header*" :rows 2)
            "#,
        );
        editor.update_tile_rects(80, 30);
        let _ = crate::ui::frame::build_tiled_render_frame_borderless(&mut editor, 80, 30);
        let tile_id_of = |editor: &Editor, name: &str| {
            let idx = editor.buffers.iter().position(|b| b.name == name).unwrap();
            editor.tile_root.content.find_leaf_by_buffer_idx(idx).unwrap().id
        };
        let send = |editor: &mut Editor, kind: MouseEventKind, col: f32, row: f32| {
            let event = MouseEvent { kind, column: col as u16, row: row as u16, modifiers: KeyModifiers::NONE };
            editor.handle_tiled_mouse_precise(event, col, row, 0);
        };
        let a = editor.tile_rect(tile_id_of(&editor, "*a*")).unwrap();
        let b_id = tile_id_of(&editor, "*b*");
        let b = editor.tile_rect(b_id).unwrap();
        let b_header = editor.tile_rect(editor.tile_root.header_of(b_id).unwrap()).unwrap();

        // Center of the gap between *a* and *b* must show the resize cursor.
        let gap_mid = (a.col + a.width + b.col) * 0.5;
        send(&mut editor, MouseEventKind::Moved, gap_mid, b_header.row + 1.0);
        assert_eq!(editor.widget_cursor(), crate::widget_render::WidgetCursor::EwResize);

        // Just inside the left edge of *b*'s header where the resize cursor shows:
        // dragging must resize the vertical split, not move *b*.
        let edge_col = b_header.col + 0.05;
        let edge_row = b_header.row + 1.0;
        send(&mut editor, MouseEventKind::Moved, edge_col, edge_row);
        assert_eq!(editor.widget_cursor(), crate::widget_render::WidgetCursor::EwResize);
        send(&mut editor, MouseEventKind::Down(MouseButton::Left), edge_col, edge_row);
        send(&mut editor, MouseEventKind::Drag(MouseButton::Left), edge_col + 10.0, edge_row);
        assert!(editor.tile_drag_ghost_tab().is_none(), "resizing must not drag the tile header");
        send(&mut editor, MouseEventKind::Up(MouseButton::Left), edge_col + 10.0, edge_row);
        let resized_ratio = match &editor.tile_root.content {
            crate::tile::TileNode::Split(split) => split.ratio,
            _ => panic!("expected vertical split"),
        };
        assert!(resized_ratio > 0.55, "ratio should grow: {resized_ratio}");

        // Truly on top of *b*'s header grab region: moves *b*.
        editor.update_tile_rects(80, 30);
        let _ = crate::ui::frame::build_tiled_render_frame_borderless(&mut editor, 80, 30);
        let a = editor.tile_rect(tile_id_of(&editor, "*a*")).unwrap();
        let b_header = editor.tile_rect(editor.tile_root.header_of(b_id).unwrap()).unwrap();
        let grab_col = b_header.col + 4.0;
        let grab_row = b_header.row + 1.0;
        send(&mut editor, MouseEventKind::Moved, grab_col, grab_row);
        assert_ne!(editor.widget_cursor(), crate::widget_render::WidgetCursor::EwResize);
        send(&mut editor, MouseEventKind::Down(MouseButton::Left), grab_col, grab_row);
        send(&mut editor, MouseEventKind::Drag(MouseButton::Left), a.col + 2.0, a.row + a.height * 0.5);
        assert!(editor.tile_drag_ghost_tab().is_some());
        send(&mut editor, MouseEventKind::Up(MouseButton::Left), a.col + 2.0, a.row + a.height * 0.5);
        assert_eq!(shown_buffers(&editor), ["*b*", "*a*"]);
    }

    #[test]
    fn fixed_non_resizable_split_above_header_does_not_steal_header_drag() {
        use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
        let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
        editor.set_layout_cell_dimensions(9.0, 18.0);
        editor.set_layout_viewport(80, 30);
        editor.update_tile_rects(80, 30);
        eval(
            &mut editor,
            r#"
            (effect-buffer "*strip*" (box :width 4 :height 2))
            (effect-buffer "*a*" (box :width 4 :height 4))
            (effect-buffer "*b*" (box :width 4 :height 4))
            (effect-buffer "*a-header*"
              (h-stack :width :fill :height :fill
                (tab :key "a-handle" :label "a" :width 12 :height 2
                  :drag-type "tile" :drag-payload (dict :buffer "*a*"))))
            (set-layout
              (list :rows :gap 0.3
                0.05 (list :buf "*strip*" :borderless true :min-height 2 :max-height 2)
                0.95 (list :cols :gap 1 0.5 "*a*" 0.5 "*b*")))
            (set-buffer-header "*a*" "*a-header*" :rows 2)
            "#,
        );
        editor.update_tile_rects(80, 30);
        let _ = crate::ui::frame::build_tiled_render_frame_borderless(&mut editor, 80, 30);
        let tile_id_of = |editor: &Editor, name: &str| {
            let idx = editor.buffers.iter().position(|b| b.name == name).unwrap();
            editor.tile_root.content.find_leaf_by_buffer_idx(idx).unwrap().id
        };
        let send = |editor: &mut Editor, kind: MouseEventKind, col: f32, row: f32| {
            let event = MouseEvent { kind, column: col as u16, row: row as u16, modifiers: KeyModifiers::NONE };
            editor.handle_tiled_mouse_precise(event, col, row, 0);
        };
        let a_id = tile_id_of(&editor, "*a*");
        let a_header = editor.tile_rect(editor.tile_root.header_of(a_id).unwrap()).unwrap();
        let b = editor.tile_rect(tile_id_of(&editor, "*b*")).unwrap();

        // Top edge of *a*'s header directly under the fixed *strip* must not show
        // a resize cursor and must still drag *a* when pulled onto *b*.
        let top_col = a_header.col + 4.0;
        let top_row = a_header.row + 0.05;
        send(&mut editor, MouseEventKind::Moved, top_col, top_row);
        assert_ne!(editor.widget_cursor(), crate::widget_render::WidgetCursor::NsResize);
        send(&mut editor, MouseEventKind::Down(MouseButton::Left), top_col, top_row);
        send(&mut editor, MouseEventKind::Drag(MouseButton::Left), b.col + b.width - 2.0, b.row + b.height * 0.5);
        assert!(editor.tile_drag_ghost_tab().is_some(), "fixed strip must not block header drag");
        send(&mut editor, MouseEventKind::Up(MouseButton::Left), b.col + b.width - 2.0, b.row + b.height * 0.5);
        assert_eq!(shown_buffers(&editor), ["*strip*", "*b*", "*a*"]);
    }

    #[test]
    fn hovering_cursor_widget_in_inactive_tile_shows_its_cursor() {
        use crossterm::event::{KeyModifiers, MouseEvent, MouseEventKind};
        let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
        editor.set_layout_cell_dimensions(9.0, 18.0);
        editor.set_layout_viewport(80, 30);
        editor.update_tile_rects(80, 30);
        eval(
            &mut editor,
            r#"
            (effect-buffer "*seq*" (box :width :fill :height :fill))
            (effect-buffer "*mixer*"
              (v-stack :width :fill :height :fill :gap 0
                (box :width :fill :height 5)
                (box :key "divider" :width :fill :height 2 :cursor :ns-resize
                  :on-mouse-down (lambda (e) nil)
                  (box :width :fill :height 0.1))
                (box :width :fill :height 5)))
            (set-layout (list :rows
              0.5 (list :buf "*seq*" :hide-status true)
              0.5 (list :buf "*mixer*" :hide-status true)))
            "#,
        );
        editor.update_tile_rects(80, 30);
        let _ = crate::ui::frame::build_tiled_render_frame_borderless(&mut editor, 80, 30);

        let tile_id_of = |editor: &Editor, name: &str| {
            let idx = editor.buffers.iter().position(|b| b.name == name).unwrap();
            editor.tile_root.content.find_leaf_by_buffer_idx(idx).unwrap().id
        };
        let seq_id = tile_id_of(&editor, "*seq*");
        let mixer_id = tile_id_of(&editor, "*mixer*");
        editor.switch_active_tile(seq_id);
        assert_eq!(editor.active_tile, seq_id);

        let mixer_rect = editor.tile_rect(mixer_id).unwrap();
        let send_move = |editor: &mut Editor, col: f32, row: f32| {
            let event = MouseEvent {
                kind: MouseEventKind::Moved,
                column: col as u16,
                row: row as u16,
                modifiers: KeyModifiers::NONE,
            };
            editor.handle_tiled_mouse_precise(event, col, row, 0);
        };

        // Hover over the :ns-resize divider inside the INACTIVE *mixer* tile.
        send_move(&mut editor, mixer_rect.col + 10.0, mixer_rect.row + 6.0);
        assert_eq!(
            editor.widget_cursor(),
            crate::widget_render::WidgetCursor::NsResize,
            "hovering a :ns-resize widget in an inactive tile should show NsResize"
        );
        assert_eq!(editor.active_tile, seq_id, "hovering must not change active tile");

        // Moving onto a plain region of the inactive tile resets cursor to Default.
        send_move(&mut editor, mixer_rect.col + 10.0, mixer_rect.row + 2.0);
        assert_eq!(
            editor.widget_cursor(),
            crate::widget_render::WidgetCursor::Default
        );
    }
}
