//! Buffer footers: a UI buffer docked in the bottom band of every tile that
//! shows the buffer declaring it (`set-buffer-footer`, epic eseq-10fh).
//!
//! A footer belongs to the buffer, not the window: whichever tile shows the
//! host buffer gets the band, and loses it when it shows something else. The
//! band is carved out of the host's content area, inside its border, so the
//! host's own view scrolls in the space above and the footer never moves.
//!
//! Each footer is an ordinary `TileLeaf` held beside the split tree
//! (`TileTree::footers`), exactly like the titlebar slot, and takes input the
//! same way (see `titlebar.rs`): it is never the active tile. A press in a
//! footer makes its host the active tile instead, so keys keep reaching the
//! host buffer.

use super::*;
use crate::runtime::FooterSpec;
use crate::tile::TileFooter;

trait CeilToTenth {
    fn ceil_to_tenth(self) -> Self;
}

impl CeilToTenth for f32 {
    /// Rounded up to a tenth of a cell: a band that tracks sub-cell layout
    /// noise would re-lay its host out for nothing.
    fn ceil_to_tenth(self) -> f32 {
        (self * 10.0 - 0.01).ceil() / 10.0
    }
}

impl Editor {
    /// Whether an auto-sized footer's content no longer fits the band it
    /// was given: its layout changed since `sync_tile_footers` measured it.
    pub(super) fn auto_footer_rows_stale(&self) -> bool {
        self.tile_root.footers.iter().any(|footer| {
            let Some(spec) = self
                .tile_root
                .content
                .find_leaf(footer.host)
                .and_then(|leaf| self.buffers.get(leaf.buffer_idx))
                .and_then(|buffer| self.buffer_footers.get(&(buffer.name.clone(), footer.top)))
                .filter(|spec| spec.auto_rows)
            else {
                return false;
            };
            let Some(layout) = footer.leaf.cached_layout.as_deref() else {
                return false;
            };
            let wanted = max_layout_bottom(layout)
                .ceil_to_tenth()
                .clamp(spec.rows, spec.max_rows.max(spec.rows));
            self.tile_root
                .content
                .find_leaf(footer.host)
                .is_some_and(|leaf| {
                    (if footer.top { leaf.header_rows } else { leaf.footer_rows }) != wanted
                })
        })
    }

    /// Declare or clear a buffer's footer, or its header with `top`.
    pub(super) fn set_buffer_footer(
        &mut self,
        buffer: String,
        footer: Option<FooterSpec>,
        top: bool,
    ) {
        let key = (buffer, top);
        let changed = match footer {
            Some(spec) => self.buffer_footers.insert(key, spec.clone()) != Some(spec),
            None => self.buffer_footers.remove(&key).is_some(),
        };
        if changed {
            self.reconcile_tile_footers();
            self.mark_needs_redraw();
        }
    }

    /// Mount and unmount footer leaves now, outside frame construction: a
    /// footer buffer has to count as visible before its effects are next
    /// flushed, or it would first render a tick late (and never, in a
    /// one-shot capture). `update_tile_rects` does the same on every frame
    /// for the changes that do not come through here (a tab click).
    pub(super) fn reconcile_tile_footers(&mut self) {
        if self.buffer_footers.is_empty() && self.tile_root.footers.is_empty() {
            return;
        }
        if let Some((width, height)) = self.cached_tiled_frame_size {
            // Syncs the footers itself, then places and lays them out.
            self.update_tile_rects(width as u16, height as u16);
        } else if !self.sync_tile_footers().is_empty() {
            self.sync_visible_effect_buffers();
        }
    }

    /// Name of the footer buffer docked in a tile, if any.
    pub fn tile_footer_buffer_name(&self, host: TileId) -> Option<&str> {
        self.tile_band_buffer_name(host, false)
    }

    /// Name of the header buffer docked in a tile, if any.
    pub fn tile_header_buffer_name(&self, host: TileId) -> Option<&str> {
        self.tile_band_buffer_name(host, true)
    }

    fn tile_band_buffer_name(&self, host: TileId, top: bool) -> Option<&str> {
        let footer = (self.tile_root.footers.iter())
            .find(|footer| footer.host == host && footer.top == top)?;
        self.buffers.get(footer.leaf.buffer_idx).map(|buffer| buffer.name.as_str())
    }

    /// Bring the footer leaves in line with the declared footers and the
    /// buffers the content tiles show now. Returns the buffers of newly
    /// created footer leaves, which still need a first layout.
    pub(super) fn sync_tile_footers(&mut self) -> Vec<usize> {
        if self.buffer_footers.is_empty() && self.tile_root.footers.is_empty() {
            return Vec::new();
        }
        // (host, top, band buffer, rows, background)
        let mut wanted: Vec<(TileId, bool, usize, f32, Option<String>)> = Vec::new();
        let hosts = self.tile_root.content_leaf_ids();
        for (host, top) in hosts.iter().flat_map(|host| [(*host, false), (*host, true)]) {
            let Some(spec) = self
                .tile_root
                .content
                .find_leaf(host)
                .and_then(|leaf| self.buffers.get(leaf.buffer_idx))
                .and_then(|buffer| self.buffer_footers.get(&(buffer.name.clone(), top)))
            else {
                continue;
            };
            let Some(buffer_idx) = self.buffers.iter().position(|b| b.name == spec.buffer) else {
                continue;
            };
            // A buffer the user put in a tile of its own stays there.
            if (!spec.auto_rows && spec.rows <= 0.0)
                || self.tile_root.content.find_leaf_by_buffer_idx(buffer_idx).is_some()
            {
                continue;
            }
            let rows = if spec.auto_rows {
                // The band the content asks for, as last laid out (the
                // layout does not depend on the band's height).
                self.tile_root
                    .footers
                    .iter()
                    .find(|f| f.host == host && f.top == top && f.leaf.buffer_idx == buffer_idx)
                    .and_then(|f| f.leaf.cached_layout.as_deref())
                    // Not laid out yet: a row to be measured in.
                    .map_or(spec.rows.max(1.0), |layout| {
                        max_layout_bottom(layout)
                            .ceil_to_tenth()
                            .clamp(spec.rows, spec.max_rows.max(spec.rows))
                    })
            } else {
                spec.rows
            };
            wanted.push((host, top, buffer_idx, rows, spec.background_color_name.clone()));
        }

        let mut old = std::mem::take(&mut self.tile_root.footers);
        let mut mounted = Vec::new();
        let mut footers = Vec::with_capacity(wanted.len());
        for (host, top, buffer_idx, _, background) in &wanted {
            // Keep the leaf (cached layout, widget state) across a relayout:
            // the same host if it survived, else any leaf of that buffer.
            let reused = old
                .iter()
                .position(|f| f.host == *host && f.top == *top && f.leaf.buffer_idx == *buffer_idx)
                .or_else(|| {
                    old.iter().position(|f| f.top == *top && f.leaf.buffer_idx == *buffer_idx)
                })
                .map(|index| old.swap_remove(index).leaf);
            let mut leaf = match reused {
                Some(leaf) => leaf,
                None => {
                    mounted.push(*buffer_idx);
                    TileLeaf::new(self.alloc_tile_id(), *buffer_idx)
                }
            };
            leaf.show_status = false;
            leaf.show_border = false;
            leaf.border_width_px = 0.0;
            leaf.border_radius_px = 0.0;
            if leaf.background_color_name != *background {
                leaf.background_color_name = background.clone();
                leaf.cached_inactive_frame = None;
            }
            // No fill of its own unless asked: the host's card shows through,
            // rounded corners and all.
            leaf.background_color = background
                .is_none()
                .then(|| crate::backend::Color::rgba(0.0, 0.0, 0.0, 0.0));
            footers.push(TileFooter { host: *host, leaf, top: *top });
        }
        self.tile_root.footers = footers;

        for host in hosts {
            let rows_of = |top: bool| {
                wanted
                    .iter()
                    .find(|(wanted_host, wanted_top, ..)| *wanted_host == host && *wanted_top == top)
                    .map_or(0.0, |(_, _, _, rows, _)| *rows)
            };
            let (header_rows, footer_rows) = (rows_of(true), rows_of(false));
            if let Some(leaf) = self.tile_root.content.find_leaf_mut(host)
                && (leaf.footer_rows != footer_rows || leaf.header_rows != header_rows)
            {
                leaf.footer_rows = footer_rows;
                leaf.header_rows = header_rows;
                leaf.cached_inactive_frame = None;
                leaf.widget_scroll_limits_cache = None;
            }
        }
        // A band is the active tile only while an event is routed to it. One
        // whose own button closed its host (a tile header's close button) goes
        // away mid-event: activity moves to a content tile, which takes its own
        // widget tree back. Without that the runtime still holds the band's
        // tree, and the next tile switch would save it into that tile's buffer.
        if self.tile_root.find_leaf(self.active_tile).is_none() {
            let content = self.tile_root.content_leaf_ids();
            let next = (self.last_main_tile_id)
                .filter(|id| content.contains(id))
                .or_else(|| content.first().copied());
            if let Some(next) = next {
                self.active_tile = next;
                let buffer_idx = self.active_buffer_idx();
                self.record_buffer_access_by_idx(buffer_idx);
                self.sync_runtime_context();
                self.restore_buffer_widget_tree();
                self.mark_needs_redraw();
            }
        }
        mounted
    }

    /// Screen rect of a band inside `host`: the header directly over the
    /// host's content area (under its top border), the footer directly
    /// under it (above the bottom border and status row).
    pub(super) fn band_rect(&self, host: TileId, top: bool) -> Option<Rect> {
        let rect = self.tile_rect(host)?;
        let leaf = self.tile_root.content.find_leaf(host)?;
        let content = leaf.content_body_rect(rect);
        let full = tile_body_rect(rect, !leaf.tabs.is_empty());
        let (border_col, border_row) = self.tile_content_border_insets(host, 0);
        let status_rows = if self.tile_effective_show_status(host).unwrap_or(leaf.show_status) {
            1.0
        } else {
            0.0
        };
        let (band_top, band_bottom) = if top {
            (full.row + border_row, content.row + border_row)
        } else {
            let band_top =
                (content.row + content.height - border_row - status_rows).max(content.row);
            (band_top, (full.row + full.height - border_row - status_rows).max(band_top))
        };
        Some(Rect {
            row: band_top,
            col: content.col + border_col,
            width: (content.width - border_col * 2.0).max(0.0),
            height: (band_bottom - band_top).max(0.0),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mouse(kind: MouseEventKind, col: f32, row: f32) -> MouseEvent {
        MouseEvent { kind, column: col as u16, row: row as u16, modifiers: KeyModifiers::NONE }
    }

    fn click(editor: &mut Editor, col: f32, row: f32) {
        for kind in [MouseEventKind::Down(MouseButton::Left), MouseEventKind::Up(MouseButton::Left)] {
            editor.handle_tiled_mouse_precise(mouse(kind, col, row), col, row, 0);
        }
    }

    fn eval(editor: &mut Editor, source: &str) -> Value {
        editor.runtime_mut().eval_str(source).expect("eval").unwrap_or(Value::Nil)
    }

    fn frame(editor: &mut Editor) -> crate::backend::TiledRenderFrame {
        crate::ui::frame::build_tiled_render_frame_borderless(editor, 60, 20)
    }

    /// A 60x20 window split left/right: `*main*` (a tall list, with `*strip*`
    /// declared as its 2-row footer) and `*other*`. The strip holds a button
    /// at columns 0..4 and a number picker at 5..11.
    fn editor_with_footer() -> Editor {
        let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
        editor.set_layout_viewport(60, 20);
        editor.update_tile_rects(60, 20);
        eval(
            &mut editor,
            r#"
            (def clicks 0)
            (def main-clicks 0)
            (def amount 5)
            (effect-buffer "*main*"
              (v-stack :width :fill
                (box :key "main-top" :width 20 :height 30
                  :on-click (lambda (event) (set! main-clicks (+ main-clicks 1))))))
            (effect-buffer "*other*" (box :key "other-box" :width 10 :height 4))
            (effect-buffer "*strip*"
              (h-stack :width :fill :height :fill :align :center
                (box :key "strip-button" :width 4 :height 1
                  :on-click (lambda (event) (set! clicks (+ clicks 1))))
                (box :width 1)
                (number-picker :key "strip-amount" :value amount :min 0 :max 99 :decimals 0
                  :on-change (lambda (v) (set! amount v))
                  :width 6 :height 1)))
            (set-layout (list :cols
                          0.5 (list :buf "*main*" :borderless true :hide-status true)
                          0.5 (list :buf "*other*" :borderless true :hide-status true)))
            (set-buffer-footer "*main*" "*strip*" :rows 2)
            "#,
        );
        editor.refresh_runtime_side_effects();
        let _ = frame(&mut editor);
        editor
    }

    fn tile_showing(editor: &Editor, name: &str) -> TileId {
        editor
            .tile_root
            .content_leaf_ids()
            .into_iter()
            .find(|id| {
                let leaf = editor.tile_root.find_leaf(*id).unwrap();
                editor.buffers[leaf.buffer_idx].name == name
            })
            .unwrap_or_else(|| panic!("no tile shows {name}"))
    }

    #[test]
    fn footer_takes_the_bottom_band_of_its_host_tile() {
        let mut editor = editor_with_footer();
        let host = tile_showing(&editor, "*main*");
        let other = tile_showing(&editor, "*other*");
        assert_eq!(editor.tile_footer_buffer_name(host), Some("*strip*"));
        assert_eq!(editor.tile_footer_buffer_name(other), None);

        let footer_id = editor.tile_root.footer_of(host).expect("footer leaf");
        let host_rect = editor.tile_rect(host).unwrap();
        let footer_rect = editor.tile_rect(footer_id).unwrap();
        assert_eq!(footer_rect.height, 2.0);
        assert_eq!(footer_rect.row + footer_rect.height, host_rect.row + host_rect.height);
        assert_eq!((footer_rect.col, footer_rect.width), (host_rect.col, host_rect.width));

        // The host's own content is laid out, and scrolls, in what is left.
        let host_leaf = editor.tile_root.find_leaf(host).unwrap();
        assert_eq!(host_leaf.footer_rows, 2.0);
        assert_eq!(host_leaf.widget_viewport_height, host_rect.height - 2.0);

        // Not a user tile.
        assert_eq!(editor.tile_root.leaf_count(), 2);
        assert!(!editor.tile_root.content_leaf_ids().contains(&footer_id));

        let tiled = frame(&mut editor);
        let host_tile = tiled.tiles.iter().find(|tile| tile.tile_id == host).unwrap();
        assert_eq!(host_tile.footer_rows, 2.0);
        assert_eq!(host_tile.body_rect.height, host_rect.height, "chrome frames the whole tile");
        let footer_tile = tiled.tiles.iter().find(|tile| tile.tile_id == footer_id).unwrap();
        assert!(!footer_tile.is_active && !footer_tile.show_border && !footer_tile.show_status);
        assert!(footer_tile.frame.widget_layout.is_some(), "the footer buffer is laid out");
        let host_index = tiled.tiles.iter().position(|tile| tile.tile_id == host).unwrap();
        let footer_index = tiled.tiles.iter().position(|tile| tile.tile_id == footer_id).unwrap();
        assert!(footer_index > host_index, "the footer draws over its host");

        // So it carries the host's chrome, to round itself to the host's
        // corners; the host carries none.
        let host_chrome = footer_tile.host_chrome.as_ref().expect("the footer knows its host's chrome");
        assert_eq!(host_chrome.body_rect, host_tile.body_rect);
        assert_eq!(host_chrome.border_radius_px, host_tile.border_radius_px);
        assert_eq!(host_chrome.show_border, host_tile.show_border);
        assert_eq!(host_chrome.is_active, host_tile.is_active);
        assert!(host_tile.host_chrome.is_none());
    }

    #[test]
    fn footer_follows_the_buffer_not_the_window() {
        let mut editor = editor_with_footer();
        let host = tile_showing(&editor, "*main*");
        let other = tile_showing(&editor, "*other*");

        // Show the host buffer's neighbour in the host tile: the band goes.
        editor.switch_active_tile(host);
        eval(&mut editor, r#"(effect-buffer "*third*" (box :width 4 :height 2))
                             (set-window-buffer "*third*")"#);
        editor.refresh_runtime_side_effects();
        let _ = frame(&mut editor);
        assert!(editor.tile_root.footers.is_empty());
        assert_eq!(editor.tile_root.find_leaf(host).unwrap().footer_rows, 0.0);

        // Show it in the other tile: the band comes back there.
        editor.switch_active_tile(other);
        eval(&mut editor, r#"(set-window-buffer "*main*")"#);
        editor.refresh_runtime_side_effects();
        let _ = frame(&mut editor);
        assert_eq!(editor.tile_footer_buffer_name(other), Some("*strip*"));

        eval(&mut editor, r#"(set-buffer-footer "*main*" nil)"#);
        editor.refresh_runtime_side_effects();
        assert!(editor.tile_root.footers.is_empty());
        assert_eq!(editor.tile_root.find_leaf(other).unwrap().footer_rows, 0.0);
    }

    #[test]
    fn a_press_in_the_footer_acts_there_and_activates_the_host() {
        let mut editor = editor_with_footer();
        let host = tile_showing(&editor, "*main*");
        let other = tile_showing(&editor, "*other*");
        let footer_id = editor.tile_root.footer_of(host).unwrap();
        let footer_rect = editor.tile_rect(footer_id).unwrap();
        editor.switch_active_tile(other);

        click(&mut editor, footer_rect.col + 1.5, footer_rect.row + 1.0);
        assert_eq!(eval(&mut editor, "clicks"), Value::Number(1.0));
        assert_eq!(eval(&mut editor, "main-clicks"), Value::Number(0.0), "the host is not under the band");
        assert_eq!(editor.active_tile, host, "keys go to the host buffer from here");
        assert_eq!(editor.active_buffer().name, "*main*");
        assert_eq!(editor.focused_widget_id(), None, "a button does not hold the keyboard");
    }

    /// A band's own button can close its host (a tile header's close
    /// button): the band goes with the host, and no other tile takes the
    /// band's buffer.
    #[test]
    fn a_band_button_that_closes_its_host_leaves_the_other_tiles_alone() {
        let mut editor = editor_with_footer();
        let host = tile_showing(&editor, "*main*");
        eval(
            &mut editor,
            r#"
            (effect-buffer "*strip*"
              (box :key "strip-close" :width 4 :height 1
                :on-click (lambda (event)
                            (set! clicks (+ clicks 1))
                            (set-buffer-footer "*main*" nil)
                            (close-window-for "*main*"))))
            "#,
        );
        editor.refresh_runtime_side_effects();
        let _ = frame(&mut editor);
        let footer_id = editor.tile_root.footer_of(host).unwrap();
        let footer_rect = editor.tile_rect(footer_id).unwrap();

        // As in the app: the press runs the button and a frame passes (the
        // host closes) before the release arrives.
        let (col, row) = (footer_rect.col + 1.5, footer_rect.row + 0.5);
        editor.handle_tiled_mouse_precise(mouse(MouseEventKind::Down(MouseButton::Left), col, row), col, row, 0);
        editor.refresh_runtime_side_effects();
        let _ = frame(&mut editor);
        editor.handle_tiled_mouse_precise(mouse(MouseEventKind::Up(MouseButton::Left), col, row), col, row, 0);
        editor.refresh_runtime_side_effects();
        let _ = frame(&mut editor);

        // The pointer and the keyboard carry on after the close.
        for (col, row) in [(40.0, 5.0), (5.0, 5.0)] {
            editor.handle_tiled_mouse_precise(mouse(MouseEventKind::Moved, col, row), col, row, 0);
        }
        editor.refresh_runtime_side_effects();
        let _ = frame(&mut editor);
        assert_eq!(eval(&mut editor, "clicks"), Value::Number(1.0), "the band's button ran");
        let showing: Vec<String> = editor
            .tile_root
            .content_leaf_ids()
            .into_iter()
            .map(|id| editor.buffers[editor.tile_root.find_leaf(id).unwrap().buffer_idx].name.clone())
            .collect();
        assert_eq!(showing, vec!["*other*".to_string()], "the host is gone, the other tile untouched");
        // ... and it still draws its own widgets, not the band's.
        fn keys(node: &crate::layout::LayoutNode, out: &mut Vec<String>) {
            if let Some(key) = &node.stable_key {
                out.push(key.clone());
            }
            node.children.iter().for_each(|child| keys(child, out));
        }
        let other = tile_showing(&editor, "*other*");
        let mut drawn = Vec::new();
        keys(editor.tile_root.find_leaf(other).unwrap().cached_layout.as_deref().expect("laid out"), &mut drawn);
        assert!(drawn.iter().any(|key| key.ends_with("other-box")), "{drawn:?}");
        assert!(!drawn.iter().any(|key| key.ends_with("strip-close")), "{drawn:?}");
        let tree = format!("{:?}", editor.buffers.iter().find(|b| b.name == "*other*").unwrap().widget_tree);
        assert!(tree.contains("other-box") && !tree.contains("strip-close"), "{tree}");
        assert!(editor.tile_root.footers.is_empty(), "the band went with its host");
        assert_eq!(editor.active_buffer().name, "*other*");
        assert!(editor.tile_root.content_leaf_ids().contains(&editor.active_tile));
    }

    #[test]
    fn focused_footer_picker_sees_keys_first_and_enter_releases_it() {
        let mut editor = editor_with_footer();
        let host = tile_showing(&editor, "*main*");
        let footer_id = editor.tile_root.footer_of(host).unwrap();
        let footer_rect = editor.tile_rect(footer_id).unwrap();

        click(&mut editor, footer_rect.col + 8.0, footer_rect.row + 1.0);
        assert_eq!(editor.active_tile, host);
        let node = editor.focused_widget_node().expect("the picker owns the keyboard");
        assert_eq!(node.widget_type, "number-picker");
        for key in [KeyCode::Char('4'), KeyCode::Char('2'), KeyCode::Enter] {
            editor.handle_key(KeyEvent::new(key, KeyModifiers::NONE));
        }
        assert_eq!(eval(&mut editor, "amount"), Value::Number(42.0));
        assert_eq!(editor.focused_widget_id(), None, "Enter hands the keyboard back");
        assert_eq!(editor.active_tile, host);
    }

    #[test]
    fn auto_rows_fit_the_footer_content() {
        let mut editor = editor_with_footer();
        let host = tile_showing(&editor, "*main*");
        eval(
            &mut editor,
            r#"
            (def strip-rows 3)
            (effect-buffer "*strip*" (box :key "strip-fit" :width 10 :height strip-rows))
            (set-buffer-footer "*main*" "*strip*" :rows :auto :max-rows 5)
            "#,
        );
        editor.refresh_runtime_side_effects();
        let _ = frame(&mut editor);
        assert_eq!(editor.tile_root.find_leaf(host).unwrap().footer_rows, 3.0);
        let footer_id = editor.tile_root.footer_of(host).unwrap();
        assert_eq!(editor.tile_rect(footer_id).unwrap().height, 3.0);

        // Taller content grows the band, up to :max-rows.
        eval(&mut editor, r#"(effect-buffer "*strip*" (box :key "strip-fit" :width 10 :height 9))"#);
        editor.refresh_runtime_side_effects();
        let _ = frame(&mut editor);
        let _ = frame(&mut editor);
        assert_eq!(editor.tile_root.find_leaf(host).unwrap().footer_rows, 5.0);
    }

    #[test]
    fn header_takes_the_top_band_and_content_starts_under_it() {
        let mut editor = editor_with_footer();
        let host = tile_showing(&editor, "*main*");
        eval(
            &mut editor,
            r#"
            (effect-buffer "*caps*" (box :key "caps-box" :width 10 :height 1))
            (set-buffer-header "*main*" "*caps*" :rows 1.5)
            "#,
        );
        editor.refresh_runtime_side_effects();
        let tiled = frame(&mut editor);
        assert_eq!(editor.tile_header_buffer_name(host), Some("*caps*"));
        assert_eq!(editor.tile_footer_buffer_name(host), Some("*strip*"), "both bands at once");

        let host_rect = editor.tile_rect(host).unwrap();
        let header = editor.tile_rect(editor.tile_root.header_of(host).unwrap()).unwrap();
        let footer = editor.tile_rect(editor.tile_root.footer_of(host).unwrap()).unwrap();
        assert_eq!((header.row, header.height), (host_rect.row, 1.5));
        assert_eq!(footer.row + footer.height, host_rect.row + host_rect.height);
        let leaf = editor.tile_root.find_leaf(host).unwrap();
        assert_eq!(leaf.widget_viewport_height, host_rect.height - 1.5 - 2.0);
        let host_tile = tiled.tiles.iter().find(|tile| tile.tile_id == host).unwrap();
        assert_eq!((host_tile.header_rows, host_tile.footer_rows), (1.5, 2.0));

        // A press just under the header lands on the host's first row.
        editor.switch_active_tile(tile_showing(&editor, "*other*"));
        click(&mut editor, host_rect.col + 2.0, host_rect.row + 2.0);
        assert_eq!(eval(&mut editor, "main-clicks"), Value::Number(1.0));
    }

    #[test]
    fn host_scroll_stops_at_the_footer() {
        let mut editor = editor_with_footer();
        let host = tile_showing(&editor, "*main*");
        editor.switch_active_tile(host);
        let _ = frame(&mut editor);
        let host_rect = editor.tile_rect(host).unwrap();
        let (max_v, _) = editor.clamp_widget_scroll_offsets();
        // 30 rows of content in a viewport two rows short of the tile.
        assert_eq!(max_v, 30.0 - (host_rect.height - 2.0));
    }
}
