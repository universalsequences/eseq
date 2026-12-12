//! Live custom UI reading and authoring (`read_ui` / `edit_ui`) for the open
//! instrument or audio effect editor session.
//!
//! `edit_ui` stages an unsaved `ui.lisp` on the active edit session, installs
//! it into [`crate::custom_ui`]'s session override, hot-reloads the panel
//! definitions transactionally, runs a reactive cycle + `*fx*` layout pass to
//! catch runtime widget errors immediately, and rolls back cleanly on any
//! compile or render failure. Nothing touches disk until the user clicks Save.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

use eseqlisp::live_audio::ProbeView;
use eseqlisp::parser::{ASTParser, Expression, Parser};
use serde_json::{json, Value as Json};
use sequencer::agent::ui_validate::check_ui_structure_with_params;
use sequencer::agent::verify::ArtifactKind;
use sequencer::effects::{EffectDescriptor, ParamKind};
use sequencer::lisp_host::{self, DGenProbe, ProbeInstance};

use crate::custom_ui::{
    reload_audio_fx_panels, reload_audio_fx_panels_checked, reload_instrument_panels,
    reload_instrument_panels_checked, set_session_audio_fx_ui, set_session_instrument_ui,
    SessionUiOverride,
};
use crate::edit_sessions::{
    EffectEditMode, EffectEditTarget, EditorSurface, InstrumentEditMode,
};
use crate::live_audio_analyzer::probes::{resolve_probe_instance, PatcherProbeTarget};
use crate::presented::present_editor_saved;
use crate::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ActiveUiKind {
    Instrument,
    Effect,
}

impl ActiveUiKind {
    fn artifact_kind(self) -> ArtifactKind {
        match self {
            Self::Instrument => ArtifactKind::Instrument,
            Self::Effect => ArtifactKind::Effect,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Instrument => "instrument",
            Self::Effect => "effect",
        }
    }

    fn root_form(self) -> &'static str {
        match self {
            Self::Instrument => "defsynth-ui",
            Self::Effect => "defeffect-ui",
        }
    }
}

struct SessionUiSnapshot {
    kind: ActiveUiKind,
    name: String,
    is_draft: bool,
    surface: &'static str,
    save_ui_path: PathBuf,
    fallback_ui_path: PathBuf,
    staged_ui_source: Option<String>,
    last_valid_source: String,
    descriptor: Option<EffectDescriptor>,
    probes: Vec<DGenProbe>,
}

fn read_disk_ui(save_ui_path: &Path, fallback_ui_path: &Path) -> Option<(PathBuf, String)> {
    if let Ok(src) = std::fs::read_to_string(save_ui_path) {
        return Some((save_ui_path.to_path_buf(), src));
    }
    if fallback_ui_path != save_ui_path {
        if let Ok(src) = std::fs::read_to_string(fallback_ui_path) {
            return Some((fallback_ui_path.to_path_buf(), src));
        }
    }
    None
}

fn live_probes_for_session(
    app: &app::App,
    instance: Option<ProbeInstance>,
    manifest_probes: Option<&[DGenProbe]>,
    fallback_dsp_source: &str,
) -> Vec<DGenProbe> {
    if let Some(probes) = manifest_probes {
        let named: Vec<DGenProbe> = probes
            .iter()
            .filter(|probe| !probe.id.trim().is_empty())
            .cloned()
            .collect();
        if !named.is_empty() {
            return named;
        }
    }
    if let Some(instance) = instance {
        let infos: Vec<DGenProbe> = lisp_host::probe_infos(instance)
            .into_iter()
            .filter(|probe| !probe.id.trim().is_empty())
            .collect();
        if !infos.is_empty() {
            return infos;
        }
    }
    // Fall back to static AST extraction when no live probe registry entry is
    // populated (e.g. unit tests or before first compile sync).
    let _ = app;
    extract_probes_from_dsp_source(fallback_dsp_source)
}

fn surface_label(surface: EditorSurface) -> &'static str {
    match surface {
        EditorSurface::Patch => "patch",
        EditorSurface::Code => "code",
    }
}

fn active_session_snapshot(app: &app::App, ctx: &LoopCtx<'_>) -> Result<SessionUiSnapshot, String> {
    if let Some(session) = ctx.sessions.instrument_edit_session.as_ref() {
        let is_draft = matches!(session.mode, InstrumentEditMode::CreateDraft { .. });
        let engine = app.editor.engine_registry.get(session.engine_id);
        let descriptor = app
            .editor
            .engine_registry
            .get_instrument_descriptor(session.engine_id)
            .or_else(|| app.graph.instrument_descriptors.get(session.track))
            .cloned();
        let instance = resolve_probe_instance(
            app,
            &PatcherProbeTarget::Instrument { track: session.track },
        )
        .or(Some(ProbeInstance::Instrument { engine_id: session.engine_id }));
        let probes = live_probes_for_session(
            app,
            instance,
            engine.map(|e| e.manifest.probes.as_slice()),
            &session.last_valid_source,
        );
        return Ok(SessionUiSnapshot {
            kind: ActiveUiKind::Instrument,
            name: session.name.clone(),
            is_draft,
            surface: surface_label(session.surface),
            save_ui_path: session.save_target().with_file_name("ui.lisp"),
            fallback_ui_path: session.path.with_file_name("ui.lisp"),
            staged_ui_source: session.staged_ui_source.clone(),
            last_valid_source: session.last_valid_source.clone(),
            descriptor,
            probes,
        });
    }
    if let Some(session) = ctx.sessions.effect_edit_session.as_ref() {
        let is_draft = matches!(session.mode, EffectEditMode::CreateDraft { .. });
        let descriptor = match session.target {
            EffectEditTarget::Track { track, slot } => app
                .graph
                .effect_descriptors
                .get(track)
                .and_then(|slots| slots.get(slot))
                .cloned(),
            EffectEditTarget::Bus { bus, slot } => app
                .buses
                .get(bus)
                .and_then(|channel| channel.effect_descriptors.get(slot))
                .cloned(),
        };
        let instance = resolve_probe_instance(
            app,
            &PatcherProbeTarget::Effect(session.target.clone()),
        );
        let probes = live_probes_for_session(app, instance, None, &session.last_valid_source);
        return Ok(SessionUiSnapshot {
            kind: ActiveUiKind::Effect,
            name: session.name.clone(),
            is_draft,
            surface: surface_label(session.surface),
            save_ui_path: session.save_target().with_file_name("ui.lisp"),
            fallback_ui_path: session.path.with_file_name("ui.lisp"),
            staged_ui_source: session.staged_ui_source.clone(),
            last_valid_source: session.last_valid_source.clone(),
            descriptor,
            probes,
        });
    }
    Err(
        "No instrument or audio effect editor session is open. Open an instrument or audio effect in the Patch or Code editor first."
            .to_string(),
    )
}

fn probe_view_name(view: ProbeView) -> &'static str {
    match view {
        ProbeView::Number => "number",
        ProbeView::Meter => "meter",
        ProbeView::Scope => "scope",
        ProbeView::Spectrogram => "spectrogram",
        ProbeView::Bars => "bars",
    }
}

fn param_json(descriptor: &EffectDescriptor) -> Vec<Json> {
    descriptor
        .params
        .iter()
        .filter(|param| !param.name.starts_with("__"))
        .map(|param| {
            let mut obj = serde_json::Map::new();
            obj.insert("name".into(), json!(param.name));
            obj.insert("min".into(), json!(param.min));
            obj.insert("max".into(), json!(param.max));
            obj.insert("default".into(), json!(param.default));
            match &param.kind {
                ParamKind::Continuous { unit } => {
                    obj.insert("kind".into(), json!("continuous"));
                    if let Some(unit) = unit {
                        obj.insert("unit".into(), json!(unit));
                    }
                }
                ParamKind::Boolean => {
                    obj.insert("kind".into(), json!("boolean"));
                }
                ParamKind::Enum { labels } => {
                    obj.insert("kind".into(), json!("enum"));
                    obj.insert("options".into(), json!(labels));
                }
            }
            if let Some(meta) = param.ui_metadata.as_ref() {
                if let Some(group) = meta.group.as_ref() {
                    obj.insert("group".into(), json!(group));
                }
                if let Some(env) = meta.env.as_ref() {
                    obj.insert("env".into(), json!(env));
                }
                if let Some(role) = meta.role.as_ref() {
                    obj.insert("role".into(), json!(role));
                }
            }
            Json::Object(obj)
        })
        .collect()
}

pub(super) fn read_ui(app: &app::App, ctx: &LoopCtx<'_>) -> Result<String, String> {
    let snap = active_session_snapshot(app, ctx)?;
    let disk_ui = read_disk_ui(&snap.save_ui_path, &snap.fallback_ui_path);
    let (ui_status, ui_source) = if let Some(staged) = snap.staged_ui_source.as_ref() {
        ("staged_unsaved", Some(staged.as_str()))
    } else if let Some((_, src)) = disk_ui.as_ref() {
        ("saved_on_disk", Some(src.as_str()))
    } else {
        ("auto_generated", None)
    };
    let params = snap
        .descriptor
        .as_ref()
        .map(param_json)
        .unwrap_or_default();
    let probes: Vec<Json> = snap
        .probes
        .iter()
        .map(|probe| {
            json!({
                "id": probe.id,
                "view": probe_view_name(probe.view),
                "occurrence": probe.occurrence,
            })
        })
        .collect();
    let probe_hint = if probes.is_empty() {
        "No `(probe ... @id \"...\")` taps exist in the DSP yet. To add live meters, scopes, or spectrograms to the UI, first add `(probe signal @id \"name\" @view scope|number|spectrogram)` via `edit_patch` or `edit_dsp`."
    } else {
        "Bind `probe-view` to `(let ((src (eseq.effects.custom-ui-runtime/custom-ui-current-source))) ...)` with `:source src :probe \"<id>\"`."
    };
    let result = json!({
        "kind": snap.kind.as_str(),
        "name": snap.name,
        "display_name": display_instrument_name(&snap.name),
        "is_draft": snap.is_draft,
        "surface": snap.surface,
        "root_form": snap.kind.root_form(),
        "ui_status": ui_status,
        "ui_path": snap.save_ui_path.display().to_string(),
        "ui_source": ui_source,
        "params": params,
        "probes": probes,
        "probe_hint": probe_hint,
    });
    serde_json::to_string_pretty(&result)
        .map_err(|error| format!("failed to serialize UI state: {error}"))
}

pub(super) fn edit_ui(
    app: &app::App,
    editor: &mut Editor,
    ctx: &mut LoopCtx<'_>,
    ui_source: Option<&str>,
    revert: bool,
) -> Result<String, String> {
    let snap = active_session_snapshot(app, ctx)?;
    if revert {
        return revert_staged_ui(&snap, editor, ctx);
    }
    let ui_source = ui_source
        .map(str::trim)
        .filter(|src| !src.is_empty())
        .ok_or_else(|| "`ui_source` is required unless `revert` is true".to_string())?;

    let valid_param_names = collect_valid_param_names(&snap);
    validate_ui_source_for_session(
        ui_source,
        snap.kind.artifact_kind(),
        &valid_param_names,
        &snap.probes,
    )?;

    let override_entry = SessionUiOverride {
        name: snap.name.clone(),
        path: snap.save_ui_path.display().to_string(),
        source: ui_source.to_string(),
        is_draft: snap.is_draft,
    };

    // Transactional hot-reload + live render check: any compile error or
    // reactive widget runtime error rolls back to the previous UI state.
    let _ = editor.runtime_mut().take_reactive_errors();
    let prev_override = match snap.kind {
        ActiveUiKind::Instrument => set_session_instrument_ui(Some(override_entry)),
        ActiveUiKind::Effect => set_session_audio_fx_ui(Some(override_entry)),
    };

    let reload_result = match snap.kind {
        ActiveUiKind::Instrument => reload_instrument_panels_checked(editor),
        ActiveUiKind::Effect => reload_audio_fx_panels_checked(editor),
    };
    if let Err(diag) = reload_result {
        rollback_session_ui(snap.kind, prev_override, editor);
        return Err(format!("Custom UI failed to compile/load:\n{diag}"));
    }

    editor.runtime_mut().run_reactive_cycle();
    editor.refresh_runtime_side_effects();
    editor.refresh_visible_layouts_for_buffer_named("*fx*");
    let reactive_errors = editor.runtime_mut().take_reactive_errors();
    if !reactive_errors.is_empty() {
        rollback_session_ui(snap.kind, prev_override, editor);
        return Err(format!(
            "Custom UI raised runtime error(s) while rendering:\n{}",
            reactive_errors.join("\n")
        ));
    }

    // Commit staged UI to the active edit session and mark toolbar dirty.
    match snap.kind {
        ActiveUiKind::Instrument => {
            if let Some(session) = ctx.sessions.instrument_edit_session.as_mut() {
                session.staged_ui_source = Some(ui_source.to_string());
                let title = if matches!(session.mode, InstrumentEditMode::CreateDraft { .. }) {
                    String::new()
                } else {
                    display_instrument_name(&session.name)
                };
                let release = editor_release_of(&session.name);
                let dirty = session.is_dirty();
                present_editor_saved(editor.runtime_mut(), &title, release, dirty);
            }
        }
        ActiveUiKind::Effect => {
            if let Some(session) = ctx.sessions.effect_edit_session.as_mut() {
                session.staged_ui_source = Some(ui_source.to_string());
                let title = if matches!(session.mode, EffectEditMode::CreateDraft { .. }) {
                    String::new()
                } else {
                    display_instrument_name(&session.name)
                };
                let dirty = session.is_dirty();
                present_editor_saved(editor.runtime_mut(), &title, 0, dirty);
            }
            ctx.shared.fx_epoch.fetch_add(1, Ordering::Relaxed);
        }
    }
    editor.runtime_mut().run_reactive_cycle();
    editor.refresh_runtime_side_effects();
    editor.refresh_visible_layouts_for_buffer_named("*fx*");
    ctx.shared.ui_epoch.fetch_add(1, Ordering::Relaxed);
    editor.mark_needs_redraw();

    Ok(format!(
        "Custom {} UI is live in `*fx*` (unsaved — click Save to write `ui.lisp` alongside `dsp.lisp`, or Cancel / `edit_ui(revert: true)` to discard). Call `look` with buffer `\"*fx*\"` to inspect the rendered panel.",
        snap.kind.as_str()
    ))
}

fn revert_staged_ui(
    snap: &SessionUiSnapshot,
    editor: &mut Editor,
    ctx: &mut LoopCtx<'_>,
) -> Result<String, String> {
    let had_staged = match snap.kind {
        ActiveUiKind::Instrument => {
            let had = ctx
                .sessions
                .instrument_edit_session
                .as_mut()
                .and_then(|session| session.staged_ui_source.take())
                .is_some();
            let had_override = set_session_instrument_ui(None).is_some();
            if had || had_override {
                reload_instrument_panels(editor);
            }
            if let Some(session) = ctx.sessions.instrument_edit_session.as_ref() {
                let title = if matches!(session.mode, InstrumentEditMode::CreateDraft { .. }) {
                    String::new()
                } else {
                    display_instrument_name(&session.name)
                };
                present_editor_saved(
                    editor.runtime_mut(),
                    &title,
                    editor_release_of(&session.name),
                    session.is_dirty(),
                );
            }
            had || had_override
        }
        ActiveUiKind::Effect => {
            let had = ctx
                .sessions
                .effect_edit_session
                .as_mut()
                .and_then(|session| session.staged_ui_source.take())
                .is_some();
            let had_override = set_session_audio_fx_ui(None).is_some();
            if had || had_override {
                reload_audio_fx_panels(editor);
            }
            if let Some(session) = ctx.sessions.effect_edit_session.as_ref() {
                let title = if matches!(session.mode, EffectEditMode::CreateDraft { .. }) {
                    String::new()
                } else {
                    display_instrument_name(&session.name)
                };
                present_editor_saved(editor.runtime_mut(), &title, 0, session.is_dirty());
            }
            ctx.shared.fx_epoch.fetch_add(1, Ordering::Relaxed);
            had || had_override
        }
    };
    editor.runtime_mut().run_reactive_cycle();
    editor.refresh_runtime_side_effects();
    editor.refresh_visible_layouts_for_buffer_named("*fx*");
    ctx.shared.ui_epoch.fetch_add(1, Ordering::Relaxed);
    editor.mark_needs_redraw();

    if !had_staged {
        return Ok("No unsaved custom UI changes were staged.".to_string());
    }
    let has_disk_ui = read_disk_ui(&snap.save_ui_path, &snap.fallback_ui_path).is_some();
    Ok(if has_disk_ui {
        "Reverted staged custom UI changes; restored saved `ui.lisp` in `*fx*`.".to_string()
    } else {
        "Reverted staged custom UI changes; restored auto-generated panel in `*fx*`.".to_string()
    })
}

fn rollback_session_ui(
    kind: ActiveUiKind,
    prev_override: Option<SessionUiOverride>,
    editor: &mut Editor,
) {
    match kind {
        ActiveUiKind::Instrument => {
            set_session_instrument_ui(prev_override);
            reload_instrument_panels(editor);
        }
        ActiveUiKind::Effect => {
            set_session_audio_fx_ui(prev_override);
            reload_audio_fx_panels(editor);
        }
    }
    editor.runtime_mut().run_reactive_cycle();
    editor.refresh_runtime_side_effects();
    editor.refresh_visible_layouts_for_buffer_named("*fx*");
    let _ = editor.runtime_mut().take_reactive_errors();
}

fn collect_valid_param_names(snap: &SessionUiSnapshot) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    if let Some(desc) = snap.descriptor.as_ref() {
        for param in &desc.params {
            if !param.name.starts_with("__") {
                names.insert(param.name.clone());
            }
        }
    }
    names
}

pub(crate) fn validate_ui_source_for_session(
    ui_source: &str,
    kind: ArtifactKind,
    valid_params: &BTreeSet<String>,
    live_probes: &[DGenProbe],
) -> Result<(), String> {
    let tokens = Parser::new(ui_source.to_string())
        .parse()
        .map_err(|error| format!("ui.lisp parse error: {error:?}"))?;
    let exprs = ASTParser::new(tokens)
        .parse()
        .map_err(|error| format!("ui.lisp AST error: {error:?}"))?;

    let removed = eseqlisp::compiler::removed_form_uses(&exprs);
    if !removed.is_empty() {
        return Err(format!(
            "ui.lisp uses removed form(s): {}",
            removed.join(", ")
        ));
    }

    check_ui_structure_with_params(
        ui_source,
        valid_params.iter().map(String::as_str),
        kind,
    )?;

    validate_probe_views(&exprs, live_probes)?;
    Ok(())
}

#[derive(Debug, Default)]
struct ProbeViewRef {
    probe: Option<String>,
    overlay_probe: Option<String>,
    view: Option<String>,
    timebase: Option<String>,
}

fn collect_probe_view_refs(expr: &Expression, out: &mut Vec<ProbeViewRef>) {
    let Expression::List(items) = expr else {
        return;
    };
    if matches!(items.first(), Some(Expression::Symbol(head)) if head == "probe-view") {
        let mut usage = ProbeViewRef::default();
        let mut idx = 1;
        while idx + 1 < items.len() {
            if let Expression::Keyword(key) = &items[idx] {
                match (key.as_str(), &items[idx + 1]) {
                    ("probe", Expression::String(id)) => usage.probe = Some(id.clone()),
                    ("overlay-probe", Expression::String(id)) => {
                        usage.overlay_probe = Some(id.clone());
                    }
                    ("view", Expression::Keyword(v)) => usage.view = Some(v.clone()),
                    ("view", Expression::String(v)) => usage.view = Some(v.clone()),
                    ("timebase", Expression::Keyword(tb)) => usage.timebase = Some(tb.clone()),
                    ("timebase", Expression::String(tb)) => usage.timebase = Some(tb.clone()),
                    _ => {}
                }
                idx += 2;
            } else {
                idx += 1;
            }
        }
        if usage.probe.is_some() || usage.overlay_probe.is_some() {
            out.push(usage);
        }
    }
    for item in items {
        collect_probe_view_refs(item, out);
    }
}

fn validate_probe_views(exprs: &[Expression], live_probes: &[DGenProbe]) -> Result<(), String> {
    let mut refs = Vec::new();
    for expr in exprs {
        collect_probe_view_refs(expr, &mut refs);
    }
    if refs.is_empty() {
        return Ok(());
    }

    let mut by_id: BTreeMap<&str, Vec<ProbeView>> = BTreeMap::new();
    for probe in live_probes {
        if !probe.id.is_empty() {
            by_id.entry(probe.id.as_str()).or_default().push(probe.view);
        }
    }

    let mut errors = Vec::new();
    for usage in refs {
        let view = usage.view.as_deref().unwrap_or("number");
        let is_scroll = matches!(usage.timebase.as_deref(), Some("scroll"));
        for id in usage.probe.iter().chain(usage.overlay_probe.iter()) {
            let Some(views) = by_id.get(id.as_str()) else {
                let available = if by_id.is_empty() {
                    "none — add `(probe signal @id \"...\" @view scope|number|spectrogram)` to the DSP via `edit_patch` or `edit_dsp` first".to_string()
                } else {
                    format!(
                        "available DSP probes: {}",
                        by_id
                            .iter()
                            .map(|(k, vs)| format!("\"{k}\" (@view {})", probe_view_name(vs[0])))
                            .collect::<Vec<_>>()
                            .join(", ")
                    )
                };
                errors.push(format!(
                    "`probe-view` references unknown probe `\"{id}\"` ({available})"
                ));
                continue;
            };
            if view == "spectrogram" && !views.contains(&ProbeView::Spectrogram) {
                errors.push(format!(
                    "`probe-view` uses `:view :spectrogram` for probe `\"{id}\"`, which requires `(probe signal @id \"{id}\" @view spectrogram)` in the DSP"
                ));
            } else if view == "scope" && !is_scroll && !views.contains(&ProbeView::Scope) {
                errors.push(format!(
                    "`probe-view` uses `:view :scope` (fast audio-rate timebase) for probe `\"{id}\"`, which requires `(probe signal @id \"{id}\" @view scope)` in the DSP — or pass `:timebase :scroll` for slow/control/envelope/GR traces"
                ));
            }
        }
    }

    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join("\n"))
    }
}

/// Static fallback for extracting `(probe expr @id "..." [@view ...])` from
/// DGenLisp source when no compiled probe registry entry is available.
pub(crate) fn extract_probes_from_dsp_source(source: &str) -> Vec<DGenProbe> {
    let Ok(tokens) = Parser::new(source.to_string()).parse() else {
        return Vec::new();
    };
    let Ok(exprs) = ASTParser::new(tokens).parse() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut counts: BTreeMap<String, u32> = BTreeMap::new();
    fn walk(expr: &Expression, out: &mut Vec<DGenProbe>, counts: &mut BTreeMap<String, u32>) {
        let Expression::List(items) = expr else {
            return;
        };
        if matches!(items.first(), Some(Expression::Symbol(head)) if head == "probe") {
            let mut id = None;
            let mut view = ProbeView::Number;
            let mut idx = 1;
            while idx + 1 < items.len() {
                if let Expression::Symbol(attr) = &items[idx] {
                    if attr == "@id" {
                        if let Expression::String(value) = &items[idx + 1] {
                            id = Some(value.clone());
                        }
                        idx += 2;
                        continue;
                    }
                    if attr == "@view" {
                        let raw = match &items[idx + 1] {
                            Expression::Symbol(s) | Expression::String(s) | Expression::Keyword(s) => {
                                s.as_str()
                            }
                            _ => "",
                        };
                        view = match raw {
                            "meter" => ProbeView::Meter,
                            "scope" => ProbeView::Scope,
                            "spectrogram" => ProbeView::Spectrogram,
                            "bars" => ProbeView::Bars,
                            _ => ProbeView::Number,
                        };
                        idx += 2;
                        continue;
                    }
                }
                idx += 1;
            }
            if let Some(id) = id.filter(|id| !id.trim().is_empty()) {
                let occ = counts.entry(id.clone()).or_insert(0);
                let occurrence = *occ;
                *occ += 1;
                out.push(DGenProbe {
                    id,
                    occurrence,
                    channel: Some(0),
                    cell_id: None,
                    len: 0,
                    view,
                });
            }
        }
        for item in items {
            walk(item, out, counts);
        }
    }
    for expr in &exprs {
        walk(expr, &mut out, &mut counts);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn probe(id: &str, view: ProbeView) -> DGenProbe {
        DGenProbe {
            id: id.to_string(),
            occurrence: 0,
            channel: Some(0),
            cell_id: None,
            len: 0,
            view,
        }
    }

    #[test]
    fn extract_probes_reads_id_and_view_from_dsp_source() {
        let dsp = r#"
            (def sig (phasor 440))
            (probe sig @id "osc" @view scope)
            (probe sig @id "spec" @view spectrogram)
            (probe sig @id "lvl" @view meter)
            (probe sig @id "readout")
        "#;
        let probes = extract_probes_from_dsp_source(dsp);
        assert_eq!(probes.len(), 4);
        assert_eq!((probes[0].id.as_str(), probes[0].view), ("osc", ProbeView::Scope));
        assert_eq!((probes[1].id.as_str(), probes[1].view), ("spec", ProbeView::Spectrogram));
        assert_eq!((probes[2].id.as_str(), probes[2].view), ("lvl", ProbeView::Meter));
        assert_eq!((probes[3].id.as_str(), probes[3].view), ("readout", ProbeView::Number));
    }

    #[test]
    fn validate_accepts_custom_panel_with_local_helpers_and_probes() {
        let params: BTreeSet<String> = ["threshold", "ratio", "mix"]
            .into_iter()
            .map(String::from)
            .collect();
        let probes = vec![
            probe("gr", ProbeView::Scope),
            probe("peak", ProbeView::Number),
        ];
        let ui = r#"
            (def my-knob (name title)
              (eseq.effects.custom-ui-lego/ui-lego-knob-s 0 name title 4.2 (eseq.effects.custom-ui-lego/ui-accent-cyan) 1))
            (defeffect-ui
              (let ((src (eseq.effects.custom-ui-runtime/custom-ui-current-source)))
                (h-stack :gap 0.5
                  (box :border :rounded
                    (h-stack :gap 0.4
                      (my-knob "threshold" "THRESH")
                      (my-knob "ratio" "RATIO")
                      (my-knob "mix" "MIX")))
                  (probe-view :source src :probe "gr" :view :scope :timebase :scroll :min -18 :max 0)
                  (probe-view :source src :probe "peak" :view :number :decimals 1 :unit "dB"))))
        "#;
        validate_ui_source_for_session(ui, ArtifactKind::Effect, &params, &probes)
            .expect("vca-style custom panel should validate cleanly");
    }

    #[test]
    fn validate_rejects_unknown_param_and_missing_probe() {
        let params: BTreeSet<String> = ["cutoff"].into_iter().map(String::from).collect();
        let bad_param = r#"
            (defsynth-ui
              (eseq.effects.custom-ui-lego/ui-lego-knob-s 0 "nope" "NOPE" 4.2 (eseq.effects.custom-ui-lego/ui-accent-blue) 1))
        "#;
        let err = validate_ui_source_for_session(bad_param, ArtifactKind::Instrument, &params, &[])
            .unwrap_err();
        assert!(err.contains("nope"), "{err}");

        let missing_probe = r#"
            (defsynth-ui
              (let ((src (eseq.effects.custom-ui-runtime/custom-ui-current-source)))
                (probe-view :source src :probe "missing_sig" :view :scope)))
        "#;
        let err =
            validate_ui_source_for_session(missing_probe, ArtifactKind::Instrument, &params, &[])
                .unwrap_err();
        assert!(err.contains("missing_sig"), "{err}");
        assert!(err.contains("edit_patch"), "{err}");
    }

    #[test]
    fn validate_enforces_probe_view_mode_compatibility() {
        let params: BTreeSet<String> = ["gain"].into_iter().map(String::from).collect();
        let probes = vec![probe("env", ProbeView::Number)];

        // Scroll scope works on any probe (publisher records rolling history).
        let scroll_ok = r#"
            (defsynth-ui
              (let ((src (eseq.effects.custom-ui-runtime/custom-ui-current-source)))
                (probe-view :source src :probe "env" :view :scope :timebase :scroll)))
        "#;
        validate_ui_source_for_session(scroll_ok, ArtifactKind::Instrument, &params, &probes)
            .expect("scroll scope should work on @view number probe");

        // Fast audio-rate scope requires @view scope.
        let fast_scope = r#"
            (defsynth-ui
              (let ((src (eseq.effects.custom-ui-runtime/custom-ui-current-source)))
                (probe-view :source src :probe "env" :view :scope)))
        "#;
        let err = validate_ui_source_for_session(
            fast_scope,
            ArtifactKind::Instrument,
            &params,
            &probes,
        )
        .unwrap_err();
        assert!(err.contains("@view scope"), "{err}");

        // Spectrogram requires @view spectrogram.
        let spec = r#"
            (defsynth-ui
              (let ((src (eseq.effects.custom-ui-runtime/custom-ui-current-source)))
                (probe-view :source src :probe "env" :view :spectrogram)))
        "#;
        let err =
            validate_ui_source_for_session(spec, ArtifactKind::Instrument, &params, &probes)
                .unwrap_err();
        assert!(err.contains("@view spectrogram"), "{err}");
    }
}
