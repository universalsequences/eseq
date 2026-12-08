//! The titlebar slot: a UI buffer mounted in the window's titlebar band by
//! `set-titlebar`, outside the user's tile tree (epic eseq-9ocu).
//!
//! The slot is an ordinary `TileLeaf` held beside the split tree
//! (`TileTree::titlebar`), so layout caching, reactive sync and rendering
//! treat it like any inactive tile. What differs is focus. Input is routed
//! to it the way the overlay and modal paths route to an inactive owner: the
//! titlebar is made active for the one event and activity is handed back, so
//! clicking the transport never moves the active tile. A widget that takes
//! input (a number picker, a dropdown) keeps the titlebar's own focus, which
//! then sees each key first; Enter, Escape, Tab, or a click anywhere else
//! releases it. Buttons act without holding focus.

use super::*;
use crate::runtime::{BottomBarSpec, TitlebarSpec};

/// Widgets that keep the titlebar's keyboard focus after a click.
fn titlebar_widget_holds_focus(node: &LayoutNode) -> bool {
    widget_focus::node_captures_text_input(node)
        || matches!(
            node.widget_type.as_str(),
            "number-picker" | "number-picker-tri" | "knob-number" | "dropdown"
        )
}

impl Editor {
    /// Name of the buffer mounted in the titlebar, if any.
    pub fn titlebar_buffer_name(&self) -> Option<&str> {
        let leaf = self.tile_root.titlebar.as_ref()?;
        self.buffers.get(leaf.buffer_idx).map(|buffer| buffer.name.as_str())
    }

    pub(super) fn mount_titlebar(&mut self, spec: TitlebarSpec) -> Result<(), String> {
        let buffer_idx = self
            .buffers
            .iter()
            .position(|buffer| buffer.name == spec.buffer)
            .ok_or_else(|| format!("no buffer named '{}'", spec.buffer))?;
        if self.tile_root.content.find_leaf_by_buffer_idx(buffer_idx).is_some() {
            return Err(format!("'{}' is already showing in a tile", spec.buffer));
        }
        // Layout code remounts on every layout change; an unchanged mount is free.
        if self.tile_root.titlebar.as_ref().is_some_and(|leaf| {
            leaf.buffer_idx == buffer_idx
                && leaf.background_color_name == spec.background_color_name
        }) && self.titlebar_height == spec.height.max(0.0)
            && self.titlebar_corner == spec.corner
        {
            return Ok(());
        }
        // Remounting the same buffer keeps its leaf, so its cached layout and
        // widget state survive a height or background change.
        let leaf = match self.tile_root.titlebar.take() {
            Some(leaf) if leaf.buffer_idx == buffer_idx => leaf,
            _ => TileLeaf::new(self.alloc_tile_id(), buffer_idx),
        };
        let mut leaf = leaf;
        leaf.show_status = false;
        leaf.show_border = false;
        leaf.border_width_px = 0.0;
        leaf.border_radius_px = 0.0;
        leaf.background_color_name = spec.background_color_name;
        leaf.cached_inactive_frame = None;
        self.tile_root.titlebar = Some(leaf);
        self.titlebar_height = spec.height.max(0.0);
        self.titlebar_corner = spec.corner;
        self.after_titlebar_change();
        self.refresh_inactive_tile_layouts_for_buffer(buffer_idx);
        Ok(())
    }

    pub(super) fn unmount_titlebar(&mut self) {
        let Some(titlebar_id) = self.tile_root.titlebar_id() else {
            return;
        };
        if self.active_tile == titlebar_id
            && let Some(first) = self.tile_root.content_leaf_ids().first().copied()
        {
            self.switch_active_tile(first);
        }
        self.tile_root.titlebar = None;
        self.titlebar_height = 0.0;
        self.titlebar_corner = false;
        self.after_titlebar_change();
    }

    /// Name of the buffer mounted in the window bottom bar, if any.
    pub fn bottom_bar_buffer_name(&self) -> Option<&str> {
        let leaf = self.tile_root.bottom_bar.as_ref()?;
        self.buffers.get(leaf.buffer_idx).map(|buffer| buffer.name.as_str())
    }

    pub(super) fn mount_bottom_bar(&mut self, spec: BottomBarSpec) -> Result<(), String> {
        let buffer_idx = self
            .buffers
            .iter()
            .position(|buffer| buffer.name == spec.buffer)
            .ok_or_else(|| format!("no buffer named '{}'", spec.buffer))?;
        if self.tile_root.content.find_leaf_by_buffer_idx(buffer_idx).is_some() {
            return Err(format!("'{}' is already showing in a tile", spec.buffer));
        }
        let height = spec.height.max(0.0);
        if self.tile_root.bottom_bar.as_ref().is_some_and(|leaf| {
            leaf.buffer_idx == buffer_idx
                && leaf.background_color_name == spec.background_color_name
        }) && self.bottom_bar_height == height
            && self.bottom_bar_avoid_flush == spec.avoid_flush
        {
            return Ok(());
        }
        let mut leaf = match self.tile_root.bottom_bar.take() {
            Some(leaf) if leaf.buffer_idx == buffer_idx => leaf,
            _ => TileLeaf::new(self.alloc_tile_id(), buffer_idx),
        };
        leaf.show_status = false;
        leaf.show_border = false;
        leaf.border_width_px = 0.0;
        leaf.border_radius_px = 0.0;
        leaf.background_color_name = spec.background_color_name;
        leaf.cached_inactive_frame = None;
        self.tile_root.bottom_bar = Some(leaf);
        self.bottom_bar_height = height;
        self.bottom_bar_avoid_flush = spec.avoid_flush;
        self.after_titlebar_change();
        self.refresh_inactive_tile_layouts_for_buffer(buffer_idx);
        Ok(())
    }

    pub(super) fn unmount_bottom_bar(&mut self) {
        let Some(bar_id) = self.tile_root.bottom_bar_id() else {
            return;
        };
        if self.active_tile == bar_id
            && let Some(first) = self.tile_root.content_leaf_ids().first().copied()
        {
            self.switch_active_tile(first);
        }
        self.tile_root.bottom_bar = None;
        self.bottom_bar_height = 0.0;
        self.bottom_bar_avoid_flush = false;
        self.after_titlebar_change();
    }

    /// Name of the buffer mounted in the window overlay slot, if any.
    pub fn overlay_buffer_name(&self) -> Option<&str> {
        let leaf = self.tile_root.overlay.as_ref()?;
        self.buffers.get(leaf.buffer_idx).map(|buffer| buffer.name.as_str())
    }

    pub(super) fn mount_overlay_buffer(&mut self, buffer: String) -> Result<(), String> {
        let buffer_idx = self
            .buffers
            .iter()
            .position(|candidate| candidate.name == buffer)
            .ok_or_else(|| format!("no buffer named '{buffer}'"))?;
        if self.tile_root.content.find_leaf_by_buffer_idx(buffer_idx).is_some() {
            return Err(format!("'{buffer}' is already showing in a tile"));
        }
        if self.tile_root.overlay.as_ref().is_some_and(|leaf| leaf.buffer_idx == buffer_idx) {
            return Ok(());
        }
        let mut leaf = TileLeaf::new(self.alloc_tile_id(), buffer_idx);
        leaf.show_status = false;
        leaf.show_border = false;
        leaf.border_width_px = 0.0;
        leaf.border_radius_px = 0.0;
        leaf.background_color = Some(crate::backend::Color::rgba(0.0, 0.0, 0.0, 0.0));
        leaf.background_color_name = None;
        leaf.cached_inactive_frame = None;
        self.tile_root.overlay = Some(leaf);
        self.after_titlebar_change();
        self.refresh_inactive_tile_layouts_for_buffer(buffer_idx);
        Ok(())
    }

    pub(super) fn unmount_overlay_buffer(&mut self) {
        let Some(overlay_id) = self.tile_root.overlay_id() else {
            return;
        };
        if self.active_tile == overlay_id
            && let Some(first) = self.tile_root.content_leaf_ids().first().copied()
        {
            self.switch_active_tile(first);
        }
        self.tile_root.overlay = None;
        self.after_titlebar_change();
    }

    fn after_titlebar_change(&mut self) {
        if let Some((width, height)) = self.cached_tiled_frame_size {
            self.update_tile_rects(width as u16, height as u16);
        }
        self.sync_visible_effect_buffers();
        self.mark_needs_redraw();
    }

    /// The docked leaf (titlebar or a footer) that holds keyboard focus over
    /// the active tile.
    pub(super) fn docked_focus_tile(&self) -> Option<TileId> {
        self.tile_root
            .docked_leaves()
            .find(|leaf| leaf.id != self.active_tile && leaf.focused_widget_id.is_some())
            .map(|leaf| leaf.id)
    }

    pub(super) fn docked_focused_widget_node(&self) -> Option<LayoutNode> {
        let leaf = self.tile_root.find_leaf(self.docked_focus_tile()?)?;
        let focused_id = leaf.focused_widget_id?;
        leaf.cached_layout
            .as_deref()
            .and_then(|layout| widget_focus::find_node_by_id(layout, focused_id))
            .or_else(|| leaf.focused_widget_node.clone().filter(|node| node.widget_id == focused_id))
    }

    /// Drop the keyboard focus held by docked leaves, except `keep`.
    pub(super) fn release_docked_focus(&mut self, keep: Option<TileId>) {
        let mut released = false;
        for leaf in self.tile_root.docked_leaves_mut() {
            if Some(leaf.id) != keep && leaf.focused_widget_id.is_some() {
                leaf.focused_widget_id = None;
                leaf.focused_widget_node = None;
                leaf.cached_inactive_frame = None;
                released = true;
            }
        }
        if released {
            self.mark_needs_redraw();
        }
    }

    /// Route a pointer event to a docked leaf (the titlebar or a footer)
    /// without making it the active tile. Returns whether the event was a
    /// docked leaf's.
    pub(super) fn handle_docked_mouse(
        &mut self,
        mouse: MouseEvent,
        precise_col: f32,
        precise_row: f32,
        border_inset: u16,
    ) -> bool {
        if self.tile_root.titlebar.is_none()
            && self.tile_root.bottom_bar.is_none()
            && self.tile_root.footers.is_empty()
        {
            return false;
        }
        let captured = self
            .tile_root
            .docked_leaves()
            .find(|leaf| leaf.active_widget_gesture.is_some())
            .map(|leaf| leaf.id);
        // A tile dragged by a handle in its header band (`:drag-type
        // "tile"`): the drag and release move the tile, wherever they go.
        if let Some(docked) = captured
            && matches!(mouse.kind, MouseEventKind::Drag(MouseButton::Left) | MouseEventKind::Up(MouseButton::Left))
            && let Some(gesture) = self
                .tile_root
                .find_leaf(docked)
                .and_then(|leaf| leaf.active_widget_gesture.clone())
            && let Some(source) = super::tile_drag_source(&gesture)
        {
            let release = matches!(mouse.kind, MouseEventKind::Up(MouseButton::Left));
            if release && let Some(leaf) = self.tile_root.find_leaf_mut(docked) {
                leaf.active_widget_gesture = None;
            }
            self.tile_drag_step(&source, &gesture, release, precise_col, precise_row, border_inset);
            return true;
        }
        let over = self
            .tile_at_screen(precise_col, precise_row)
            .filter(|id| self.tile_root.is_docked(*id));
        let target = match mouse.kind {
            // A gesture that began in a docked leaf keeps its drag and
            // release there, wherever the pointer goes.
            MouseEventKind::Drag(MouseButton::Left) | MouseEventKind::Up(MouseButton::Left) => {
                captured.or(over.filter(|_| self.active_leaf().active_widget_gesture.is_none()))
            }
            MouseEventKind::Down(MouseButton::Left) => {
                // A click anywhere else gives the keyboard back.
                self.release_docked_focus(over);
                over
            }
            MouseEventKind::Down(_)
            | MouseEventKind::Up(_)
            | MouseEventKind::ScrollUp
            | MouseEventKind::ScrollDown
            | MouseEventKind::ScrollLeft
            | MouseEventKind::ScrollRight => over,
            // Hover over an inactive tile already has its own path.
            _ => None,
        };
        let Some(docked_id) = target else {
            return false;
        };
        // A footer is part of its host: pressing in it activates the host,
        // so keys go on to the host buffer.
        if matches!(mouse.kind, MouseEventKind::Down(_))
            && let Some(host) = self.tile_root.footer_host(docked_id)
            && host != self.active_tile
        {
            self.tile_root.clear_focus_except(docked_id);
            self.switch_active_tile(host);
        }
        self.route_event_to_tile(docked_id, border_inset, false, |editor| {
            let Some((content_col, content_row, content_width, content_height)) =
                editor.tile_content_area(docked_id, border_inset)
            else {
                return;
            };
            let (event_col, event_row) = editor
                .tile_content_precise_event_position(
                    docked_id,
                    border_inset,
                    content_col,
                    content_row,
                    precise_col,
                    precise_row,
                )
                .unwrap_or((precise_col, precise_row));
            editor.handle_mouse_precise(
                mouse,
                content_col,
                content_row,
                content_width,
                content_height,
                event_col,
                event_row,
            );
            // Buttons act without holding the keyboard.
            if !editor
                .active_focused_widget_node()
                .is_some_and(|node| titlebar_widget_holds_focus(&node))
            {
                editor.clear_focused_widget();
            }
        });
        self.mark_needs_redraw();
        true
    }

    /// Give a key to the focused docked widget first. Returns whether the
    /// key was consumed; an unconsumed key continues to the active tile.
    pub(super) fn handle_docked_focus_key(&mut self, key: KeyEvent) -> bool {
        let Some(docked_id) = self.docked_focus_tile() else {
            return false;
        };
        let releases = matches!(
            key.code,
            KeyCode::Esc | KeyCode::Enter | KeyCode::Tab | KeyCode::BackTab
        ) && key.modifiers.difference(KeyModifiers::SHIFT).is_empty();
        let consumed = self.route_event_to_tile(docked_id, 0, false, |editor| {
            editor.handle_focused_widget_key(key)
        });
        if releases {
            self.release_docked_focus(None);
            return true;
        }
        consumed
    }

    /// Give the keyboard to a widget of the titlebar when `buffer` is the one
    /// mounted there; the active tile stays active.
    pub fn focus_titlebar_widget_by_stable_key(
        &mut self,
        buffer: &str,
        stable_key: &str,
        widget_type: Option<&str>,
    ) -> bool {
        if self.titlebar_buffer_name() != Some(buffer) {
            return false;
        }
        let Some(titlebar_id) = self.tile_root.titlebar_id() else {
            return false;
        };
        self.route_event_to_tile(titlebar_id, 0, false, |editor| {
            editor.focus_widget_by_stable_key(stable_key, widget_type)
        })
    }

    /// Run an edit-menu action against the focused docked widget.
    pub(super) fn docked_edit_action(&mut self, action: &str) -> Option<bool> {
        let docked_id = self.docked_focus_tile()?;
        Some(self.route_event_to_tile(docked_id, 0, false, |editor| {
            editor.perform_edit_action(action)
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::window_chrome::{self, WindowChrome};

    fn mouse(kind: MouseEventKind, col: f32, row: f32) -> MouseEvent {
        MouseEvent {
            kind,
            column: col as u16,
            row: row as u16,
            modifiers: KeyModifiers::NONE,
        }
    }

    fn click(editor: &mut Editor, col: f32, row: f32) {
        for kind in [MouseEventKind::Down(MouseButton::Left), MouseEventKind::Up(MouseButton::Left)] {
            editor.handle_tiled_mouse_precise(mouse(kind, col, row), col, row, 0);
        }
    }

    fn eval(editor: &mut Editor, source: &str) -> Value {
        editor.runtime_mut().eval_str(source).expect("eval").unwrap_or(Value::Nil)
    }

    /// A 60x20 window with a 2-row native band whose buttons take 5 columns,
    /// `*main*` in the only tile and `*bar*` mounted in the titlebar: a button
    /// at titlebar columns 0..4 and a number picker at 5..11.
    fn editor_with_titlebar() -> Editor {
        window_chrome::set(WindowChrome { titlebar_rows: 2.0, leading_cols: 5.0, content_rows: 0.0 });
        let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
        editor.set_layout_viewport(60, 20);
        editor.update_tile_rects(60, 20);
        eval(
            &mut editor,
            r#"
            (def clicks 0)
            (def bpm 120)
            (effect-buffer "*main*" (box :key "main-box" :width 20 :height 4))
            (effect-buffer "*bar*"
              (h-stack :width :fill :height :fill :align :center
                (box :key "bar-button" :width 4 :height 1
                  :on-click (lambda (event) (set! clicks (+ clicks 1))))
                (box :width 1)
                (number-picker :key "bar-bpm" :value bpm :min 20 :max 300 :decimals 0
                  :on-change (lambda (v) (set! bpm v))
                  :width 6 :height 1)))
            (set-window-buffer "*main*")
            (set-titlebar "*bar*" :height 1.5)
            "#,
        );
        editor.refresh_runtime_side_effects();
        let _ = crate::ui::frame::build_tiled_render_frame_borderless(&mut editor, 60, 20);
        editor
    }

    fn reset_chrome() {
        window_chrome::set(WindowChrome::default());
    }

    #[test]
    fn corner_band_spans_only_the_column_under_the_window_buttons() {
        let mut editor = editor_with_titlebar();
        eval(
            &mut editor,
            r#"
            (effect-buffer "*side*" (box :width 4 :height 4))
            (set-layout (list :cols 0.25 (list :buf "*side*") 0.75 (list :buf "*main*")))
            (set-titlebar "*bar*" :height 1.5 :corner true)
            "#,
        );
        editor.refresh_runtime_side_effects();
        editor.update_tile_rects(60, 20);
        let rect_of = |editor: &Editor, name: &str| {
            let idx = editor.buffers.iter().position(|b| b.name == name).unwrap();
            let leaf = editor.tile_root.content.find_leaf_by_buffer_idx(idx).unwrap();
            editor.tile_rect(leaf.id).unwrap()
        };
        let side = rect_of(&editor, "*side*");
        let main = rect_of(&editor, "*main*");
        assert_eq!(side.row, 2.0, "the sidebar starts below the band");
        assert_eq!(main.row, 0.0, "the main tile runs to the top edge");
        assert_eq!(side.row + side.height, main.row + main.height, "both keep the same bottom");
        let titlebar = editor.tile_rect(editor.tile_root.titlebar_id().unwrap()).unwrap();
        assert_eq!((titlebar.row, titlebar.col, titlebar.height), (0.0, 5.0, 2.0));
        assert_eq!(titlebar.col + titlebar.width, side.col + side.width, "the band ends at the sidebar's edge");

        // A divider drag still sees the tree's own area, not the inset tiles' box.
        assert_eq!(editor.tile_root_rect().unwrap().row, 0.0);

        // One full-width tile is under the buttons itself: it keeps the band.
        eval(&mut editor, r#"(set-layout (list :buf "*main*"))"#);
        editor.refresh_runtime_side_effects();
        editor.update_tile_rects(60, 20);
        assert_eq!(rect_of(&editor, "*main*").row, 2.0);
        reset_chrome();
    }

    #[test]
    fn titlebar_sits_in_the_band_beside_the_window_buttons() {
        let mut editor = editor_with_titlebar();
        let titlebar_id = editor.tile_root.titlebar_id().expect("titlebar mounted");
        assert_eq!(editor.titlebar_buffer_name(), Some("*bar*"));

        // The native band (2 rows) outranks the requested 1.5.
        let rect = editor.tile_rect(titlebar_id).expect("titlebar rect");
        assert_eq!((rect.row, rect.col, rect.height), (0.0, 5.0, 2.0));
        assert_eq!(rect.width, 55.0);
        let content = editor.tile_rect(editor.active_tile).expect("content rect");
        assert_eq!(content.row, 2.0, "user tiles start below the band");

        // Not a user tile: cycling and tile counts never see it.
        assert_eq!(editor.tile_root.leaf_count(), 1);
        assert!(!editor.tile_root.content_leaf_ids().contains(&titlebar_id));

        let frame = crate::ui::frame::build_tiled_render_frame_borderless(&mut editor, 60, 20);
        assert_eq!(frame.titlebar_tile, Some(titlebar_id));
        let tile = frame.tiles.iter().find(|tile| tile.tile_id == titlebar_id).unwrap();
        assert!(!tile.is_active && !tile.show_border && !tile.show_status);
        assert!(tile.frame.widget_layout.is_some(), "the titlebar buffer is laid out");

        eval(&mut editor, "(set-titlebar nil)");
        editor.refresh_runtime_side_effects();
        assert!(editor.tile_root.titlebar.is_none());
        assert_eq!(editor.tile_rect(editor.active_tile).unwrap().row, 2.0, "the native band stays reserved");
        reset_chrome();
    }

    #[test]
    fn titlebar_buttons_act_without_taking_the_active_tile_or_focus() {
        let mut editor = editor_with_titlebar();
        let active = editor.active_tile;
        click(&mut editor, 6.5, 1.0);
        assert_eq!(eval(&mut editor, "clicks"), Value::Number(1.0));
        assert_eq!(editor.active_tile, active);
        assert_eq!(editor.active_buffer().name, "*main*");
        assert_eq!(editor.focused_widget_id(), None, "a button does not hold the keyboard");
        reset_chrome();
    }

    #[test]
    fn focused_titlebar_picker_sees_keys_first_and_enter_releases_it() {
        let mut editor = editor_with_titlebar();
        let active = editor.active_tile;
        click(&mut editor, 13.0, 1.0);
        assert_eq!(editor.active_tile, active, "focusing the picker keeps the active tile");
        let node = editor.focused_widget_node().expect("the picker owns the keyboard");
        assert_eq!(node.widget_type, "number-picker");
        assert!(editor.focused_widget_captures_numeric_input());

        for key in [KeyCode::Char('9'), KeyCode::Char('0'), KeyCode::Enter] {
            editor.handle_key(KeyEvent::new(key, KeyModifiers::NONE));
        }
        assert_eq!(eval(&mut editor, "bpm"), Value::Number(90.0));
        assert_eq!(editor.focused_widget_id(), None, "Enter hands the keyboard back");
        assert_eq!(editor.active_tile, active);
        reset_chrome();
    }

    #[test]
    fn clicking_a_tile_releases_titlebar_focus() {
        let mut editor = editor_with_titlebar();
        click(&mut editor, 13.0, 1.0);
        assert!(editor.docked_focus_tile().is_some());
        click(&mut editor, 30.0, 10.0);
        assert!(editor.docked_focus_tile().is_none());
        reset_chrome();
    }

    #[test]
    fn a_buffer_shows_in_a_tile_or_the_titlebar_not_both() {
        let mut editor = editor_with_titlebar();
        eval(&mut editor, r#"(set-titlebar "*main*")"#);
        editor.refresh_runtime_side_effects();
        assert_eq!(editor.titlebar_buffer_name(), Some("*bar*"));
        assert!(editor.minibuffer.as_deref().is_some_and(|m| m.contains("already showing")));
        reset_chrome();
    }

    #[test]
    fn bottom_bar_reserves_band_persists_across_layout_and_keeps_active_tile() {
        window_chrome::set(WindowChrome { titlebar_rows: 0.0, leading_cols: 0.0, content_rows: 20.0 });
        let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
        editor.set_layout_viewport(60, 20);
        editor.update_tile_rects(60, 20);
        eval(&mut editor, r#"
            (def clicks 0)
            (effect-buffer "*main*" (box :width 20 :height 4))
            (effect-buffer "*detail*"
              (h-stack :width :fill :height :fill
                (box :width 6 :height 2
                     :on-click (lambda (event) (set! clicks (+ clicks 1))))))
            (set-window-buffer "*main*")
            (set-bottom-bar "*detail*" :height 2.0)
        "#);
        editor.refresh_runtime_side_effects();
        editor.update_tile_rects(60, 20);
        let bar_id = editor.tile_root.bottom_bar_id().expect("bottom bar mounted");
        assert_eq!(editor.bottom_bar_buffer_name(), Some("*detail*"));

        let bar_rect = editor.tile_rect(bar_id).expect("bottom bar rect");
        assert_eq!((bar_rect.col, bar_rect.row, bar_rect.width, bar_rect.height), (0.0, 18.0, 60.0, 2.0));
        let main_rect = editor.tile_rect(editor.active_tile).expect("main rect");
        assert_eq!(main_rect.row + main_rect.height, 18.0, "user tiles end above bottom bar");
        assert_eq!(editor.tile_root.leaf_count(), 1);

        // Build a frame so the bottom bar lays out its button, then click it.
        let frame = crate::ui::frame::build_tiled_render_frame_borderless(&mut editor, 60, 20);
        let tile = frame.tiles.iter().find(|t| t.tile_id == bar_id).expect("bottom bar in frame");
        assert!(!tile.is_active && !tile.show_border && !tile.show_status);
        assert!(tile.frame.widget_layout.is_some());

        let active = editor.active_tile;
        click(&mut editor, 2.0, 19.0);
        assert_eq!(eval(&mut editor, "clicks"), Value::Number(1.0));
        assert_eq!(editor.active_tile, active, "clicking bottom bar keeps active tile");

        // Persists across set-layout.
        eval(&mut editor, r#"(set-layout (list :buf "*main*"))"#);
        editor.refresh_runtime_side_effects();
        editor.update_tile_rects(60, 20);
        assert_eq!(editor.bottom_bar_buffer_name(), Some("*detail*"));
        assert_eq!(editor.tile_rect(editor.active_tile).unwrap().height, 18.0);

        // Unmounting restores full height.
        eval(&mut editor, "(set-bottom-bar nil)");
        editor.refresh_runtime_side_effects();
        editor.update_tile_rects(60, 20);
        assert!(editor.tile_root.bottom_bar.is_none());
        assert_eq!(editor.tile_rect(editor.active_tile).unwrap().height, 20.0);
        reset_chrome();
    }

    #[test]
    fn hover_info_inherits_ancestor_and_fires_hook_only_on_change() {
        window_chrome::set(WindowChrome { titlebar_rows: 0.0, leading_cols: 0.0, content_rows: 0.0 });
        let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
        editor.set_layout_viewport(60, 20);
        editor.update_tile_rects(60, 20);
        eval(&mut editor, r#"
            (def hook-events (list))
            (add-hook "hover-info-changed" "test" (lambda (info)
              (set! hook-events (append hook-events (list info)))))
            (effect-buffer "*fx-test*"
              (h-stack :width 40 :height 6
                (h-stack :width 20 :height 6 :hover-info "Latency: 64 samples (1.3 ms)"
                  (box :width 10 :height 6 (label "Knob A"))
                  (box :width 10 :height 6 :hover-info "Nested override" (label "Knob B")))
                (box :width 20 :height 6 (label "Empty"))))
            (set-window-buffer "*fx-test*")
        "#);
        editor.refresh_runtime_side_effects();
        editor.update_tile_rects(60, 20);
        let _ = crate::ui::frame::build_tiled_render_frame_borderless(&mut editor, 60, 20);

        let move_to = |editor: &mut Editor, col: f32, row: f32| {
            let ev = MouseEvent {
                kind: MouseEventKind::Moved,
                column: col as u16,
                row: row as u16,
                modifiers: KeyModifiers::NONE,
            };
            editor.handle_tiled_mouse_precise(ev, col, row, 0);
            editor.refresh_runtime_side_effects();
        };

        // Hover child A inside ancestor :hover-info box -> inherits ancestor info.
        move_to(&mut editor, 3.0, 2.0);
        assert_eq!(eval(&mut editor, "(hover-info)"), Value::String("Latency: 64 samples (1.3 ms)".into()));
        assert_eq!(eval(&mut editor, "(len hook-events)"), Value::Number(1.0));

        // Moving within the same ancestor -> no duplicate hook firing!
        move_to(&mut editor, 6.0, 3.0);
        assert_eq!(eval(&mut editor, "(len hook-events)"), Value::Number(1.0));

        // Hover nested child B with its own :hover-info -> overrides ancestor.
        move_to(&mut editor, 14.0, 2.0);
        assert_eq!(eval(&mut editor, "(hover-info)"), Value::String("Nested override".into()));
        assert_eq!(eval(&mut editor, "(len hook-events)"), Value::Number(2.0));

        // Hover sibling without :hover-info -> clears to nil.
        move_to(&mut editor, 25.0, 2.0);
        assert_eq!(eval(&mut editor, "(hover-info)"), Value::Nil);
        assert_eq!(eval(&mut editor, "(len hook-events)"), Value::Number(3.0));
        reset_chrome();
    }

    #[test]
    fn bottom_bar_minimap_clicks_fire_on_mouse_down_and_scrub_accurately() {
        window_chrome::set(WindowChrome { titlebar_rows: 0.0, leading_cols: 0.0, content_rows: 20.0 });
        let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
        editor.set_layout_viewport(120, 20);
        editor.update_tile_rects(120, 20);
        eval(&mut editor, r#"
            (def clip-downs 0)
            (def fx-downs 0)
            (def clip-start 0)
            (def clip-dur 8)
            (effect-buffer "*fx*"
              (h-stack :gap 0
                (box :width 120 :height 10 :background-color :red)
                (box :width 120 :height 10 :background-color :blue)))
            (effect-buffer "*detail*"
              (h-stack :width :fill :height :fill :gap 0
                (box :width 40 :height 2)
                (clip-overview
                  :width 32 :height 2
                  :total-duration 32
                  :view-start clip-start
                  :view-duration clip-dur
                  :on-mouse-down (lambda (ev)
                    (set! clip-downs (+ clip-downs 1))
                    (set! clip-start (get ev :start)))
                  :on-change (lambda (ev)
                    (set! clip-start (get ev :start))
                    (set! clip-dur (get ev :duration))))
                (box :width 8 :height 2)
                (preview "*fx*"
                  :extent :content
                  :fit :stretch
                  :width 40 :height 2
                  :interactive-scroll true
                  :on-mouse-down (lambda (ev) (set! fx-downs (+ fx-downs 1))))))
            (set-window-buffer "*fx*")
            (set-bottom-bar "*detail*" :height 2.0)
        "#);
        editor.refresh_runtime_side_effects();
        editor.update_tile_rects(120, 20);
        let _ = crate::ui::frame::build_tiled_render_frame_borderless(&mut editor, 120, 20);

        // Click midpoint of clip-overview (cols 40..72 -> midpoint 56, row 19).
        click(&mut editor, 56.0, 19.0);
        editor.refresh_runtime_side_effects();
        assert_eq!(eval(&mut editor, "clip-downs"), Value::Number(1.0), "clip minimap click must fire :on-mouse-down");
        let Value::Number(cs) = eval(&mut editor, "clip-start") else { panic!("clip-start"); };
        assert!((cs - 12.0).abs() < 1.0, "clip minimap midpoint click should center at ~12, got {cs}");

        // Click midpoint of fx preview (cols 80..120 -> midpoint 100, row 19).
        click(&mut editor, 100.0, 19.0);
        editor.refresh_runtime_side_effects();
        assert_eq!(eval(&mut editor, "fx-downs"), Value::Number(1.0), "fx minimap click must fire :on-mouse-down");
        let metrics = editor.tile_scroll_metrics_for_buffer("*fx*").expect("*fx* metrics");
        let expected_mid = metrics.max_scroll_left() * 0.5;
        assert!(
            (metrics.scroll_left - expected_mid).abs() < 1.0,
            "fx minimap midpoint click should scroll *fx* to ~{expected_mid} (not max {}), got {}",
            metrics.max_scroll_left(),
            metrics.scroll_left
        );
        reset_chrome();
    }

    #[test]
    fn bottom_bar_avoid_flush_lets_flush_sidebar_reach_window_bottom() {
        window_chrome::set(WindowChrome { titlebar_rows: 0.0, leading_cols: 0.0, content_rows: 20.0 });
        let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
        editor.set_layout_viewport(80, 20);
        editor.update_tile_rects(80, 20);
        eval(&mut editor, r#"
            (effect-buffer "*side*" (box :width 20 :height 10))
            (effect-buffer "*main*" (box :width 40 :height 10))
            (effect-buffer "*detail*" (box :width :fill :height :fill))
            (set-layout (list :cols 0.25 (list :buf "*side*" :hide-status true :borderless true :flush true)
                                    0.75 (list :buf "*main*" :hide-status true)))
            (set-bottom-bar "*detail*" :height 2.0 :avoid-flush true)
        "#);
        editor.refresh_runtime_side_effects();
        editor.update_tile_rects(80, 20);

        let rect_of = |editor: &Editor, name: &str| {
            let idx = editor.buffers.iter().position(|b| b.name == name).unwrap();
            let id = editor.tile_root.content.find_leaf_by_buffer_idx(idx).unwrap().id;
            editor.tile_rect(id).unwrap()
        };
        let side = rect_of(&editor, "*side*");
        let main = rect_of(&editor, "*main*");
        let bar = editor.tile_rect(editor.tile_root.bottom_bar_id().unwrap()).unwrap();

        assert_eq!(side.col, 0.0, "flush sidebar hugs left edge");
        assert_eq!(side.row + side.height, 20.0, "flush sidebar reaches window bottom");
        assert_eq!(main.row + main.height, 18.0, "main tile stops above bottom bar");
        assert_eq!(bar.row, 18.0);
        assert_eq!(bar.height, 2.0);
        assert!((bar.col - (side.col + side.width)).abs() < 1e-3, "bottom bar starts at sidebar right edge");
        assert!((bar.col + bar.width - 80.0).abs() < 1e-3, "bottom bar runs to window right edge");

        // When the flush sidebar is hidden, bottom bar automatically expands to full width.
        eval(&mut editor, r#"(set-layout (list :buf "*main*" :hide-status true))"#);
        editor.refresh_runtime_side_effects();
        editor.update_tile_rects(80, 20);
        let bar_full = editor.tile_rect(editor.tile_root.bottom_bar_id().unwrap()).unwrap();
        assert_eq!((bar_full.col, bar_full.width), (0.0, 80.0));
        reset_chrome();
    }

    #[test]
    fn overlay_buffer_renders_global_modal_across_views_and_passes_clicks_through_when_closed() {
        window_chrome::set(WindowChrome { titlebar_rows: 0.0, leading_cols: 0.0, content_rows: 20.0 });
        let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
        editor.set_layout_viewport(80, 20);
        editor.update_tile_rects(80, 20);
        eval(&mut editor, r#"
            (defstate bg-clicks 0)
            (defstate modal-open false)
            (defstate modal-clicks 0)
            (effect-buffer "*a*"
              (button "A" :width 20 :height 5
                :on-click (lambda (e) (set! bg-clicks (+ bg-clicks 1)))))
            (effect-buffer "*b*" (box :width 20 :height 5))
            (effect-buffer "*modals*"
              (v-stack :width 0 :height 0 :bg :transparent
                (modal :is-open modal-open :on-close (lambda () (set! modal-open false))
                  :width-px 300 :height-px 120
                  (button "Confirm" :width 12 :height 2
                    :on-click (lambda (e) (set! modal-clicks (+ modal-clicks 1)))))))
            (set-layout (list :buf "*a*" :hide-status true))
            (set-overlay-buffer "*modals*")
        "#);
        editor.refresh_runtime_side_effects();
        editor.update_tile_rects(80, 20);
        let _ = crate::ui::frame::build_tiled_render_frame_borderless(&mut editor, 80, 20);

        assert_eq!(editor.overlay_buffer_name(), Some("*modals*"));
        assert!(!editor.modal_is_open());

        // When closed, clicks pass straight through the overlay to *a*.
        click(&mut editor, 4.0, 2.0);
        editor.refresh_runtime_side_effects();
        assert_eq!(eval(&mut editor, "bg-clicks"), Value::Number(1.0));

        // Switch to another view/layout where *a* is completely hidden; the overlay persists.
        eval(&mut editor, r#"(select-view "other" (list :buf "*b*" :hide-status true))"#);
        editor.refresh_runtime_side_effects();
        editor.update_tile_rects(80, 20);
        assert_eq!(editor.overlay_buffer_name(), Some("*modals*"));
        assert_eq!(editor.active_buffer().name, "*b*");

        // Open the modal: it opens and captures Escape without changing *b*.
        eval(&mut editor, "(set! modal-open true)");
        editor.runtime_mut().run_reactive_cycle();
        editor.refresh_runtime_side_effects();
        let _ = crate::ui::frame::build_tiled_render_frame_borderless(&mut editor, 80, 20);
        assert!(editor.modal_is_open(), "overlay modal should be open over *b*");

        editor.handle_key(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Esc,
            crossterm::event::KeyModifiers::NONE,
        ));
        editor.runtime_mut().run_reactive_cycle();
        editor.refresh_runtime_side_effects();
        assert_eq!(eval(&mut editor, "modal-open"), Value::Bool(false));
        assert_eq!(editor.active_buffer().name, "*b*", "closing modal leaves active view intact");
        reset_chrome();
    }
}
