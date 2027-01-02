//! Dynamic theme palette shared by the TUI and Metal backends.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::{OnceLock, RwLock};

use crate::backend::Color;
use crate::vm::Value;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Theme {
    pub accent: Color,
    /// Display-only tint over authored track colors. Alpha is the blend weight:
    /// zero preserves project colors, one replaces them with the theme RGB.
    pub track_tint: Color,
    /// Display-only tint over the p-lock variant / sound palette colors (both
    /// share one hardcoded color set) and the sound-glyph accent hues. Same
    /// alpha-as-weight semantics as `track_tint`.
    pub variant_tint: Color,
    /// Optional display palette for authored track colors and the p-lock
    /// variant / sound palette set. Entries with zero alpha are unused. When
    /// any entry is set, a color is snapped to the entry with the nearest hue
    /// and blended toward it by that entry's alpha, before `track_tint` /
    /// `variant_tint`. Lets a multi-hue theme recolor tracks without
    /// flattening them to one hue the way a single tint does.
    pub track_palette_0: Color,
    pub track_palette_1: Color,
    pub track_palette_2: Color,
    pub track_palette_3: Color,
    pub track_palette_4: Color,
    pub track_palette_5: Color,
    pub track_palette_6: Color,
    pub track_palette_7: Color,
    /// What each of the 12 stock track colors is drawn as (alpha ignored).
    /// The defaults are the stock colors themselves; a slot moved off its
    /// default is shown exactly, bypassing `track_palette_*` / `track_tint`.
    pub track_color_pink: Color,
    pub track_color_orange: Color,
    pub track_color_yellow: Color,
    pub track_color_green: Color,
    pub track_color_teal: Color,
    pub track_color_sky: Color,
    pub track_color_blue: Color,
    pub track_color_violet: Color,
    pub track_color_magenta: Color,
    pub track_color_red: Color,
    pub track_color_aqua: Color,
    pub track_color_lime: Color,
    pub bg: Color,
    pub fg: Color,
    pub fg_muted: Color,
    pub dim: Color,
    pub dimmer: Color,
    pub black: Color,
    pub red: Color,
    pub green: Color,
    pub yellow: Color,
    pub blue: Color,
    pub magenta: Color,
    pub cyan: Color,
    pub white: Color,
    pub bright_black: Color,
    pub bright_red: Color,
    pub bright_yellow: Color,
    pub purple: Color,
    pub cursor: Color,
    pub syn_comment: Color,
    pub syn_string: Color,
    pub syn_number: Color,
    pub syn_keyword: Color,
    pub syn_builtin: Color,
    pub syn_special: Color,
    pub syn_delimiter: Color,
    pub bg_region: Color,
    pub bg_sexp: Color,
    pub bg_eval_flash: Color,
    pub bg_match_paren: Color,
    pub fg_match_paren: Color,
    pub buffer_bg: Color,
    /// Background override for tiles showing source text. Zero alpha keeps
    /// the tile's authored background (or `bg` for an unstyled editor tile).
    pub text_buffer_bg: Color,
    pub buffer_tab_bar_bg: Color,
    pub buffer_tab_selected_bg: Color,
    pub buffer_tab_selected_border: Color,
    pub buffer_tab_fg: Color,
    pub buffer_tab_selected_fg: Color,
    pub buffer_tab_selected_highlight: Color,
    pub buffer_tab_selected_shadow: Color,
    pub status_fg: Color,
    pub status_bg: Color,
    pub status_edge: Color,
    pub status_chip_bg: Color,
    pub status_mode_bg: Color,
    pub status_chip_muted: Color,
    pub status_ui_bg: Color,
    pub status_ui_fg: Color,
    pub status_mix_bg: Color,
    pub status_mix_fg: Color,
    pub status_dirty_bg: Color,
    pub status_dirty_fg: Color,
    pub status_pos_bg: Color,
    pub status_accent: Color,
    pub comp_selected_bg: Color,
    pub comp_unselected_bg: Color,
    pub comp_border: Color,
    pub comp_fg: Color,
    pub comp_selected_fg: Color,
    pub comp_category_fg: Color,
    pub comp_doc_bg: Color,
    pub comp_doc_border: Color,
    pub comp_doc_fg: Color,
    pub comp_doc_title_fg: Color,
    pub toast_bg: Color,
    pub toast_fg: Color,
    pub toast_border: Color,
    pub toast_success: Color,
    pub toast_error: Color,
    pub tree_row_alt_bg: Color,
    pub fx_panel_bg: Color,
    pub fx_inner_panel_bg: Color,
    pub fx_panel_selected_bg: Color,
    pub fx_panel_header_bg: Color,
    pub fx_panel_header_selected_bg: Color,
    pub fx_panel_border: Color,
    pub instrument_panel_bg: Color,
    pub instrument_control_bg: Color,
    pub instrument_group_bg: Color,
    pub instrument_group_selected_bg: Color,
    pub mixer_strip_bg: Color,
    pub mixer_strip_selected_bg: Color,
    pub mixer_strip_muted_bg: Color,
    pub mixer_strip_border: Color,
    pub mixer_strip_selected_border: Color,
    pub mixer_control_bg: Color,
    pub mixer_label_bg: Color,
    pub mixer_label_muted_bg: Color,
    /// Semantic control materials, independent of the global accent. Defaults
    /// preserve the original UI; individual themes can override each role.
    pub mod_port_selected: Color,
    pub mod_port_pending: Color,
    pub mod_port_output: Color,
    pub mod_port_input: Color,
    pub mod_port_inactive: Color,
    pub mod_port_output_inner: Color,
    pub mod_port_input_inner: Color,
    pub mod_port_inactive_inner: Color,
    pub mod_cable: Color,
    pub mod_cable_highlight: Color,
    pub mod_cable_selected: Color,
    pub mod_cable_selected_highlight: Color,
    pub mod_cable_preview: Color,
    pub mod_cable_preview_highlight: Color,
    pub mod_cable_lane_tint: Color,
    pub browser_primary_fg: Color,
    pub adsr_curve: Color,
    pub adsr_bg: Color,
    pub adsr_grid: Color,
    pub adsr_point: Color,
    pub phaser_bg: Color,
    pub phaser_grid: Color,
    pub phaser_left: Color,
    pub phaser_right: Color,
    pub phaser_spectrum_min: Color,
    pub phaser_spectrum_mid: Color,
    pub phaser_spectrum_max: Color,
    pub phaser_spectrum_line: Color,
    pub phaser_spectrum_fill: Color,
    pub phaser_spectrum_bg: Color,
    pub phaser_wave_on_bg: Color,
    pub ott_high: Color,
    pub ott_mid: Color,
    pub ott_low: Color,
    pub ott_control_on: Color,
    pub ott_frequency_fg: Color,
    pub dynamics_knob_track: Color,
    pub multiband_bg: Color,
    pub multiband_grid: Color,
    pub multiband_level: Color,
    pub multiband_gain: Color,
    pub reverb_curve: Color,
    pub reverb_curve_bg: Color,
    pub reverb_curve_grid: Color,
    pub reverb_curve_point: Color,
    pub eq8_band_selected: Color,
    pub eq8_curve: Color,
    pub eq8_selected: Color,
    pub eq8_spectrum: Color,
    pub eq8_spectrum_peak: Color,
    pub eq8_default_bg: Color,
    pub eq8_default_spectrum: Color,
    pub eq8_default_spectrum_peak: Color,
    pub eq8_spectrum_min: Color,
    pub eq8_default_curve: Color,
    pub eq8_inactive: Color,
    pub eq8_grid: Color,
    pub filter_table_editor_bg: Color,
    pub filter_table_editor_grid: Color,
    pub filter_table_wave: Color,
    pub filter_table_wave_inactive: Color,
    pub filter_table_wave_bg: Color,
    pub filter_table_response: Color,
    pub filter_table_spectrum: Color,
    pub filter_table_spectrum_peak: Color,
    pub filterbank_control_on: Color,
    pub filterbank_readout: Color,
    pub eq8_active_text: Color,
    pub eq8_badge_bg: Color,
    pub filter_table_badge_bg: Color,
    pub rack_view_on: Color,
    pub rack_view_off: Color,
    pub rack_view_on_fg: Color,
    pub rack_view_off_fg: Color,
    pub rack_macro_off_fg: Color,
    pub rack_row_selected_border: Color,
    pub rack_row_border: Color,
    pub rack_mapping_border: Color,
    pub rack_mapping_bg: Color,
    pub plock_base: Color,
    pub compressor_bg: Color,
    pub compressor_output: Color,
    pub compressor_gr: Color,
    pub compressor_threshold: Color,
    pub scene_active_base: Color,
    pub scene_hover_base: Color,
    pub scene_push_base: Color,
    pub scene_queued_base: Color,
    pub scene_queued_pulse: Color,
    pub scene_bank_indicator: Color,
    pub scene_action_base: Color,
    pub scene_active_fg: Color,
    pub scene_clip_bg: Color,
    pub scene_clip_fg: Color,
    pub clip_label_fg: Color,
    pub icon_fg: Color,
    pub icon_active_fg: Color,
    pub save_icon_fg: Color,
    pub play_active_base: Color,
    pub arrangement_return_base: Color,
    pub arrangement_return_fg: Color,
    pub record_active_base: Color,
    pub record_idle_fg: Color,
    pub clock_fg: Color,
    /// The transport's clock/scene LED panel.
    pub transport_led_bg: Color,
    /// The transport's playback-button container beside the LED.
    pub transport_controls_bg: Color,
    pub preset_save_bg: Color,
    pub preset_save_active_bg: Color,
    pub device_enabled: Color,
    pub device_disabled: Color,
    pub sequencer_toggle_off_bg: Color,
    pub sequencer_solo_on_bg: Color,
    pub sequencer_solo_on_fg: Color,
    pub sampler_toggle_off_bg: Color,
    pub poly_off_bg: Color,
    pub poly_off_fg: Color,
    pub sampler_dropdown_bg: Color,
    pub effect_mode_on_bg: Color,
    pub delay_reverb_mode_on_bg: Color,
    pub delay_mode_readout_fg: Color,
    pub number_slider_fill: Color,
    pub sequencer_volume_handle: Color,
    pub mixer_volume_handle: Color,
    pub arrangement_loop: Color,
    pub arrangement_cursor: Color,
    /// Fill of the piano-roll sidebar's white keys. Its own slot because a
    /// light theme's `white` is ink, not paper.
    pub piano_white_key: Color,
    pub piano_key_border: Color,
    pub piano_black_key: Color,
    pub piano_white_lane: Color,
    pub piano_black_lane: Color,
    pub timeline_grid_minor: Color,
    pub timeline_playhead: Color,
    pub search_icon: Color,
    pub text_input_bg: Color,
    /// Lit on/off controls: audio passing, gate, warp, poly and similar states.
    pub control_on_bg: Color,
    pub control_on_fg: Color,
    pub button_primary_bg: Color,
    pub button_primary_fg: Color,
    pub button_secondary_bg: Color,
    pub button_secondary_fg: Color,
    pub button_ghost_bg: Color,
    pub button_ghost_fg: Color,
    pub button_danger_bg: Color,
    pub button_danger_fg: Color,
    pub button_border: Color,
    pub button_highlight: Color,
    pub button_shadow: Color,
    pub dropdown_bg: Color,
    pub dropdown_fg: Color,
    pub dropdown_ring: Color,
    pub dropdown_chevron: Color,
    pub dropdown_badge_bg: Color,
    pub dropdown_border: Color,
    pub dropdown_badge_border: Color,
    pub dropdown_menu_bg: Color,
    pub dropdown_menu_border: Color,
    pub dropdown_hover_bg: Color,
    pub dropdown_check: Color,
    pub dropdown_scrollbar: Color,
    pub inspect_overlay_fill: Color,
    pub inspect_overlay_border: Color,
    pub widget_focus_bg: Color,
    /// Text drawn on a selected list row's accent fill (tree, command
    /// palette). Transparent (the default) keeps each widget's foreground.
    pub list_selected_fg: Color,
    pub widget_label_fg: Color,
    pub widget_slider_filled: Color,
    pub widget_slider_track: Color,
    pub widget_slider_dot: Color,
    pub widget_knob_filled: Color,
    pub widget_knob_track: Color,
    /// Live modulated-value dot on a knob (eseq-hpc): the marker riding the
    /// ring at the param's current post-modulation value. Purely a display
    /// accent — it is never the drag target.
    pub widget_knob_mod_dot: Color,
    /// P-lock accent (beads eseq-4seq / eseq-yr6w): the print-overlay
    /// rectangle drawn around a knob whose value is being printed onto
    /// passing steps, and the corner dot marking a param that already has a
    /// p-lock somewhere in the pattern. Deliberately NOT macro green — the
    /// macro-mapping rectangle and macro-owned dot own that hue. Kept in the
    /// muted teal register the map-mode and mods-tab borders sit in — the
    /// bright p-lock readout cyan reads as a highlighter next to them.
    pub widget_plock_accent: Color,
    pub widget_toggle_on: Color,
    pub widget_toggle_off: Color,
    pub widget_toggle_knob_on: Color,
    pub widget_toggle_knob_off: Color,
    pub sequencer_step_border: Color,
    pub sequencer_step_selected_border: Color,
    pub sequencer_step_off_fill: Color,
    pub sequencer_step_off_fill_alt: Color,
    pub patcher_bg: Color,
    pub patcher_grid_minor: Color,
    pub patcher_grid_major: Color,
    pub patcher_text: Color,
    pub patcher_text_muted: Color,
    pub patcher_error: Color,
    pub patcher_cable: Color,
    pub patcher_feedback_cable: Color,
    /// A multichannel (tensor) cable: drawn dashed and thicker, Max-mc style
    /// (docs/patcher-tensor-cables-spec.md §5).
    pub patcher_tensor_cable: Color,
    /// The second colour a multichannel cable's stroke alternates with.
    pub patcher_tensor_cable_alt: Color,
    pub patcher_marquee_fill: Color,
    pub patcher_marquee_border: Color,
    pub patcher_node_bg: Color,
    pub patcher_node_border: Color,
    pub patcher_node_text: Color,
    pub patcher_node_tail_text: Color,
    pub patcher_node_tail_text_hover: Color,
    pub patcher_io_node_bg: Color,
    pub patcher_io_node_border: Color,
    pub patcher_io_node_text: Color,
    pub patcher_param_node_bg: Color,
    pub patcher_param_node_border: Color,
    pub patcher_param_node_text: Color,
    /// A macro instance's name: set apart from operators the way params are.
    pub patcher_macro_node_text: Color,
    pub patcher_code_node_bg: Color,
    pub patcher_code_node_border: Color,
    pub patcher_code_node_text: Color,
    pub patcher_node_hover_border: Color,
    pub patcher_node_selected_border: Color,
    pub patcher_port_input: Color,
    pub patcher_port_output: Color,
    pub patcher_edit_selection: Color,
    pub patcher_edit_cursor: Color,
    pub patcher_alignment_guide: Color,
    pub patcher_tooltip_bg: Color,
    pub patcher_tooltip_border: Color,
    pub patcher_tooltip_text: Color,
    pub patcher_back_button_bg: Color,
    pub patcher_back_button_hover_bg: Color,
    pub patcher_back_button_border: Color,
    pub patcher_back_button_hover_border: Color,
    pub patcher_back_button_text: Color,
    pub patcher_back_button_hover_text: Color,
    pub patcher_agentic_card_bg: Color,
    pub patcher_agentic_card_border: Color,
    pub patcher_agentic_card_border_active: Color,
    pub patcher_agentic_card_error_bg: Color,
    pub patcher_agentic_box_bg: Color,
    pub patcher_agentic_box_border: Color,
    pub patcher_agentic_header_text: Color,
    pub patcher_agentic_body_text: Color,
    pub patcher_agentic_placeholder_text: Color,
    pub patcher_agentic_chip_bg: Color,
    pub patcher_agentic_chip_border: Color,
    pub patcher_agentic_chip_text: Color,
    pub patcher_agentic_send_bg: Color,
    pub patcher_agentic_send_glyph: Color,
    pub patcher_agentic_spinner: Color,
    pub border_active: Color,
    pub border_inactive: Color,
    /// Filled list-style browser icons (tree rows). The rail keeps the
    /// stroke style; these only color the tiles and folder silhouettes.
    pub list_icon_detail: Color,
    pub list_icon_folder: Color,
    pub list_icon_instrument: Color,
    pub list_icon_sample: Color,
    pub list_icon_kit: Color,
    pub list_icon_audio_fx: Color,
    pub list_icon_midi_fx: Color,
    pub list_icon_preset: Color,
    pub list_icon_lfo: Color,
    pub list_icon_misc: Color,
    /// Process lanes in the step editor: lane fill, strip accents, wire chips.
    /// Distinct from the macro (green) and modulation hues.
    pub process_lane_accent: Color,
    /// Highlight painted on every target a process port can bind to while its
    /// map button is armed (step-param tabs, other lanes, device params).
    pub process_map_arm_bg: Color,
    /// The sampler's waveform and control well; follows
    /// `instrument_control_bg` unless a theme sets it.
    pub sampler_control_bg: Color,
    /// Ruler, grid and markers drawn on `sampler_control_bg`; follows `dim`
    /// unless a theme sets it.
    pub sampler_grid: Color,
    /// Ink that reads on `instrument_control_bg`: light on a dark theme,
    /// dark on a light one.
    pub instrument_control_contrast: Color,
    /// Chip behind `ui-lego-header-s` titles; transparent leaves the accent
    /// text bare on the panel.
    pub lego_header_bg: Color,
    /// Fill and ring around a modulatable param while the mods tab is open.
    pub param_mod_bg: Color,
    pub param_mod_border: Color,
    /// The mods tab's outer well; follows `black` unless a theme sets it.
    pub mod_panel_bg: Color,
    /// Modal surface (command palette); follows `dropdown_menu_bg` unless a
    /// theme sets it.
    pub modal_bg: Color,
    /// Drop shadow under modals and the command palette; transparent draws
    /// none.
    pub modal_shadow: Color,
    /// Filterbank section titles; follows `filterbank_control_on`.
    pub filterbank_heading: Color,
    /// Grid on response-curve editors (chorus filters); follows
    /// `border_inactive`.
    pub curve_editor_grid: Color,
    /// Well behind filter / response-curve editors, shared so they read as
    /// one family; follows `instrument_control_bg`.
    pub curve_editor_bg: Color,
    /// Dots, labels and traces drawn on `curve_editor_bg` (the VILLAIN
    /// family maps); follows `dim`.
    pub curve_editor_fg: Color,
    /// Track and group names in the sequencer while muted.
    pub track_name_muted_fg: Color,
    /// Time ruler across the top of timelines (piano roll, arrangement);
    /// follows `status_bg`.
    pub timeline_ruler_bg: Color,
    /// Ruler labels and bar ticks; follows `fg_muted`.
    pub timeline_ruler_fg: Color,
    /// Labels and readouts on the compressor's display; follows `dim`.
    pub compressor_text: Color,
    /// Unlit text on the transport LED (scene numbers, MET/ROLL/WAV);
    /// follows `dimmer`.
    pub transport_led_dim: Color,
    /// Color a rack's pads and clip cells wash toward by its alpha;
    /// transparent keeps the dark glass.
    pub rack_cell_wash: Color,
    /// Rack clip cell numbers; follows `clock_fg`.
    pub rack_cell_fg: Color,
    /// The envelope editor on generated param panels; follows
    /// `instrument_control_bg`.
    pub param_adsr_bg: Color,
    /// The Clip View's loop bar while the clip loops.
    pub clip_loop_bar: Color,
    /// The Clip View's loop bar while it does not.
    pub clip_loop_bar_off: Color,
    /// The Clip View's start/end flags while the clip loops.
    pub clip_flag: Color,
    /// The start/end flags of a clip that does not loop.
    pub clip_flag_unlooped: Color,
    /// The warp marker / onset strip's shade.
    pub clip_marker_strip_bg: Color,
    /// The lines along that strip's top and bottom.
    pub clip_marker_strip_border: Color,
    /// The tint on every other beat of the ruler and body.
    pub clip_beat_shade: Color,
    /// Theme slots that hold a widget instead of a color (see
    /// [`WidgetSlots`]): part of the theme value, so a `current()` snapshot
    /// and `set_current` carry them on every thread.
    pub widgets: WidgetSlots,
}

/// A list row's text color: on a selected row the theme's
/// `list_selected_fg` when it sets one (alpha > 0), otherwise `base`.
pub fn list_row_fg(selected: bool, base: Color) -> Color {
    if !selected {
        return base;
    }
    let fg = LIST_SELECTED_FG();
    if fg.a > 0.0 { fg } else { base }
}

thread_local! {
    /// Slot names read while [`record_slot_reads`] runs on this thread.
    static SLOT_READS: std::cell::RefCell<Option<Vec<&'static str>>> =
        const { std::cell::RefCell::new(None) };
    /// Fast gate so the getters on the render path skip the RefCell.
    static RECORDING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[inline]
fn record_slot_read(field: &'static str) {
    if !RECORDING.with(std::cell::Cell::get) {
        return;
    }
    SLOT_READS.with(|reads| {
        if let Ok(mut reads) = reads.try_borrow_mut()
            && let Some(reads) = reads.as_mut()
            && !reads.contains(&field)
        {
            reads.push(field);
        }
    });
}

/// Run `f` and report which theme slots it read (through a slot getter or a
/// named color), as keyword names (`button-primary-bg`) in first-read order.
/// Used by the theme editor's pick mode to ask "what does this widget paint
/// with": build the widget's primitives inside this.
pub fn record_slot_reads<R>(f: impl FnOnce() -> R) -> (R, Vec<String>) {
    let previous = SLOT_READS.with(|reads| reads.borrow_mut().replace(Vec::new()));
    let was_recording = RECORDING.with(|recording| recording.replace(true));
    let result = f();
    RECORDING.with(|recording| recording.set(was_recording));
    let reads = SLOT_READS.with(|reads| std::mem::replace(&mut *reads.borrow_mut(), previous));
    let names = reads
        .unwrap_or_default()
        .into_iter()
        .map(|field| field.replace('_', "-"))
        .collect();
    (result, names)
}

macro_rules! theme_slots {
    ($(($field:ident, $getter:ident, $default:expr)),+ $(,)?) => {
        pub fn default_theme() -> Theme {
            Theme {
                $($field: $default,)+
                widgets: WidgetSlots::NONE,
            }
        }

        pub fn reactive_fields() -> Vec<(&'static str, Value)> {
            let theme = current();
            vec![
                $((stringify!($field), color_to_value(theme.$field)),)+
            ]
        }

        pub fn sync_from_value(value: &Value) {
            let mut theme = current();
            let prev = theme;
            apply_value_to(&mut theme, value);
            if theme != prev {
                set_current(theme);
            }
        }

        /// Fold a theme map (as `apply-theme` takes it) into `theme`
        /// without publishing it.
        pub fn apply_value_to(theme: &mut Theme, value: &Value) {
            if let Value::Map(map) = value {
                let mut widgets = theme.widgets.slots();
                // Each key normalized once (the first spelling of a slot
                // wins, as the old per-slot scan found it): the host syncs
                // THEME after every Lisp invoke, so a per-slot scan of every
                // key (slots x keys allocations) cost ~13ms per call.
                let mut normalized = HashMap::with_capacity(map.len());
                for (key, value) in map.iter() {
                    normalized.entry(normalize_name(key)).or_insert(value);
                }
                $(
                    if let Some(value) = map
                        .get(stringify!($field))
                        .or_else(|| normalized.get(stringify!($field)).copied())
                    {
                        let value = value.borrow();
                        if let Some(color) = parse_color_value(&value) {
                            theme.$field = color;
                            widgets.remove(stringify!($field));
                        } else if let Some(widget) = parse_widget_value(&value) {
                            // The color field keeps its last value: code that
                            // reads the slot as a color still gets one.
                            widgets.insert(stringify!($field).to_string(), widget);
                        }
                    }
                )+
                theme.widgets = WidgetSlots::intern(widgets);
            }
        }

        /// Every color slot of `theme` in declaration order, by its Lisp
        /// keyword name (`status-ui-bg`).
        pub fn slot_colors_in(theme: &Theme) -> Vec<(String, Color)> {
            vec![
                $((stringify!($field).replace('_', "-"), theme.$field),)+
            ]
        }

        pub fn named_color(name: &str) -> Option<Color> {
            let theme = current();
            named_color_in(&theme, name)
        }

        pub fn named_color_in(theme: &Theme, name: &str) -> Option<Color> {
            let normalized = normalize_name(name);
            match normalized.as_str() {
                "primary" => { record_slot_read("accent"); Some(theme.accent) }
                "secondary" => { record_slot_read("red"); Some(theme.red) }
                "gray" | "grey" => { record_slot_read("bright_black"); Some(theme.bright_black) }
                "dim" => { record_slot_read("dim"); Some(theme.dim) }
                "dimmer" => { record_slot_read("dimmer"); Some(theme.dimmer) }
                "transparent" | "none" => Some(Color::rgba(0.0, 0.0, 0.0, 0.0)),
                $(
                    stringify!($field) => {
                        record_slot_read(stringify!($field));
                        Some(theme.$field)
                    }
                )+
                _ => None,
            }
        }

        $(
            #[allow(non_snake_case)]
            pub fn $getter() -> Color {
                record_slot_read(stringify!($field));
                current().$field
            }
        )+
    };
}

theme_slots!(
    (compressor_bg, COMPRESSOR_BG, Color::rgba(0.02, 0.022, 0.025, 1.0)),
    (compressor_output, COMPRESSOR_OUTPUT, Color::rgba(0.52, 0.54, 0.56, 0.88)),
    (compressor_gr, COMPRESSOR_GR, Color::rgba(1.0, 0.62, 0.25, 1.0)),
    (compressor_threshold, COMPRESSOR_THRESHOLD, Color::rgba(0.45, 0.78, 0.95, 1.0)),
    (rack_view_on, RACK_VIEW_ON, Color::rgba(1.0, 0.58, 0.25, 1.0)),
    (rack_view_off, RACK_VIEW_OFF, Color::rgba(0.24, 0.25, 0.26, 1.0)),
    (rack_view_on_fg, RACK_VIEW_ON_FG, Color::rgba(0.10, 0.10, 0.11, 1.0)),
    (rack_view_off_fg, RACK_VIEW_OFF_FG, Color::rgba(0.58, 0.59, 0.60, 1.0)),
    (rack_macro_off_fg, RACK_MACRO_OFF_FG, Color::rgba(0.72, 0.73, 0.74, 1.0)),
    (rack_row_selected_border, RACK_ROW_SELECTED_BORDER, Color::rgba(0.48, 0.50, 0.52, 1.0)),
    (rack_row_border, RACK_ROW_BORDER, Color::rgba(0.16, 0.17, 0.19, 1.0)),
    (rack_mapping_border, RACK_MAPPING_BORDER, Color::rgba(0.18, 0.85, 0.42, 0.9)),
    (rack_mapping_bg, RACK_MAPPING_BG, Color::rgba(0.18, 0.85, 0.42, 1.0)),
    (process_lane_accent, PROCESS_LANE_ACCENT, Color::rgba(0.94, 0.63, 0.24, 1.0)),
    (process_map_arm_bg, PROCESS_MAP_ARM_BG, Color::rgba(0.50, 0.34, 0.12, 1.0)),
    (plock_base, PLOCK_BASE, Color::rgba(0.54509807, 0.54509807, 0.5882353, 1.0)),
    (eq8_active_text, EQ8_ACTIVE_TEXT, Color::from_hex(0xc8, 0xff, 0x00)),
    (eq8_badge_bg, EQ8_BADGE_BG, Color::from_hex(0xc8, 0xff, 0x00)),
    (filter_table_badge_bg, FILTER_TABLE_BADGE_BG, Color::from_hex(0xc8, 0xff, 0x00)),
    (mod_port_selected, MOD_PORT_SELECTED, Color::rgba(1.0, 0.18, 0.12, 1.0)),
    (mod_port_pending, MOD_PORT_PENDING, Color::rgba(0.48, 0.86, 1.0, 1.0)),
    (mod_port_output, MOD_PORT_OUTPUT, Color::rgba(0.10, 0.58, 1.0, 1.0)),
    (mod_port_input, MOD_PORT_INPUT, Color::rgba(1.0, 0.52, 0.16, 1.0)),
    (mod_port_inactive, MOD_PORT_INACTIVE, Color::rgba(0.10, 0.11, 0.13, 1.0)),
    (mod_port_output_inner, MOD_PORT_OUTPUT_INNER, Color::rgba(0.015, 0.035, 0.055, 1.0)),
    (mod_port_input_inner, MOD_PORT_INPUT_INNER, Color::rgba(0.035, 0.018, 0.006, 1.0)),
    (mod_port_inactive_inner, MOD_PORT_INACTIVE_INNER, Color::rgba(0.02, 0.025, 0.03, 1.0)),
    (mod_cable, MOD_CABLE, Color::rgba(0.10, 0.58, 1.0, 0.92)),
    (mod_cable_highlight, MOD_CABLE_HIGHLIGHT, Color::rgba(0.78, 0.94, 1.0, 0.38)),
    (mod_cable_selected, MOD_CABLE_SELECTED, Color::rgba(1.0, 0.16, 0.10, 0.96)),
    (mod_cable_selected_highlight, MOD_CABLE_SELECTED_HIGHLIGHT, Color::rgba(1.0, 0.66, 0.58, 0.42)),
    (mod_cable_preview, MOD_CABLE_PREVIEW, Color::rgba(0.42, 0.84, 1.0, 0.84)),
    (mod_cable_preview_highlight, MOD_CABLE_PREVIEW_HIGHLIGHT, Color::rgba(0.88, 0.98, 1.0, 0.36)),
    (mod_cable_lane_tint, MOD_CABLE_LANE_TINT, Color::rgba(1.0, 0.35, 0.0, 0.0)),
    (browser_primary_fg, BROWSER_PRIMARY_FG, Color::from_hex(0xe0, 0xe0, 0xe0)),
    (adsr_curve, ADSR_CURVE, Color::rgba(0.4431372549, 0.7490196078, 0.8117647059, 1.0)),
    (adsr_bg, ADSR_BG, Color::rgba(0.035, 0.038, 0.043, 1.0)),
    (adsr_grid, ADSR_GRID, Color::rgba(0.48, 0.50, 0.52, 0.32)),
    (adsr_point, ADSR_POINT, Color::rgba(1.0, 0.55, 0.16, 1.0)),
    (phaser_bg, PHASER_BG, Color::rgba(0.045, 0.048, 0.052, 0.72)),
    (phaser_grid, PHASER_GRID, Color::rgba(0.36, 0.36, 0.38, 0.30)),
    (phaser_left, PHASER_LEFT, Color::rgba(1.0, 0.62, 0.25, 1.0)),
    (phaser_right, PHASER_RIGHT, Color::rgba(0.45, 0.78, 0.95, 1.0)),
    (phaser_spectrum_min, PHASER_SPECTRUM_MIN, Color::rgba(0.02, 0.025, 0.03, 0.28)),
    (phaser_spectrum_mid, PHASER_SPECTRUM_MID, Color::rgba(0.12, 0.30, 0.34, 0.18)),
    (phaser_spectrum_max, PHASER_SPECTRUM_MAX, Color::rgba(0.35, 0.68, 0.72, 0.30)),
    (phaser_spectrum_line, PHASER_SPECTRUM_LINE, Color::rgba(0.42, 0.76, 0.78, 0.28)),
    (phaser_spectrum_fill, PHASER_SPECTRUM_FILL, Color::rgba(0.10, 0.36, 0.38, 0.12)),
    (phaser_spectrum_bg, PHASER_SPECTRUM_BG, Color::rgba(0.02, 0.025, 0.03, 1.0)),
    (phaser_wave_on_bg, PHASER_WAVE_ON_BG, Color::rgba(0.45, 0.78, 0.95, 1.0)),
    (ott_high, OTT_HIGH, Color::rgba(0.93, 0.85, 0.36, 1.0)),
    (ott_mid, OTT_MID, Color::rgba(0.45, 0.78, 0.95, 1.0)),
    (ott_low, OTT_LOW, Color::rgba(1.00, 0.62, 0.25, 1.0)),
    (ott_control_on, OTT_CONTROL_ON, Color::rgba(0.94, 0.69, 0.32, 1.0)),
    (ott_frequency_fg, OTT_FREQUENCY_FG, Color::rgba(0.75, 0.75, 0.75, 1.0)),
    (dynamics_knob_track, DYNAMICS_KNOB_TRACK, Color::rgba(0.4, 0.4, 0.4, 1.0)),
    (multiband_bg, MULTIBAND_BG, Color::rgba(0.045, 0.048, 0.052, 1.0)),
    (multiband_grid, MULTIBAND_GRID, Color::rgba(0.36, 0.36, 0.38, 0.34)),
    (multiband_level, MULTIBAND_LEVEL, Color::rgba(0.36, 0.72, 0.92, 1.0)),
    (multiband_gain, MULTIBAND_GAIN, Color::rgba(1.0, 0.62, 0.25, 1.0)),
    (reverb_curve, REVERB_CURVE, Color::rgba(0.32, 0.68, 0.96, 1.0)),
    (reverb_curve_bg, REVERB_CURVE_BG, Color::rgba(0.055, 0.058, 0.06, 1.0)),
    (reverb_curve_grid, REVERB_CURVE_GRID, Color::rgba(0.34, 0.34, 0.36, 0.55)),
    (reverb_curve_point, REVERB_CURVE_POINT, Color::rgba(1.0, 0.62, 0.25, 1.0)),
    (eq8_band_selected, EQ8_BAND_SELECTED, Color::rgba(1.0, 0.74, 0.22, 1.0)),
    (eq8_curve, EQ8_CURVE, Color::rgba(1.0, 0.54, 0.14, 1.0)),
    (eq8_selected, EQ8_SELECTED, Color::rgba(1.0, 0.78, 0.18, 1.0)),
    (eq8_spectrum, EQ8_SPECTRUM, Color::rgba(0.08, 0.52, 0.54, 0.30)),
    (eq8_spectrum_peak, EQ8_SPECTRUM_PEAK, Color::rgba(0.40, 0.92, 0.86, 0.74)),
    (eq8_default_bg, EQ8_DEFAULT_BG, Color::rgba(0.045, 0.048, 0.052, 1.0)),
    (eq8_default_spectrum, EQ8_DEFAULT_SPECTRUM, Color::rgba(0.12, 0.58, 0.62, 0.30)),
    (eq8_default_spectrum_peak, EQ8_DEFAULT_SPECTRUM_PEAK, Color::rgba(0.42, 0.95, 0.88, 0.74)),
    (eq8_spectrum_min, EQ8_SPECTRUM_MIN, Color::rgba(0.03, 0.035, 0.04, 1.0)),
    (eq8_default_curve, EQ8_DEFAULT_CURVE, Color::rgba(1.0, 0.58, 0.18, 1.0)),
    (eq8_inactive, EQ8_INACTIVE, Color::rgba(0.50, 0.52, 0.54, 0.72)),
    (eq8_grid, EQ8_GRID, Color::rgba(0.42, 0.43, 0.45, 0.34)),
    (filter_table_editor_bg, FILTER_TABLE_EDITOR_BG, Color::rgba(0.030, 0.040, 0.055, 1.0)),
    (filter_table_editor_grid, FILTER_TABLE_EDITOR_GRID, Color::rgba(0.30, 0.32, 0.36, 0.5)),
    (filter_table_wave, FILTER_TABLE_WAVE, Color::rgba(1.0, 0.62, 0.25, 1.0)),
    (filter_table_wave_inactive, FILTER_TABLE_WAVE_INACTIVE, Color::rgba(0.20, 0.43, 0.72, 0.14)),
    (filter_table_wave_bg, FILTER_TABLE_WAVE_BG, Color::rgba(0.035, 0.045, 0.060, 1.0)),
    (filter_table_response, FILTER_TABLE_RESPONSE, Color::rgba(0.78, 0.84, 0.92, 0.96)),
    (filter_table_spectrum, FILTER_TABLE_SPECTRUM, Color::rgba(0.18, 0.38, 0.64, 0.30)),
    (filter_table_spectrum_peak, FILTER_TABLE_SPECTRUM_PEAK, Color::rgba(0.36, 0.62, 0.92, 0.58)),
    (filterbank_control_on, FILTERBANK_CONTROL_ON, Color::rgba(0.98, 0.78, 0.14, 1.0)),
    (filterbank_readout, FILTERBANK_READOUT, Color::rgba(0.93, 0.88, 0.72, 1.0)),
    (scene_active_base, SCENE_ACTIVE_BASE, Color::rgba(0.00, 0.01, 0.42, 1.0)),
    (scene_hover_base, SCENE_HOVER_BASE, Color::rgba(0.10, 0.10, 0.12, 0.72)),
    (scene_push_base, SCENE_PUSH_BASE, Color::rgba(0.04, 0.24, 0.88, 1.0)),
    (scene_queued_base, SCENE_QUEUED_BASE, Color::rgba(0.01, 0.03, 0.38, 1.0)),
    (scene_queued_pulse, SCENE_QUEUED_PULSE, Color::rgba(0.04, 0.10, 0.30, 0.0)),
    (scene_bank_indicator, SCENE_BANK_INDICATOR, Color::rgba(0.20, 0.52, 1.0, 1.0)),
    (scene_action_base, SCENE_ACTION_BASE, Color::rgba(0.00, 0.01, 0.02, 1.0)),
    (scene_active_fg, SCENE_ACTIVE_FG, Color::from_hex(0xe0, 0xe0, 0xe0)),
    (scene_clip_bg, SCENE_CLIP_BG, Color::rgba(0.52, 0.56, 0.62, 1.0)),
    (scene_clip_fg, SCENE_CLIP_FG, Color::rgba(0.2, 0.2, 0.2, 1.0)),
    (clip_label_fg, CLIP_LABEL_FG, Color::rgba(0.2, 0.2, 0.2, 1.0)),
    (icon_fg, ICON_FG, Color::rgba(0.75, 0.75, 0.78, 1.0)),
    (icon_active_fg, ICON_ACTIVE_FG, Color::rgba(1.0, 1.0, 1.0, 1.0)),
    (save_icon_fg, SAVE_ICON_FG, Color::rgba(0.92, 0.92, 0.96, 1.0)),
    (play_active_base, PLAY_ACTIVE_BASE, Color::rgba(0.05, 0.28, 0.03, 1.0)),
    (arrangement_return_base, ARRANGEMENT_RETURN_BASE, Color::rgba(0.80, 0.38, 0.16, 1.0)),
    (arrangement_return_fg, ARRANGEMENT_RETURN_FG, Color::rgba(0.10, 0.045, 0.02, 1.0)),
    (record_active_base, RECORD_ACTIVE_BASE, Color::rgba(0.12, 0.001, 0.001, 1.0)),
    (record_idle_fg, RECORD_IDLE_FG, Color::rgba(0.65, 0.18, 0.18, 1.0)),
    (clock_fg, CLOCK_FG, Color::rgba(0.85, 0.85, 0.85, 1.0)),
    (transport_led_bg, TRANSPORT_LED_BG, Color::rgba(0.035, 0.035, 0.040, 1.0)),
    (transport_controls_bg, TRANSPORT_CONTROLS_BG, Color::rgba(0.075, 0.075, 0.090, 1.0)),
    (preset_save_bg, PRESET_SAVE_BG, Color::rgba(0.08, 0.08, 0.01, 1.0)),
    (preset_save_active_bg, PRESET_SAVE_ACTIVE_BG, Color::rgba(0.00, 0.35, 0.82, 1.0)),
    (device_enabled, DEVICE_ENABLED, Color::rgba(1.0, 0.8, 0.12, 1.0)),
    (device_disabled, DEVICE_DISABLED, Color::rgba(0.0, 0.0, 0.0, 1.0)),
    (sequencer_toggle_off_bg, SEQUENCER_TOGGLE_OFF_BG, Color::rgba(0.08, 0.09, 0.10, 1.0)),
    (sequencer_solo_on_bg, SEQUENCER_SOLO_ON_BG, Color::rgba(0.72, 0.10, 0.10, 1.0)),
    (sequencer_solo_on_fg, SEQUENCER_SOLO_ON_FG, Color::from_hex(0xe0, 0xe0, 0xe0)),
    (sampler_toggle_off_bg, SAMPLER_TOGGLE_OFF_BG, Color::rgba(0.1, 0.1, 0.1, 0.5)),
    (poly_off_bg, POLY_OFF_BG, Color::rgba(0.1, 0.1, 0.1, 1.0)),
    (poly_off_fg, POLY_OFF_FG, Color::from_hex(0xe0, 0xe0, 0xe0)),
    (sampler_dropdown_bg, SAMPLER_DROPDOWN_BG, Color::rgba(0.1, 0.1, 0.1, 0.3)),
    (effect_mode_on_bg, EFFECT_MODE_ON_BG, Color::rgba(1.0, 0.62, 0.25, 1.0)),
    (delay_reverb_mode_on_bg, DELAY_REVERB_MODE_ON_BG, Color::rgba(0.36, 0.80, 0.50, 1.0)),
    (delay_mode_readout_fg, DELAY_MODE_READOUT_FG, Color::rgba(0.93, 0.88, 0.78, 1.0)),
    (number_slider_fill, NUMBER_SLIDER_FILL, Color::rgba(0.1, 0.2, 0.6, 1.0)),
    (sequencer_volume_handle, SEQUENCER_VOLUME_HANDLE, Color::rgba(0.90, 0.91, 0.93, 0.64)),
    (mixer_volume_handle, MIXER_VOLUME_HANDLE, Color::rgba(0.78, 0.80, 0.83, 1.0)),
    (arrangement_loop, ARRANGEMENT_LOOP, Color::rgba(0.92, 0.72, 0.25, 1.0)),
    (arrangement_cursor, ARRANGEMENT_CURSOR, Color::rgba(0.32, 0.78, 0.94, 1.0)),
    (piano_white_key, PIANO_WHITE_KEY, Color::rgba(0.93, 0.93, 0.95, 1.0)),
    (piano_key_border, PIANO_KEY_BORDER, Color::rgba(0.101960784, 0.101960784, 0.11372549, 1.0)),
    (piano_black_key, PIANO_BLACK_KEY, Color::rgba(0.019607843, 0.019607843, 0.023529412, 1.0)),
    (piano_white_lane, PIANO_WHITE_LANE, Color::rgba(0.08627451, 0.08627451, 0.094117647, 1.0)),
    (piano_black_lane, PIANO_BLACK_LANE, Color::rgba(0.050980392, 0.050980392, 0.058823529, 1.0)),
    (timeline_grid_minor, TIMELINE_GRID_MINOR, Color::rgba(0.2, 0.2, 0.219607843, 1.0)),
    (timeline_playhead, TIMELINE_PLAYHEAD, Color::from_hex(0xc8, 0xff, 0x00)),
    (search_icon, SEARCH_ICON, Color::rgba(0.45, 0.47, 0.50, 1.0)),
    (text_input_bg, TEXT_INPUT_BG, Color::rgb(10.0 / 255.0 + 0.09, 10.0 / 255.0 + 0.10, 10.0 / 255.0 + 0.11)),
    (control_on_bg, CONTROL_ON_BG, Color::rgb(0.95, 0.48, 0.18)),
    (control_on_fg, CONTROL_ON_FG, Color::rgb(0.0, 0.0, 0.0)),
    (accent, ACCENT, Color::from_hex(0xc8, 0xff, 0x00)),
    (track_tint, TRACK_TINT, Color::rgba(0.0, 0.0, 0.0, 0.0)),
    (variant_tint, VARIANT_TINT, Color::rgba(0.0, 0.0, 0.0, 0.0)),
    (track_palette_0, TRACK_PALETTE_0, Color::rgba(0.0, 0.0, 0.0, 0.0)),
    (track_palette_1, TRACK_PALETTE_1, Color::rgba(0.0, 0.0, 0.0, 0.0)),
    (track_palette_2, TRACK_PALETTE_2, Color::rgba(0.0, 0.0, 0.0, 0.0)),
    (track_palette_3, TRACK_PALETTE_3, Color::rgba(0.0, 0.0, 0.0, 0.0)),
    (track_palette_4, TRACK_PALETTE_4, Color::rgba(0.0, 0.0, 0.0, 0.0)),
    (track_palette_5, TRACK_PALETTE_5, Color::rgba(0.0, 0.0, 0.0, 0.0)),
    (track_palette_6, TRACK_PALETTE_6, Color::rgba(0.0, 0.0, 0.0, 0.0)),
    (track_palette_7, TRACK_PALETTE_7, Color::rgba(0.0, 0.0, 0.0, 0.0)),
    (track_color_pink, TRACK_COLOR_PINK, Color::rgba(0.96, 0.28, 0.52, 1.0)),
    (track_color_orange, TRACK_COLOR_ORANGE, Color::rgba(0.98, 0.56, 0.20, 1.0)),
    (track_color_yellow, TRACK_COLOR_YELLOW, Color::rgba(0.95, 0.78, 0.18, 1.0)),
    (track_color_green, TRACK_COLOR_GREEN, Color::rgba(0.22, 0.78, 0.36, 1.0)),
    (track_color_teal, TRACK_COLOR_TEAL, Color::rgba(0.10, 0.74, 0.68, 1.0)),
    (track_color_sky, TRACK_COLOR_SKY, Color::rgba(0.12, 0.64, 0.96, 1.0)),
    (track_color_blue, TRACK_COLOR_BLUE, Color::rgba(0.34, 0.48, 0.98, 1.0)),
    (track_color_violet, TRACK_COLOR_VIOLET, Color::rgba(0.62, 0.38, 0.98, 1.0)),
    (track_color_magenta, TRACK_COLOR_MAGENTA, Color::rgba(0.86, 0.30, 0.92, 1.0)),
    (track_color_red, TRACK_COLOR_RED, Color::rgba(0.90, 0.18, 0.24, 1.0)),
    (track_color_aqua, TRACK_COLOR_AQUA, Color::rgba(0.38, 0.86, 0.82, 1.0)),
    (track_color_lime, TRACK_COLOR_LIME, Color::rgba(0.74, 0.86, 0.24, 1.0)),
    (bg, BG, Color::from_hex(0x0a, 0x0a, 0x0a)),
    (fg, FG, Color::from_hex(0xe0, 0xe0, 0xe0)),
    (fg_muted, FG_MUTED, Color::from_hex(0x50, 0x50, 0x50)),
    (dim, DIM, Color::from_hex(0x6c, 0x6c, 0x70)),
    (dimmer, DIMMER, Color::from_hex(0x53, 0x53, 0x55)),
    (black, BLACK, Color::from_hex(0x05, 0x05, 0x05)),
    (red, RED, Color::from_hex(0xff, 0x3b, 0x3b)),
    (green, GREEN, Color::from_hex(0xc8, 0xff, 0x00)),
    (yellow, YELLOW, Color::from_hex(0xc8, 0xff, 0x00)),
    (blue, BLUE, Color::from_hex(0x5a, 0x9e, 0xff)),
    (magenta, MAGENTA, Color::from_hex(0xc8, 0xff, 0x00)),
    (cyan, CYAN, Color::from_hex(0x61, 0xff, 0xca)),
    (white, WHITE, Color::from_hex(0xe0, 0xe0, 0xe0)),
    (
        bright_black,
        BRIGHT_BLACK,
        Color::from_hex(0x3a, 0x3a, 0x3a)
    ),
    (bright_red, BRIGHT_RED, Color::from_hex(0xff, 0x6b, 0x6b)),
    (
        bright_yellow,
        BRIGHT_YELLOW,
        Color::from_hex(0xd4, 0xff, 0x40)
    ),
    (purple, PURPLE, Color::from_hex(0xc8, 0xff, 0x00)),
    (cursor, CURSOR, Color::from_hex(0xc8, 0xff, 0x00)),
    (syn_comment, SYN_COMMENT, Color::from_hex(0x3a, 0x3a, 0x3a)),
    (syn_string, SYN_STRING, Color::from_hex(0x61, 0xff, 0xca)),
    (syn_number, SYN_NUMBER, Color::from_hex(0xff, 0xca, 0x85)),
    (syn_keyword, SYN_KEYWORD, Color::from_hex(0xc8, 0xff, 0x00)),
    (syn_builtin, SYN_BUILTIN, Color::from_hex(0xff, 0xca, 0x85)),
    (syn_special, SYN_SPECIAL, Color::from_hex(0x5a, 0x9e, 0xff)),
    (
        syn_delimiter,
        SYN_DELIMITER,
        Color::from_hex(0x55, 0x55, 0x55)
    ),
    (bg_region, BG_REGION, Color::from_hex(0xb6, 0xd8, 0x2d)),
    (bg_sexp, BG_SEXP, Color::rgba(0.12, 0.14, 0.05, 1.0)),
    (
        bg_eval_flash,
        BG_EVAL_FLASH,
        Color::rgba(0.784, 1.0, 0.0, 0.20)
    ),
    (
        bg_match_paren,
        BG_MATCH_PAREN,
        Color::from_hex(0xc8, 0xff, 0x00)
    ),
    (
        fg_match_paren,
        FG_MATCH_PAREN,
        Color::from_hex(0x05, 0x05, 0x05)
    ),
    (buffer_bg, BUFFER_BG, Color::from_hex(0x12, 0x12, 0x13)),
    (text_buffer_bg, TEXT_BUFFER_BG, Color::rgba(0.0, 0.0, 0.0, 0.0)),
    (
        buffer_tab_bar_bg,
        BUFFER_TAB_BAR_BG,
        Color::from_hex(0x14, 0x14, 0x14)
    ),
    (
        buffer_tab_selected_bg,
        BUFFER_TAB_SELECTED_BG,
        Color::from_hex(0x28, 0x28, 0x2a)
    ),
    (
        buffer_tab_selected_border,
        BUFFER_TAB_SELECTED_BORDER,
        Color::from_hex(0x68, 0x68, 0x70)
    ),
    (
        buffer_tab_fg,
        BUFFER_TAB_FG,
        Color::from_hex(0x8a, 0x8d, 0x92)
    ),
    (
        buffer_tab_selected_fg,
        BUFFER_TAB_SELECTED_FG,
        Color::from_hex(0xe8, 0xe8, 0xea)
    ),
    (
        buffer_tab_selected_highlight,
        BUFFER_TAB_SELECTED_HIGHLIGHT,
        Color::rgba(1.0, 1.0, 1.0, 0.18)
    ),
    (
        buffer_tab_selected_shadow,
        BUFFER_TAB_SELECTED_SHADOW,
        Color::rgba(0.0, 0.0, 0.0, 0.22)
    ),
    (status_fg, STATUS_FG, Color::from_hex(0xe0, 0xe0, 0xe0)),
    (status_bg, STATUS_BG, Color::from_hex(0x14, 0x14, 0x14)),
    (status_edge, STATUS_EDGE, Color::from_hex(0x23, 0x23, 0x23)),
    (
        status_chip_bg,
        STATUS_CHIP_BG,
        Color::from_hex(0x1f, 0x1f, 0x1f)
    ),
    (
        status_mode_bg,
        STATUS_MODE_BG,
        Color::from_hex(0x2c, 0x2c, 0x2c)
    ),
    (
        status_chip_muted,
        STATUS_CHIP_MUTED,
        Color::from_hex(0x18, 0x23, 0x12)
    ),
    (
        status_ui_bg,
        STATUS_UI_BG,
        Color::from_hex(0xc8, 0xff, 0x00)
    ),
    (
        status_ui_fg,
        STATUS_UI_FG,
        Color::from_hex(0x05, 0x05, 0x05)
    ),
    (
        status_mix_bg,
        STATUS_MIX_BG,
        Color::from_hex(0x5a, 0x9e, 0xff)
    ),
    (
        status_mix_fg,
        STATUS_MIX_FG,
        Color::from_hex(0x05, 0x05, 0x05)
    ),
    (
        status_dirty_bg,
        STATUS_DIRTY_BG,
        Color::from_hex(0x4a, 0x33, 0x10)
    ),
    (
        status_dirty_fg,
        STATUS_DIRTY_FG,
        Color::from_hex(0xff, 0xde, 0xa6)
    ),
    (
        status_pos_bg,
        STATUS_POS_BG,
        Color::from_hex(0x10, 0x10, 0x10)
    ),
    (
        status_accent,
        STATUS_ACCENT,
        Color::from_hex(0x61, 0xff, 0xca)
    ),
    // Completion popup, shared by the code editor and the patcher node editor.
    // Both surfaces are the same widget in two hosts, so they read one palette;
    // `comp_unselected_bg` doubles as the panel background behind the rows.
    (
        comp_selected_bg,
        COMP_SELECTED_BG,
        Color::from_hex(0x32, 0x35, 0x3d)
    ),
    (
        comp_unselected_bg,
        COMP_UNSELECTED_BG,
        Color::from_hex(0x17, 0x18, 0x1b)
    ),
    (comp_border, COMP_BORDER, Color::from_hex(0x2e, 0x30, 0x36)),
    (comp_fg, COMP_FG, Color::from_hex(0x4c, 0xe0, 0x72)),
    (
        comp_selected_fg,
        COMP_SELECTED_FG,
        Color::from_hex(0x6a, 0xf0, 0x8d)
    ),
    (
        comp_category_fg,
        COMP_CATEGORY_FG,
        Color::from_hex(0x74, 0x78, 0x82)
    ),
    (comp_doc_bg, COMP_DOC_BG, Color::from_hex(0x15, 0x16, 0x19)),
    (
        comp_doc_border,
        COMP_DOC_BORDER,
        Color::from_hex(0x2b, 0x2d, 0x33)
    ),
    (comp_doc_fg, COMP_DOC_FG, Color::from_hex(0xa8, 0xac, 0xb8)),
    (
        comp_doc_title_fg,
        COMP_DOC_TITLE_FG,
        Color::from_hex(0xd8, 0xdc, 0xe8)
    ),
    // Window-level toast (bottom-right save confirmation / error).
    (toast_bg, TOAST_BG, Color::from_hex(0x1c, 0x1d, 0x21)),
    (toast_fg, TOAST_FG, Color::from_hex(0xd8, 0xdc, 0xe8)),
    (toast_border, TOAST_BORDER, Color::from_hex(0x34, 0x37, 0x3e)),
    (toast_success, TOAST_SUCCESS, Color::from_hex(0x4c, 0xe0, 0x72)),
    (toast_error, TOAST_ERROR, Color::from_hex(0xff, 0x5c, 0x5c)),
    (
        tree_row_alt_bg,
        TREE_ROW_ALT_BG,
        Color::from_hex(0x18, 0x18, 0x19)
    ),
    (fx_panel_bg, FX_PANEL_BG, Color::from_hex(0x22, 0x22, 0x23)),
    (
        fx_inner_panel_bg,
        FX_INNER_PANEL_BG,
        Color::from_hex(0x1b, 0x1b, 0x1c)
    ),
    (
        fx_panel_selected_bg,
        FX_PANEL_SELECTED_BG,
        Color::from_hex(0x2a, 0x2a, 0x2d)
    ),
    (
        fx_panel_header_bg,
        FX_PANEL_HEADER_BG,
        Color::from_hex(0x20, 0x20, 0x21)
    ),
    (
        fx_panel_header_selected_bg,
        FX_PANEL_HEADER_SELECTED_BG,
        Color::from_hex(0x2a, 0x2a, 0x2d)
    ),
    (
        fx_panel_border,
        FX_PANEL_BORDER,
        Color::from_hex(0x30, 0x30, 0x33)
    ),
    (
        instrument_panel_bg,
        INSTRUMENT_PANEL_BG,
        Color::from_hex(0x22, 0x22, 0x23)
    ),
    (
        instrument_control_bg,
        INSTRUMENT_CONTROL_BG,
        Color::from_hex(0x17, 0x17, 0x18)
    ),
    (
        instrument_group_bg,
        INSTRUMENT_GROUP_BG,
        Color::from_hex(0x12, 0x12, 0x13)
    ),
    (
        instrument_group_selected_bg,
        INSTRUMENT_GROUP_SELECTED_BG,
        Color::from_hex(0x20, 0x20, 0x22)
    ),
    (
        mixer_strip_bg,
        MIXER_STRIP_BG,
        Color::from_hex(0x22, 0x22, 0x24)
    ),
    (
        mixer_strip_selected_bg,
        MIXER_STRIP_SELECTED_BG,
        Color::from_hex(0x28, 0x28, 0x2b)
    ),
    (
        mixer_strip_muted_bg,
        MIXER_STRIP_MUTED_BG,
        Color::from_hex(0x18, 0x18, 0x1a)
    ),
    (
        mixer_strip_border,
        MIXER_STRIP_BORDER,
        Color::from_hex(0x38, 0x38, 0x3a)
    ),
    (
        mixer_strip_selected_border,
        MIXER_STRIP_SELECTED_BORDER,
        Color::from_hex(0x6b, 0x6b, 0x70)
    ),
    (
        mixer_control_bg,
        MIXER_CONTROL_BG,
        Color::from_hex(0x12, 0x13, 0x14)
    ),
    (
        mixer_label_bg,
        MIXER_LABEL_BG,
        Color::from_hex(0x21, 0x21, 0x24)
    ),
    (
        mixer_label_muted_bg,
        MIXER_LABEL_MUTED_BG,
        Color::from_hex(0x17, 0x17, 0x18)
    ),
    (
        button_primary_bg,
        BUTTON_PRIMARY_BG,
        Color::from_hex(0x00, 0x7a, 0xff)
    ),
    (
        button_primary_fg,
        BUTTON_PRIMARY_FG,
        Color::from_hex(0xff, 0xff, 0xff)
    ),
    (
        button_secondary_bg,
        BUTTON_SECONDARY_BG,
        Color::from_hex(0x36, 0x38, 0x3d)
    ),
    (
        button_secondary_fg,
        BUTTON_SECONDARY_FG,
        Color::from_hex(0xf0, 0xf0, 0xf2)
    ),
    (
        button_ghost_bg,
        BUTTON_GHOST_BG,
        Color::from_hex(0x22, 0x23, 0x26)
    ),
    (
        button_ghost_fg,
        BUTTON_GHOST_FG,
        Color::from_hex(0xf0, 0xf0, 0xf2)
    ),
    (
        button_danger_bg,
        BUTTON_DANGER_BG,
        Color::from_hex(0xff, 0x3b, 0x30)
    ),
    (
        button_danger_fg,
        BUTTON_DANGER_FG,
        Color::from_hex(0xf4, 0xf4, 0xf5)
    ),
    (
        button_border,
        BUTTON_BORDER,
        Color::rgba(1.0, 1.0, 1.0, 0.18)
    ),
    (
        button_highlight,
        BUTTON_HIGHLIGHT,
        Color::rgba(1.0, 1.0, 1.0, 0.12)
    ),
    (
        button_shadow,
        BUTTON_SHADOW,
        Color::rgba(0.0, 0.0, 0.0, 0.28)
    ),
    (dropdown_bg, DROPDOWN_BG, Color::from_hex(0x41, 0x43, 0x49)),
    (dropdown_fg, DROPDOWN_FG, Color::from_hex(0xf0, 0xf0, 0xf2)),
    (
        dropdown_ring,
        DROPDOWN_RING,
        Color::from_hex(0x00, 0x7a, 0xff)
    ),
    (
        dropdown_chevron,
        DROPDOWN_CHEVRON,
        Color::from_hex(0xf4, 0xf4, 0xf5)
    ),
    (
        dropdown_badge_bg,
        DROPDOWN_BADGE_BG,
        Color::from_hex(0x00, 0x7a, 0xff)
    ),
    // Hairline around the trigger; the shader brightens its top edge.
    (
        dropdown_border,
        DROPDOWN_BORDER,
        Color::rgba(1.0, 1.0, 1.0, 0.11)
    ),
    (
        dropdown_badge_border,
        DROPDOWN_BADGE_BORDER,
        Color::rgba(1.0, 1.0, 1.0, 0.16)
    ),
    (
        dropdown_menu_bg,
        DROPDOWN_MENU_BG,
        Color::from_hex(0x16, 0x16, 0x18)
    ),
    (
        dropdown_menu_border,
        DROPDOWN_MENU_BORDER,
        Color::from_hex(0x46, 0x46, 0x4a)
    ),
    (
        dropdown_hover_bg,
        DROPDOWN_HOVER_BG,
        Color::from_hex(0x00, 0x5a, 0xd1)
    ),
    (
        dropdown_check,
        DROPDOWN_CHECK,
        Color::from_hex(0xf0, 0xf0, 0xf2)
    ),
    (
        dropdown_scrollbar,
        DROPDOWN_SCROLLBAR,
        Color::rgba(1.0, 1.0, 1.0, 0.25)
    ),
    (
        inspect_overlay_fill,
        INSPECT_OVERLAY_FILL,
        Color::rgba(0.18, 0.55, 1.0, 0.18)
    ),
    (
        inspect_overlay_border,
        INSPECT_OVERLAY_BORDER,
        Color::rgba(0.35, 0.75, 1.0, 0.95)
    ),
    (
        widget_focus_bg,
        WIDGET_FOCUS_BG,
        Color::from_hex(0x2f, 0x36, 0x12)
    ),
    (
        list_selected_fg,
        LIST_SELECTED_FG,
        Color::rgba(0.0, 0.0, 0.0, 0.0)
    ),
    (
        widget_label_fg,
        WIDGET_LABEL_FG,
        Color::from_hex(0xe0, 0xe0, 0xe0)
    ),
    (
        widget_slider_filled,
        WIDGET_SLIDER_FILLED,
        Color::from_hex(0xc8, 0xff, 0x00)
    ),
    (
        widget_slider_track,
        WIDGET_SLIDER_TRACK,
        Color::from_hex(0x3a, 0x3a, 0x3a)
    ),
    (
        widget_slider_dot,
        WIDGET_SLIDER_DOT,
        Color::from_hex(0x58, 0x58, 0x5c)
    ),
    (
        widget_knob_filled,
        WIDGET_KNOB_FILLED,
        Color::from_hex(0xc8, 0xff, 0x00)
    ),
    (
        widget_knob_track,
        WIDGET_KNOB_TRACK,
        Color::from_hex(0x08, 0x08, 0x08)
    ),
    (
        widget_knob_mod_dot,
        WIDGET_KNOB_MOD_DOT,
        Color::from_hex(0x5a, 0xe6, 0xff)
    ),
    (
        widget_plock_accent,
        WIDGET_PLOCK_ACCENT,
        Color::from_hex(0x33, 0x9e, 0xb8)
    ),
    (
        widget_toggle_on,
        WIDGET_TOGGLE_ON,
        Color::from_hex(0x00, 0x7a, 0xff)
    ),
    (
        widget_toggle_off,
        WIDGET_TOGGLE_OFF,
        Color::from_hex(0x6f, 0x7a, 0x8f)
    ),
    (
        widget_toggle_knob_on,
        WIDGET_TOGGLE_KNOB_ON,
        Color::from_hex(0xff, 0xff, 0xff)
    ),
    (
        widget_toggle_knob_off,
        WIDGET_TOGGLE_KNOB_OFF,
        Color::from_hex(0xf1, 0xf3, 0xf7)
    ),
    (
        sequencer_step_border,
        SEQUENCER_STEP_BORDER,
        Color::from_hex(0x38, 0x38, 0x3b)
    ),
    (
        sequencer_step_selected_border,
        SEQUENCER_STEP_SELECTED_BORDER,
        Color::from_hex(0xe6, 0xeb, 0xf5)
    ),
    (
        sequencer_step_off_fill,
        SEQUENCER_STEP_OFF_FILL,
        Color::from_hex(0x0e, 0x0f, 0x11)
    ),
    (
        sequencer_step_off_fill_alt,
        SEQUENCER_STEP_OFF_FILL_ALT,
        Color::from_hex(0x26, 0x28, 0x29)
    ),
    (patcher_bg, PATCHER_BG, Color::from_hex(0x12, 0x12, 0x13)),
    (
        patcher_grid_minor,
        PATCHER_GRID_MINOR,
        Color::rgba(0.24, 0.24, 0.26, 0.34)
    ),
    (
        patcher_grid_major,
        PATCHER_GRID_MAJOR,
        Color::rgba(0.34, 0.34, 0.37, 0.46)
    ),
    (
        patcher_text,
        PATCHER_TEXT,
        Color::from_hex(0xe0, 0xe0, 0xe0)
    ),
    (
        patcher_text_muted,
        PATCHER_TEXT_MUTED,
        Color::from_hex(0xa8, 0xac, 0xb8)
    ),
    (
        patcher_error,
        PATCHER_ERROR,
        Color::from_hex(0xff, 0x6b, 0x73)
    ),
    (
        patcher_cable,
        PATCHER_CABLE,
        Color::rgba(0.74, 0.75, 0.84, 0.92)
    ),
    (
        patcher_feedback_cable,
        PATCHER_FEEDBACK_CABLE,
        Color::rgba(1.0, 0.59, 0.04, 0.88)
    ),
    (
        patcher_tensor_cable,
        PATCHER_TENSOR_CABLE,
        Color::rgba(0.47, 0.80, 0.96, 1.0)
    ),
    (
        patcher_tensor_cable_alt,
        PATCHER_TENSOR_CABLE_ALT,
        Color::rgba(0.13, 0.19, 0.22, 1.0)
    ),
    (
        patcher_marquee_fill,
        PATCHER_MARQUEE_FILL,
        Color::rgba(0.22, 0.48, 1.0, 0.12)
    ),
    (
        patcher_marquee_border,
        PATCHER_MARQUEE_BORDER,
        Color::rgba(0.38, 0.62, 1.0, 0.72)
    ),
    (
        patcher_node_bg,
        PATCHER_NODE_BG,
        Color::from_hex(0x16, 0x16, 0x1a)
    ),
    (
        patcher_node_border,
        PATCHER_NODE_BORDER,
        Color::from_hex(0x40, 0x40, 0x4a)
    ),
    (
        patcher_node_text,
        PATCHER_NODE_TEXT,
        Color::from_hex(0x4c, 0xe0, 0x72)
    ),
    (
        patcher_node_tail_text,
        PATCHER_NODE_TAIL_TEXT,
        Color::from_hex(0xf2, 0xf2, 0xf4)
    ),
    (
        patcher_node_tail_text_hover,
        PATCHER_NODE_TAIL_TEXT_HOVER,
        Color::from_hex(0xff, 0xd1, 0x4a)
    ),
    (
        patcher_io_node_bg,
        PATCHER_IO_NODE_BG,
        Color::from_hex(0x18, 0x19, 0x1e)
    ),
    (
        patcher_io_node_border,
        PATCHER_IO_NODE_BORDER,
        Color::from_hex(0x44, 0x45, 0x50)
    ),
    (
        patcher_io_node_text,
        PATCHER_IO_NODE_TEXT,
        Color::from_hex(0x4c, 0xe0, 0x72)
    ),
    (
        patcher_param_node_bg,
        PATCHER_PARAM_NODE_BG,
        Color::from_hex(0x19, 0x19, 0x22)
    ),
    (
        patcher_param_node_border,
        PATCHER_PARAM_NODE_BORDER,
        Color::from_hex(0x3b, 0x69, 0xb1)
    ),
    (
        patcher_param_node_text,
        PATCHER_PARAM_NODE_TEXT,
        Color::from_hex(0x6d, 0xae, 0xff)
    ),
    (
        patcher_macro_node_text,
        PATCHER_MACRO_NODE_TEXT,
        Color::from_hex(0xd2, 0x9e, 0xff)
    ),
    (
        patcher_code_node_bg,
        PATCHER_CODE_NODE_BG,
        Color::from_hex(0x24, 0x16, 0x18)
    ),
    (
        patcher_code_node_border,
        PATCHER_CODE_NODE_BORDER,
        Color::from_hex(0xff, 0x5a, 0x65)
    ),
    (
        patcher_code_node_text,
        PATCHER_CODE_NODE_TEXT,
        Color::from_hex(0xff, 0x8a, 0x92)
    ),
    (
        patcher_node_hover_border,
        PATCHER_NODE_HOVER_BORDER,
        Color::from_hex(0x78, 0x7c, 0x8e)
    ),
    (
        patcher_node_selected_border,
        PATCHER_NODE_SELECTED_BORDER,
        Color::from_hex(0x4a, 0x8d, 0xff)
    ),
    (
        patcher_port_input,
        PATCHER_PORT_INPUT,
        Color::from_hex(0xff, 0xee, 0x00)
    ),
    (
        patcher_port_output,
        PATCHER_PORT_OUTPUT,
        Color::from_hex(0xff, 0x9f, 0x0a)
    ),
    (
        patcher_edit_selection,
        PATCHER_EDIT_SELECTION,
        Color::rgba(0.29, 0.55, 1.0, 0.35)
    ),
    (
        patcher_edit_cursor,
        PATCHER_EDIT_CURSOR,
        Color::from_hex(0xff, 0xff, 0xff)
    ),
    (
        patcher_alignment_guide,
        PATCHER_ALIGNMENT_GUIDE,
        Color::rgba(0.38, 0.62, 1.0, 0.86)
    ),
    (
        patcher_tooltip_bg,
        PATCHER_TOOLTIP_BG,
        Color::from_hex(0x17, 0x18, 0x1b)
    ),
    (
        patcher_tooltip_border,
        PATCHER_TOOLTIP_BORDER,
        Color::from_hex(0x2e, 0x30, 0x36)
    ),
    (
        patcher_tooltip_text,
        PATCHER_TOOLTIP_TEXT,
        Color::from_hex(0xd2, 0xd6, 0xdf)
    ),
    (
        patcher_agentic_card_bg,
        PATCHER_AGENTIC_CARD_BG,
        Color::rgba(0.098, 0.100, 0.114, 0.975)
    ),
    (
        patcher_agentic_card_border,
        PATCHER_AGENTIC_CARD_BORDER,
        Color::rgba(0.132, 0.136, 0.158, 0.975)
    ),
    (
        patcher_agentic_card_border_active,
        PATCHER_AGENTIC_CARD_BORDER_ACTIVE,
        Color::rgba(0.188, 0.194, 0.226, 0.975)
    ),
    (
        patcher_agentic_card_error_bg,
        PATCHER_AGENTIC_CARD_ERROR_BG,
        Color::rgba(0.135, 0.088, 0.092, 0.975)
    ),
    (
        patcher_agentic_box_bg,
        PATCHER_AGENTIC_BOX_BG,
        Color::rgba(0.052, 0.054, 0.064, 1.0)
    ),
    (
        patcher_agentic_box_border,
        PATCHER_AGENTIC_BOX_BORDER,
        Color::rgba(0.205, 0.212, 0.248, 1.0)
    ),
    (
        patcher_agentic_header_text,
        PATCHER_AGENTIC_HEADER_TEXT,
        Color::from_hex(0xa8, 0xac, 0xb8)
    ),
    (
        patcher_agentic_body_text,
        PATCHER_AGENTIC_BODY_TEXT,
        Color::from_hex(0xe0, 0xe0, 0xe0)
    ),
    (
        patcher_agentic_placeholder_text,
        PATCHER_AGENTIC_PLACEHOLDER_TEXT,
        Color::from_hex(0xa8, 0xac, 0xb8)
    ),
    (
        patcher_agentic_chip_bg,
        PATCHER_AGENTIC_CHIP_BG,
        Color::rgba(0.658, 0.675, 0.722, 0.12)
    ),
    (
        patcher_agentic_chip_border,
        PATCHER_AGENTIC_CHIP_BORDER,
        Color::rgba(0.658, 0.675, 0.722, 0.30)
    ),
    (
        patcher_agentic_chip_text,
        PATCHER_AGENTIC_CHIP_TEXT,
        Color::from_hex(0xa8, 0xac, 0xb8)
    ),
    (
        patcher_agentic_send_bg,
        PATCHER_AGENTIC_SEND_BG,
        Color::rgba(0.658, 0.675, 0.722, 0.20)
    ),
    (
        patcher_agentic_send_glyph,
        PATCHER_AGENTIC_SEND_GLYPH,
        Color::from_hex(0xe0, 0xe0, 0xe0)
    ),
    (
        patcher_agentic_spinner,
        PATCHER_AGENTIC_SPINNER,
        Color::from_hex(0xa8, 0xac, 0xb8)
    ),
    (
        patcher_back_button_bg,
        PATCHER_BACK_BUTTON_BG,
        Color::from_hex(0x14, 0x15, 0x1a)
    ),
    (
        patcher_back_button_hover_bg,
        PATCHER_BACK_BUTTON_HOVER_BG,
        Color::from_hex(0x1e, 0x25, 0x36)
    ),
    (
        patcher_back_button_border,
        PATCHER_BACK_BUTTON_BORDER,
        Color::from_hex(0x44, 0x45, 0x50)
    ),
    (
        patcher_back_button_hover_border,
        PATCHER_BACK_BUTTON_HOVER_BORDER,
        Color::from_hex(0x6d, 0xae, 0xff)
    ),
    (
        patcher_back_button_text,
        PATCHER_BACK_BUTTON_TEXT,
        Color::from_hex(0xa8, 0xac, 0xb8)
    ),
    (
        patcher_back_button_hover_text,
        PATCHER_BACK_BUTTON_HOVER_TEXT,
        Color::from_hex(0xd7, 0xe6, 0xff)
    ),
    (
        border_active,
        BORDER_ACTIVE,
        Color::from_hex(0xc8, 0xff, 0x00)
    ),
    (
        border_inactive,
        BORDER_INACTIVE,
        Color::from_hex(0x3a, 0x3a, 0x3a)
    ),
    (list_icon_detail, LIST_ICON_DETAIL, Color::from_hex(0x14, 0x15, 0x18)),
    (list_icon_folder, LIST_ICON_FOLDER, Color::from_hex(0x6b, 0xae, 0xf0)),
    (list_icon_instrument, LIST_ICON_INSTRUMENT, Color::from_hex(0xeb, 0x94, 0x3d)),
    (list_icon_sample, LIST_ICON_SAMPLE, Color::from_hex(0x57, 0xb8, 0x75)),
    (list_icon_kit, LIST_ICON_KIT, Color::from_hex(0xdb, 0x5c, 0x57)),
    (list_icon_audio_fx, LIST_ICON_AUDIO_FX, Color::from_hex(0x3d, 0xa3, 0xbd)),
    (list_icon_midi_fx, LIST_ICON_MIDI_FX, Color::from_hex(0x9e, 0x75, 0xdb)),
    (list_icon_preset, LIST_ICON_PRESET, Color::from_hex(0xe6, 0xb8, 0x47)),
    (list_icon_lfo, LIST_ICON_LFO, Color::from_hex(0xe0, 0x70, 0xa8)),
    (list_icon_misc, LIST_ICON_MISC, Color::from_hex(0x8c, 0x91, 0x9e)),
    (sampler_control_bg, SAMPLER_CONTROL_BG, Color::from_hex(0x17, 0x17, 0x18)),
    (sampler_grid, SAMPLER_GRID, Color::from_hex(0x6c, 0x6c, 0x70)),
    (instrument_control_contrast, INSTRUMENT_CONTROL_CONTRAST, Color::from_hex(0xe8, 0xe8, 0xea)),
    (lego_header_bg, LEGO_HEADER_BG, Color::rgba(0.0, 0.0, 0.0, 0.0)),
    (param_mod_bg, PARAM_MOD_BG, Color::rgba(0.03, 0.20, 0.35, 0.94)),
    (param_mod_border, PARAM_MOD_BORDER, Color::rgba(0.18, 0.48, 0.95, 0.84)),
    (mod_panel_bg, MOD_PANEL_BG, Color::from_hex(0x05, 0x05, 0x05)),
    (modal_bg, MODAL_BG, Color::from_hex(0x16, 0x16, 0x18)),
    (modal_shadow, MODAL_SHADOW, Color::rgba(0.0, 0.0, 0.0, 0.30)),
    (filterbank_heading, FILTERBANK_HEADING, Color::rgba(0.98, 0.78, 0.14, 1.0)),
    (curve_editor_grid, CURVE_EDITOR_GRID, Color::from_hex(0x3a, 0x3a, 0x3a)),
    (curve_editor_bg, CURVE_EDITOR_BG, Color::from_hex(0x17, 0x17, 0x18)),
    (curve_editor_fg, CURVE_EDITOR_FG, Color::from_hex(0x6c, 0x6c, 0x70)),
    (track_name_muted_fg, TRACK_NAME_MUTED_FG, Color::rgba(0.4, 0.4, 0.4, 0.6)),
    (timeline_ruler_bg, TIMELINE_RULER_BG, Color::from_hex(0x14, 0x14, 0x14)),
    (timeline_ruler_fg, TIMELINE_RULER_FG, Color::from_hex(0x50, 0x50, 0x50)),
    (compressor_text, COMPRESSOR_TEXT, Color::from_hex(0x6c, 0x6c, 0x70)),
    (transport_led_dim, TRANSPORT_LED_DIM, Color::from_hex(0x53, 0x53, 0x55)),
    (rack_cell_wash, RACK_CELL_WASH, Color::rgba(0.0, 0.0, 0.0, 0.0)),
    (rack_cell_fg, RACK_CELL_FG, Color::rgba(0.85, 0.85, 0.85, 1.0)),
    (param_adsr_bg, PARAM_ADSR_BG, Color::from_hex(0x17, 0x17, 0x18)),
    (clip_loop_bar, CLIP_LOOP_BAR, Color::from_hex(0xc8, 0x9b, 0x3c)),
    (clip_loop_bar_off, CLIP_LOOP_BAR_OFF, Color::from_hex(0x6a, 0x6a, 0x6e)),
    (clip_flag, CLIP_FLAG, Color::from_hex(0x8c, 0x8c, 0x90)),
    (clip_flag_unlooped, CLIP_FLAG_UNLOOPED, Color::from_hex(0xe0, 0xae, 0x3a)),
    (clip_marker_strip_bg, CLIP_MARKER_STRIP_BG, Color::rgba(0.0, 0.0, 0.0, 0.22)),
    (clip_marker_strip_border, CLIP_MARKER_STRIP_BORDER, Color::rgba(0.0, 0.0, 0.0, 0.55)),
    (clip_beat_shade, CLIP_BEAT_SHADE, Color::rgba(1.0, 1.0, 1.0, 0.035)),
);

/// Slots that follow another slot: a theme map that sets the parent but not
/// the child gets the parent's color in the child too, so a slot split off
/// an existing one leaves every theme that predates it looking the same.
const INHERITED_SLOTS: &[(&str, &str)] = &[
    ("sampler_control_bg", "instrument_control_bg"),
    ("sampler_grid", "dim"),
    ("mod_panel_bg", "black"),
    ("modal_bg", "dropdown_menu_bg"),
    ("filterbank_heading", "filterbank_control_on"),
    ("curve_editor_grid", "border_inactive"),
    ("curve_editor_bg", "instrument_control_bg"),
    ("curve_editor_fg", "dim"),
    ("timeline_ruler_bg", "status_bg"),
    ("timeline_ruler_fg", "fg_muted"),
    ("compressor_text", "dim"),
    ("transport_led_dim", "dimmer"),
    ("rack_cell_fg", "clock_fg"),
    ("param_adsr_bg", "instrument_control_bg"),
];

/// `map`, applied over `base`, with each [`INHERITED_SLOTS`] child the map
/// leaves unset copied from its parent when the map sets the parent and the
/// child still follows it in `base` (same color, or never set). A child the
/// theme gave its own color keeps it through a partial map.
pub fn with_inherited_slots(map: Value, base: &Theme) -> Value {
    let Value::Map(mut entries) = map else {
        return map;
    };
    let key_for = |entries: &HashMap<String, Rc<RefCell<Value>>>, field: &str| {
        entries.keys().find(|key| normalize_name(key) == field).cloned()
    };
    let colors = |theme: &Theme| -> HashMap<String, Color> {
        slot_colors_in(theme)
            .into_iter()
            .map(|(name, color)| (name.replace('-', "_"), color))
            .collect()
    };
    let (current, defaults) = (colors(base), colors(&default_theme()));
    for (child, parent) in INHERITED_SLOTS {
        if key_for(&entries, child).is_some() {
            continue;
        }
        let follows = current.get(*child) == current.get(*parent)
            || current.get(*child) == defaults.get(*child);
        if !follows {
            continue;
        }
        if let Some(parent_key) = key_for(&entries, parent) {
            let value = entries[&parent_key].borrow().clone();
            entries.insert(child.replace('_', "-"), Rc::new(RefCell::new(value)));
        }
    }
    Value::Map(entries)
}

/// Number of `:track-palette-N` slots a theme may set.
pub const TRACK_PALETTE_SLOTS: usize = 8;

/// The theme's track display palette, in slot order, including unset
/// (zero-alpha) entries. Compared by the UI tick to detect a theme switch
/// that changes how track colors display.
pub fn track_palette() -> [Color; TRACK_PALETTE_SLOTS] {
    let t = current();
    [
        t.track_palette_0,
        t.track_palette_1,
        t.track_palette_2,
        t.track_palette_3,
        t.track_palette_4,
        t.track_palette_5,
        t.track_palette_6,
        t.track_palette_7,
    ]
}

/// Number of stock track colors, each with a `:track-color-<name>` slot.
pub const TRACK_COLOR_SLOTS: usize = 12;

/// The `:track-color-<name>` slots, in stock palette order.
pub fn track_colors() -> [Color; TRACK_COLOR_SLOTS] {
    let t = current();
    [
        t.track_color_pink,
        t.track_color_orange,
        t.track_color_yellow,
        t.track_color_green,
        t.track_color_teal,
        t.track_color_sky,
        t.track_color_blue,
        t.track_color_violet,
        t.track_color_magenta,
        t.track_color_red,
        t.track_color_aqua,
        t.track_color_lime,
    ]
}

/// Tint, snap palette and stock color replacements: see [`track_display_key`].
pub type TrackDisplayKey = (Color, [Color; TRACK_PALETTE_SLOTS], [Color; TRACK_COLOR_SLOTS]);

/// Everything that decides how an authored track color displays. A change
/// here means the published track / group colors must be rebuilt.
pub fn track_display_key() -> TrackDisplayKey {
    (TRACK_TINT(), track_palette(), track_colors())
}

/// Same for the p-lock variant / sound palette colors.
pub fn variant_display_key() -> (Color, [Color; TRACK_PALETTE_SLOTS]) {
    (VARIANT_TINT(), track_palette())
}

static ACTIVE_THEME: OnceLock<RwLock<Theme>> = OnceLock::new();

fn active_theme() -> &'static RwLock<Theme> {
    ACTIVE_THEME.get_or_init(|| RwLock::new(default_theme()))
}

use std::sync::atomic::{AtomicU64, Ordering};

/// Monotonically increasing generation counter — bumped on every `set_current`.
static THEME_GENERATION: AtomicU64 = AtomicU64::new(0);

thread_local! {
    /// Per-thread snapshot of the theme, refreshed when the generation changes.
    static CACHED_THEME: std::cell::Cell<(u64, Theme)> = std::cell::Cell::new((0, default_theme()));
}

/// Read the theme, using a thread-local cache to avoid lock contention.
/// The cache is invalidated whenever `set_current` is called.
pub fn current() -> Theme {
    let current_gen = THEME_GENERATION.load(Ordering::Relaxed);
    CACHED_THEME.with(|cell| {
        let (cached_gen, cached_theme) = cell.get();
        if cached_gen == current_gen {
            return cached_theme;
        }
        let theme = *active_theme()
            .read()
            .expect("theme lock should not be poisoned");
        cell.set((current_gen, theme));
        theme
    })
}

pub fn generation() -> u64 {
    THEME_GENERATION.load(Ordering::Relaxed)
}

pub fn set_current(theme: Theme) {
    *active_theme()
        .write()
        .expect("theme lock should not be poisoned") = theme;
    THEME_GENERATION.fetch_add(1, Ordering::Relaxed);
}

/// Theme slots that hold a widget instead of a color: slot field name
/// (underscored) -> defwidget name. Set by a slot value `(:widget "name")`;
/// cleared when the slot is set back to a color. A change is a theme change
/// (it bumps the generation). The maps are interned process-wide by content
/// so `Theme` stays `Copy` and equal maps compare equal; a session applies
/// only a handful of distinct ones, so the registry stays small.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WidgetSlots(usize);

type WidgetSlotMap = std::collections::BTreeMap<String, String>;

static WIDGET_SLOT_MAPS: OnceLock<RwLock<Vec<std::sync::Arc<WidgetSlotMap>>>> = OnceLock::new();

fn widget_slot_maps() -> &'static RwLock<Vec<std::sync::Arc<WidgetSlotMap>>> {
    WIDGET_SLOT_MAPS.get_or_init(|| RwLock::new(vec![std::sync::Arc::new(WidgetSlotMap::new())]))
}

impl WidgetSlots {
    /// No slot holds a widget.
    pub const NONE: WidgetSlots = WidgetSlots(0);

    fn map(self) -> std::sync::Arc<WidgetSlotMap> {
        let maps = widget_slot_maps().read().expect("widget slot lock should not be poisoned");
        maps[self.0].clone()
    }

    fn slots(self) -> WidgetSlotMap {
        (*self.map()).clone()
    }

    fn intern(slots: WidgetSlotMap) -> WidgetSlots {
        if slots.is_empty() {
            return WidgetSlots::NONE;
        }
        let mut maps = widget_slot_maps().write().expect("widget slot lock should not be poisoned");
        if let Some(index) = maps.iter().position(|map| **map == slots) {
            return WidgetSlots(index);
        }
        maps.push(std::sync::Arc::new(slots));
        WidgetSlots(maps.len() - 1)
    }

    /// The defwidget slot `field` (underscored) holds, if any.
    fn get(self, field: &str) -> Option<String> {
        if self == WidgetSlots::NONE {
            return None;
        }
        self.map().get(field).cloned()
    }
}

/// A widget slot value, `(:widget "name")`: the defwidget that paints the slot.
pub fn parse_widget_value(value: &Value) -> Option<String> {
    let Value::List(items) = value else {
        return None;
    };
    let [head, name] = items.as_slice() else {
        return None;
    };
    let is_widget = match &*head.borrow() {
        Value::Keyword(text) | Value::Symbol(text) => {
            normalize_name(text.trim_start_matches(':')) == "widget"
        }
        _ => false,
    };
    if !is_widget {
        return None;
    }
    match &*name.borrow() {
        Value::String(text) | Value::Keyword(text) | Value::Symbol(text) => Some(text.clone()),
        _ => None,
    }
}

thread_local! {
    /// Slots a package paints with a widget (`override-theme-slot`), over the
    /// theme's own: slot field name (underscored) -> defwidget. Per thread,
    /// like the VM whose overrides they mirror, so the agent's headless copy
    /// never repaints the app's.
    static SLOT_WIDGET_OVERRIDES: std::cell::RefCell<WidgetSlotMap> =
        std::cell::RefCell::default();
}

thread_local! {
    /// Built-in faces a package paints with another widget (`restyle-face`):
    /// face name -> defwidget. Per thread, like [`SLOT_WIDGET_OVERRIDES`].
    static FACE_OVERRIDES: std::cell::RefCell<WidgetSlotMap> = std::cell::RefCell::default();
}

/// Replace `cell`'s map with `map`. A change is a theme change: it bumps
/// the generation.
fn replace_widget_map(
    cell: &'static std::thread::LocalKey<std::cell::RefCell<WidgetSlotMap>>,
    map: WidgetSlotMap,
) {
    let changed = cell.with(|cell| {
        if *cell.borrow() == map {
            return false;
        }
        cell.replace(map);
        true
    });
    if changed {
        THEME_GENERATION.fetch_add(1, Ordering::Relaxed);
    }
}

/// Replace this thread's package slot widgets with `slots` (slot name ->
/// defwidget).
pub fn set_slot_widget_overrides(slots: impl IntoIterator<Item = (String, String)>) {
    let slots = slots.into_iter().map(|(slot, widget)| (normalize_name(&slot), widget)).collect();
    replace_widget_map(&SLOT_WIDGET_OVERRIDES, slots);
}

/// Replace this thread's package faces with `faces` (face -> defwidget).
pub fn set_face_overrides(faces: impl IntoIterator<Item = (String, String)>) {
    replace_widget_map(&FACE_OVERRIDES, faces.into_iter().collect());
}

/// The widget a package paints built-in face `face` with, if one does.
pub fn face_override(face: &str) -> Option<String> {
    FACE_OVERRIDES.with(|cell| cell.borrow().get(face).cloned())
}

/// A package's widget for slot `name`, if one holds it.
fn slot_widget_override(name: &str) -> Option<String> {
    // Runs per box: normalize only when a package holds a slot.
    SLOT_WIDGET_OVERRIDES.with(|cell| {
        let slots = cell.borrow();
        if slots.is_empty() {
            None
        } else {
            slots.get(&normalize_name(name)).cloned()
        }
    })
}

/// The widget theme slot `name` (a keyword such as `instrument-group-bg`)
/// is painted with, if it holds one: a package's, else the theme's.
pub fn named_widget(name: &str) -> Option<String> {
    slot_widget_override(name).or_else(|| named_widget_in(&current(), name))
}

/// [`named_widget`] with `theme` in place of the current one, for shader
/// codegen that bakes against an explicit theme.
pub fn slot_widget_in(theme: &Theme, name: &str) -> Option<String> {
    slot_widget_override(name).or_else(|| named_widget_in(theme, name))
}

/// `widget` was just (re)defined. Shaders that inline it for a slot baked
/// its old source, so a widget in use counts as a theme change.
pub fn note_widget_redefined(widget: &str) {
    let in_use = SLOT_WIDGET_OVERRIDES.with(|cell| cell.borrow().values().any(|w| w == widget))
        || {
            let widgets = current().widgets;
            widgets != WidgetSlots::NONE && widgets.map().values().any(|w| w == widget)
        };
    if in_use {
        THEME_GENERATION.fetch_add(1, Ordering::Relaxed);
    }
}

/// [`named_widget`] against an explicit theme.
pub fn named_widget_in(theme: &Theme, name: &str) -> Option<String> {
    let widgets = theme.widgets;
    if widgets == WidgetSlots::NONE {
        return None;
    }
    widgets.get(&normalize_name(name))
}

pub fn parse_color_value(value: &Value) -> Option<Color> {
    match value {
        Value::String(text) | Value::Keyword(text) => parse_color_string(text),
        Value::List(items) => parse_color_list(items).or_else(|| parse_color_func_call(items)),
        _ => None,
    }
}

/// Handle (rgba r g b a) and (rgb r g b) function-call forms as colors.
fn parse_color_func_call(items: &[std::rc::Rc<std::cell::RefCell<Value>>]) -> Option<Color> {
    let head = items.first()?;
    let name = match &*head.borrow() {
        Value::Symbol(s) => s.clone(),
        _ => return None,
    };
    let nums: Vec<f32> = items[1..]
        .iter()
        .map(|item| match &*item.borrow() {
            Value::Number(n) => Some(*n as f32),
            _ => None,
        })
        .collect::<Option<Vec<_>>>()?;
    match (name.as_str(), nums.as_slice()) {
        ("rgba", [r, g, b, a]) => Some(Color::rgba(*r, *g, *b, *a)),
        ("rgb", [r, g, b]) => Some(Color::rgb(*r, *g, *b)),
        _ => None,
    }
}

fn parse_color_string(text: &str) -> Option<Color> {
    if let Some(hex) = text.strip_prefix('#') {
        return parse_hex_color(hex);
    }
    named_color(text)
}

fn parse_color_list(items: &[std::rc::Rc<std::cell::RefCell<Value>>]) -> Option<Color> {
    let components = items
        .iter()
        .map(|item| match &*item.borrow() {
            Value::Number(n) => Some(*n as f32),
            _ => None,
        })
        .collect::<Option<Vec<_>>>()?;

    match components.as_slice() {
        [r, g, b] => Some(Color::rgb(*r, *g, *b)),
        [r, g, b, a] => Some(Color::rgba(*r, *g, *b, *a)),
        _ => None,
    }
}

fn parse_hex_color(hex: &str) -> Option<Color> {
    match hex.len() {
        6 => {
            let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
            let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
            let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
            Some(Color::from_rgb_u8(r, g, b))
        }
        8 => {
            let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
            let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
            let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
            let a = u8::from_str_radix(&hex[6..8], 16).ok()?;
            Some(Color::rgba(
                r as f32 / 255.0,
                g as f32 / 255.0,
                b as f32 / 255.0,
                a as f32 / 255.0,
            ))
        }
        _ => None,
    }
}

/// `#rrggbb`, with an `aa` suffix when the color is not opaque.
pub fn color_hex(color: Color) -> String {
    format!(
        "#{:02x}{:02x}{:02x}{}",
        to_u8(color.r),
        to_u8(color.g),
        to_u8(color.b),
        alpha_suffix(color.a)
    )
}

fn color_to_value(color: Color) -> Value {
    Value::String(color_hex(color))
}

fn alpha_suffix(alpha: f32) -> String {
    if (alpha - 1.0).abs() < f32::EPSILON {
        String::new()
    } else {
        format!("{:02x}", to_u8(alpha))
    }
}

fn to_u8(component: f32) -> u8 {
    (component.clamp(0.0, 1.0) * 255.0).round() as u8
}

fn normalize_name(name: &str) -> String {
    name.trim()
        .to_ascii_lowercase()
        .replace('-', "_")
        .replace(' ', "_")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// THEME as Lisp holds it: every slot under its hyphenated keyword. The
    /// host folds it after every Lisp invoke, so every slot must land
    /// through the normalized index, not only the exact-key hit.
    #[test]
    fn a_hyphen_keyed_theme_sets_every_slot() {
        let slots = slot_colors_in(&default_theme());
        let color = |i: usize| {
            let r = (i % 251) as f64 / 251.0;
            Value::List(
                [r, 0.5, 0.25, 1.0]
                    .into_iter()
                    .map(|n| Rc::new(RefCell::new(Value::Number(n))))
                    .collect(),
            )
        };
        let mut map: HashMap<String, Rc<RefCell<Value>>> = (slots.iter().enumerate())
            .map(|(i, (name, _))| (name.clone(), Rc::new(RefCell::new(color(i)))))
            .collect();
        map.insert("Not A Slot".to_string(), Rc::new(RefCell::new(color(0))));
        let value = Value::Map(map);
        let mut theme = default_theme();
        apply_value_to(&mut theme, &value);
        for (i, (name, applied)) in slot_colors_in(&theme).into_iter().enumerate() {
            let r = (i % 251) as f32 / 251.0;
            assert!((applied.r - r).abs() < 1e-3, "{name} not applied: {applied:?}");
        }
    }

    #[test]
    fn split_off_slots_follow_their_parent_unless_set() {
        let color = |r: f64| {
            Value::List(
                [r, 0.0, 0.0, 1.0]
                    .into_iter()
                    .map(|n| Rc::new(RefCell::new(Value::Number(n))))
                    .collect(),
            )
        };
        let map = Value::Map(HashMap::from([
            ("instrument-control-bg".to_string(), Rc::new(RefCell::new(color(0.25)))),
            ("dropdown-menu-bg".to_string(), Rc::new(RefCell::new(color(0.5)))),
            ("modal-bg".to_string(), Rc::new(RefCell::new(color(0.75)))),
        ]));
        let mut theme = default_theme();
        apply_value_to(&mut theme, &with_inherited_slots(map, &default_theme()));
        assert_eq!(theme.sampler_control_bg, Color::rgba(0.25, 0.0, 0.0, 1.0));
        assert_eq!(theme.modal_bg, Color::rgba(0.75, 0.0, 0.0, 1.0));
        assert_eq!(theme.mod_panel_bg, default_theme().mod_panel_bg, "parent unset");

        // A later partial map that sets only the parent moves the children
        // that follow it and leaves the one the theme set on its own.
        let partial = Value::Map(HashMap::from([(
            "instrument-control-bg".to_string(),
            Rc::new(RefCell::new(color(0.5))),
        )]));
        let base = theme.clone();
        apply_value_to(&mut theme, &with_inherited_slots(partial, &base));
        assert_eq!(theme.sampler_control_bg, Color::rgba(0.5, 0.0, 0.0, 1.0), "followed");
        let own = Value::Map(HashMap::from([
            ("curve-editor-bg".to_string(), Rc::new(RefCell::new(color(0.125)))),
        ]));
        let base = theme.clone();
        apply_value_to(&mut theme, &with_inherited_slots(own, &base));
        let partial = Value::Map(HashMap::from([(
            "instrument-control-bg".to_string(),
            Rc::new(RefCell::new(color(1.0))),
        )]));
        let base = theme.clone();
        apply_value_to(&mut theme, &with_inherited_slots(partial, &base));
        assert_eq!(theme.curve_editor_bg, Color::rgba(0.125, 0.0, 0.0, 1.0), "own color kept");
        assert_eq!(theme.sampler_control_bg, Color::rgba(1.0, 0.0, 0.0, 1.0));
    }

    #[test]
    fn patcher_theme_slots_are_named_colors() {
        assert_eq!(named_color("patcher-bg"), Some(PATCHER_BG()));
        assert_eq!(named_color("patcher_node_text"), Some(PATCHER_NODE_TEXT()));
        assert_eq!(
            named_color("patcher back button hover border"),
            Some(PATCHER_BACK_BUTTON_HOVER_BORDER())
        );
    }

    /// A theme slot has to be added in two places — the `Theme` struct and the
    /// `theme_slots!` list — and missing either makes a `themes.lisp` override
    /// fail *silently* rather than loudly. This drives the whole override path
    /// for the agentic bubble slots so that cannot happen unnoticed.
    #[test]
    fn agentic_bubble_slots_round_trip_through_a_theme_override() {
        let restore = current();
        let names = [
            "patcher-agentic-card-bg",
            "patcher-agentic-card-border",
            "patcher-agentic-card-border-active",
            "patcher-agentic-card-error-bg",
            "patcher-agentic-box-bg",
            "patcher-agentic-box-border",
            "patcher-agentic-header-text",
            "patcher-agentic-body-text",
            "patcher-agentic-placeholder-text",
            "patcher-agentic-chip-bg",
            "patcher-agentic-chip-border",
            "patcher-agentic-chip-text",
            "patcher-agentic-send-bg",
            "patcher-agentic-send-glyph",
            "patcher-agentic-spinner",
            "transport-led-bg",
            "transport-controls-bg",
        ];
        for name in names {
            assert!(
                named_color(name).is_some(),
                "{name} is not a named colour — it is missing from theme_slots!"
            );
        }

        // The kebab-case keys a theme file actually writes.
        let overrides = Value::Map(
            names
                .iter()
                .map(|name| {
                    (
                        (*name).to_string(),
                        std::rc::Rc::new(std::cell::RefCell::new(Value::List(vec![
                            std::rc::Rc::new(std::cell::RefCell::new(Value::Number(0.25))),
                            std::rc::Rc::new(std::cell::RefCell::new(Value::Number(0.5))),
                            std::rc::Rc::new(std::cell::RefCell::new(Value::Number(0.75))),
                        ]))),
                    )
                })
                .collect(),
        );
        sync_from_value(&overrides);
        for name in names {
            let color = named_color(name).expect("slot");
            assert!(
                (color.r - 0.25).abs() < 1e-4
                    && (color.g - 0.5).abs() < 1e-4
                    && (color.b - 0.75).abs() < 1e-4,
                "{name} did not take the override, got {color:?}"
            );
        }
        set_current(restore);
    }

    #[test]
    fn sequencer_step_surface_slots_are_named_colors() {
        assert_eq!(
            named_color("sequencer-step-border"),
            Some(SEQUENCER_STEP_BORDER())
        );
        assert_eq!(
            named_color("sequencer-step-selected-border"),
            Some(SEQUENCER_STEP_SELECTED_BORDER())
        );
        assert_eq!(
            named_color("sequencer step off fill"),
            Some(SEQUENCER_STEP_OFF_FILL())
        );
        assert_eq!(
            named_color("sequencer_step_off_fill_alt"),
            Some(SEQUENCER_STEP_OFF_FILL_ALT())
        );
    }

    #[test]
    fn dimmer_is_a_named_theme_color() {
        let restore = current();
        let override_value = Value::Map(std::collections::HashMap::from([(
            "dimmer".to_string(),
            std::rc::Rc::new(std::cell::RefCell::new(Value::List(vec![
                std::rc::Rc::new(std::cell::RefCell::new(Value::Number(0.25))),
                std::rc::Rc::new(std::cell::RefCell::new(Value::Number(0.5))),
                std::rc::Rc::new(std::cell::RefCell::new(Value::Number(0.75))),
            ]))),
        )]));

        sync_from_value(&override_value);
        assert_eq!(
            named_color("dimmer"),
            Some(Color::rgba(0.25, 0.5, 0.75, 1.0))
        );
        assert_eq!(named_color("dimmer"), Some(DIMMER()));
        set_current(restore);
    }

    #[test]
    fn a_theme_slot_can_hold_a_widget() {
        let cell = |value: Value| std::rc::Rc::new(std::cell::RefCell::new(value));
        let slot = |value: Value| {
            Value::Map(std::collections::HashMap::from([(
                "instrument-group-bg".to_string(),
                cell(value),
            )]))
        };
        let widget_value = Value::List(vec![
            cell(Value::Keyword("widget".to_string())),
            cell(Value::String("daw-pill".to_string())),
        ]);
        assert_eq!(parse_widget_value(&widget_value), Some("daw-pill".to_string()));
        // Not a color, so the color path leaves the slot alone.
        assert_eq!(parse_color_value(&widget_value), None);

        let restore = current();
        let color_before = named_color("instrument-group-bg");
        let generation_before = generation();
        sync_from_value(&slot(widget_value));
        assert_eq!(named_widget("instrument-group-bg"), Some("daw-pill".to_string()));
        assert_eq!(named_widget("instrument_group_bg"), Some("daw-pill".to_string()));
        // Other threads see the widget slot too: it is part of the theme.
        assert_eq!(
            std::thread::spawn(|| named_widget("instrument-group-bg")).join().unwrap(),
            Some("daw-pill".to_string())
        );
        // A snapshot taken before restores the slot to a color.
        let with_widget = current();
        set_current(restore);
        assert_eq!(named_widget("instrument-group-bg"), None);
        set_current(with_widget);
        // The color field keeps its last value for code reading it as a color.
        assert_eq!(named_color("instrument-group-bg"), color_before);
        assert!(generation() > generation_before, "a widget slot change redraws");

        // Setting the slot back to a color clears the widget.
        sync_from_value(&slot(Value::List(vec![
            cell(Value::Number(0.1)),
            cell(Value::Number(0.2)),
            cell(Value::Number(0.3)),
        ])));
        assert_eq!(named_widget("instrument-group-bg"), None);
        assert_eq!(
            named_color("instrument-group-bg"),
            Some(Color::rgba(0.1, 0.2, 0.3, 1.0))
        );
        set_current(restore);
    }

    #[test]
    fn transparent_is_a_named_color() {
        assert_eq!(
            named_color("transparent"),
            Some(Color::rgba(0.0, 0.0, 0.0, 0.0))
        );
        assert_eq!(
            parse_color_value(&Value::Keyword("none".to_string())),
            Some(Color::rgba(0.0, 0.0, 0.0, 0.0))
        );
    }
}
