use std::collections::BTreeSet;

use eseqlisp::parser::{ASTParser, Expression, Parser};
use eseqlisp::Runtime;

use crate::lisp_host::DGenManifest;

pub fn validate_instrument_ui_source(
    ui_source: &str,
    manifest: &DGenManifest,
) -> Result<(), String> {
    validate_ui_source(ui_source, manifest, UiRoot::Instrument)
}

pub fn validate_effect_ui_source(ui_source: &str, manifest: &DGenManifest) -> Result<(), String> {
    validate_ui_source(ui_source, manifest, UiRoot::Effect)
}

/// The panel checks that hold for any `ui.lisp` the host loads: it parses,
/// has exactly one root form, and every string-literal param it names exists.
pub fn check_ui_structure(
    ui_source: &str,
    manifest: &DGenManifest,
    kind: super::verify::ArtifactKind,
) -> Result<(), String> {
    check_ui_structure_with_params(
        ui_source,
        manifest.params.iter().map(|param| param.name.as_str()),
        kind,
    )
}

/// Same structural check as [`check_ui_structure`], taking an explicit set of
/// valid DSP parameter names (for live edit sessions whose descriptor is
/// already loaded without re-compiling a manifest).
pub fn check_ui_structure_with_params<'a>(
    ui_source: &str,
    valid_params: impl IntoIterator<Item = &'a str>,
    kind: super::verify::ArtifactKind,
) -> Result<(), String> {
    let exprs = parse_ui(ui_source)?;
    let valid_params: BTreeSet<&str> = valid_params.into_iter().collect();
    check_structure_with_params(&exprs, &valid_params, UiRoot::from_kind(kind))?;
    reject_pre_module_spellings(ui_source)
}

/// Bare helper names like `ui-lego-knob-s` are pre-module compatibility
/// aliases. A panel on disk that relies on them fails to evaluate (an
/// instrument panel) or silently drops the whole device (an effect panel).
fn reject_pre_module_spellings(ui_source: &str) -> Result<(), String> {
    use eseqlisp::module_alias_migration::{occurrences, OccurrenceKind};

    let Ok(found) = occurrences(ui_source) else {
        return Ok(());
    };
    let code = found
        .iter()
        .filter(|occurrence| occurrence.kind == OccurrenceKind::Code)
        .collect::<Vec<_>>();
    if code.is_empty() {
        return Ok(());
    }
    let mut fixes = code
        .iter()
        .take(8)
        .map(|occurrence| {
            format!(
                "  line {}:{}  `{}` -> `{}`",
                occurrence.line, occurrence.column, occurrence.old, occurrence.new
            )
        })
        .collect::<Vec<_>>();
    if code.len() > 8 {
        fixes.push(format!("  ... and {} more", code.len() - 8));
    }
    Err(format!(
        "ui.lisp uses {} unqualified helper name(s); write the module-qualified name instead:\n{}",
        code.len(),
        fixes.join("\n")
    ))
}

/// Agent Mode's panel layout contract. Hand-written panels may legitimately
/// break it. (Agent Mode also evaluates against a stub runtime that knows only
/// the `custom-ui-lego` helpers; library checks render with the real runtime
/// instead.)
pub fn lint_ui_layout(ui_source: &str) -> Result<(), String> {
    for expr in &parse_ui(ui_source)? {
        validate_layout_contract(expr, UiContext::Root)?;
    }
    Ok(())
}

fn validate_ui_source(
    ui_source: &str,
    manifest: &DGenManifest,
    root: UiRoot,
) -> Result<(), String> {
    let exprs = parse_ui(ui_source)?;
    for expr in &exprs {
        validate_layout_contract(expr, UiContext::Root)?;
    }
    check_structure(&exprs, manifest, root)?;
    validate_ui_evaluates(ui_source)
}

fn parse_ui(ui_source: &str) -> Result<Vec<Expression>, String> {
    let tokens = Parser::new(ui_source.to_string())
        .parse()
        .map_err(|error| format!("ui.lisp parse error: {error:?}"))?;
    ASTParser::new(tokens)
        .parse()
        .map_err(|error| format!("ui.lisp AST error: {error:?}"))
}

fn check_structure(
    exprs: &[Expression],
    manifest: &DGenManifest,
    root: UiRoot,
) -> Result<(), String> {
    let valid_params = manifest
        .params
        .iter()
        .map(|param| param.name.as_str())
        .collect::<BTreeSet<_>>();
    check_structure_with_params(exprs, &valid_params, root)
}

fn check_structure_with_params(
    exprs: &[Expression],
    valid_params: &BTreeSet<&str>,
    root: UiRoot,
) -> Result<(), String> {
    let mut root_count = 0;
    let mut referenced_params = BTreeSet::new();
    for expr in exprs {
        collect_ui_validation_refs(expr, root, &mut root_count, &mut referenced_params);
    }

    if root_count == 0 {
        return Err(format!(
            "ui.lisp must contain exactly one {} form",
            root.form_name()
        ));
    }
    if root_count > 1 {
        return Err(format!(
            "ui.lisp must contain exactly one {} form, found {root_count}",
            root.form_name()
        ));
    }

    if referenced_params.iter().any(|name| name.trim().is_empty()) {
        return Err(
            "ui.lisp references an empty parameter name (`\"\"`). Do not pass blank placeholder params to UI helpers. If the instrument has only one envelope, use `(eseq.effects.custom-ui-lego/ui-lego-adsr-s section \"AMP ENV\" \"amp_attack\" \"amp_decay\" \"amp_sustain\" \"amp_release\")` instead of `eseq.effects.custom-ui-lego/ui-adsr-switch`. Use `eseq.effects.custom-ui-lego/ui-adsr-switch` only when both ADSR slots reference real DSP params."
                .to_string(),
        );
    }

    let unknown = referenced_params
        .iter()
        .filter(|name| name.as_str() != "base_note" && !valid_params.contains(name.as_str()))
        .cloned()
        .collect::<Vec<_>>();

    if !unknown.is_empty() {
        // `__mod__…` cells are host plumbing, never panel controls.
        return Err(format!(
            "ui.lisp references unknown parameter(s): {}. Valid DSP params: {}",
            unknown.join(", "),
            valid_params
                .iter()
                .copied()
                .filter(|name| !name.starts_with("__"))
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }

    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum UiRoot {
    Instrument,
    Effect,
}

impl UiRoot {
    fn from_kind(kind: super::verify::ArtifactKind) -> Self {
        match kind {
            super::verify::ArtifactKind::Instrument => UiRoot::Instrument,
            super::verify::ArtifactKind::Effect => UiRoot::Effect,
        }
    }

    fn form_name(self) -> &'static str {
        match self {
            UiRoot::Instrument => "(defsynth-ui ...)",
            UiRoot::Effect => "(defeffect-ui ...)",
        }
    }

    fn symbol(self) -> &'static str {
        match self {
            UiRoot::Instrument => "defsynth-ui",
            UiRoot::Effect => "defeffect-ui",
        }
    }
}

fn validate_ui_evaluates(ui_source: &str) -> Result<(), String> {
    let mut runtime = Runtime::new();
    runtime
        .eval_str(
            r#"
            (def defsynth-ui (body) body)
            (def defeffect-ui (body) body)
            (def synth-ui-current-inst (dict :synth '()))
            (def synth-ui-current-name "validation")
            (def audio-fx-ui-current-fx (dict :params '()))
            (def audio-fx-ui-current-name "validation")
            (def custom-ui-current-kind "instrument")
            (def custom-ui-selected-section 0)
            (def eseq.effects.custom-ui-sections/ui-section (title body) body)
            (def eseq.effects.custom-ui-sections/ui-panel (title section body) body)
            (def eseq.effects.custom-ui-controls/ui-panel-c (title section body) body)
            (def eseq.effects.custom-ui-lego/ui-rack (mode left-panels adsr-form right-panels) (h-stack left-panels adsr-form right-panels))
            (def eseq.effects.custom-ui-runtime/ui-param-control (name) (label name :font-size 10 :color :gray :bg :transparent))
            (def eseq.effects.custom-ui-controls/ui-param-knob (name title) (label title :font-size 10 :color :gray :bg :transparent))
            (def eseq.effects.custom-ui-controls/ui-param-knob-c (name title) (label title :font-size 10 :color :gray :bg :transparent))
            (def eseq.effects.custom-ui-lego/ui-adsr (title attack decay sustain release) (label title :font-size 10 :color :gray :bg :transparent))
            (def eseq.effects.custom-ui-lego/ui-adsr-switch (section-a title-a attack-a decay-a sustain-a release-a section-b title-b attack-b decay-b sustain-b release-b) (label title-a :font-size 10 :color :gray :bg :transparent))
            (def eseq.effects.custom-ui-lego/ui-adsr-c (title attack decay sustain release) (label title :font-size 10 :color :gray :bg :transparent))
            (def eseq.effects.custom-ui-lego/ui-adsr-switch-c (section-a title-a attack-a decay-a sustain-a release-a section-b title-b attack-b decay-b sustain-b release-b) (label title-a :font-size 10 :color :gray :bg :transparent))
            (def eseq.effects.custom-ui-lego/ui-lego-adsr-s (section title attack decay sustain release) (label title :font-size 10 :color :gray :bg :transparent))
            (def eseq.effects.custom-ui-lego/ui-detail-adsr-s (section title attack decay sustain release) (label title :font-size 10 :color :gray :bg :transparent))
            (def eseq.effects.custom-ui-lego/ui-detail-adsr-switch-s (section-a title-a attack-a decay-a sustain-a release-a section-b title-b attack-b decay-b sustain-b release-b) (label title-a :font-size 10 :color :gray :bg :transparent))
            (def eseq.effects.custom-ui-lego/ui-adsr-compact-s (section title attack decay sustain release) (label title :font-size 10 :color :gray :bg :transparent))
            (def eseq.effects.custom-ui-lego/ui-adsr-compact-switch-s (section-a title-a attack-a decay-a sustain-a release-a section-b title-b attack-b decay-b sustain-b release-b) (label title-a :font-size 10 :color :gray :bg :transparent))
            (def eseq.effects.custom-ui-lego/ui-adsr-number-s (section name title decimals unit) (label title :font-size 10 :color :gray :bg :transparent))
            (def eseq.effects.custom-ui-runtime/base-note () (label "base" :font-size 10 :color :gray :bg :transparent))
            (def eseq.effects.custom-ui-controls/base-note-c () (label "base" :font-size 10 :color :gray :bg :transparent))
            (def eseq.effects.custom-ui-lego/ui-accent-blue () :blue)
            (def eseq.effects.custom-ui-lego/ui-accent-cyan () :cyan)
            (def eseq.effects.custom-ui-lego/ui-accent-orange () :orange)
            (def eseq.effects.custom-ui-lego/ui-accent-green () :green)
            (def eseq.effects.custom-ui-lego/ui-accent-violet () :magenta)
            (def eseq.effects.custom-ui-lego/ui-lego-gap () 0.25)
            (def eseq.effects.custom-ui-lego/ui-lego-small-h () 1.95)
            (def eseq.effects.custom-ui-lego/ui-lego-medium-h () 4.08)
            (def eseq.effects.custom-ui-lego/ui-lego-dense-h () 3.08)
            (def eseq.effects.custom-ui-lego/ui-lego-full-h () 8.48)
            (def eseq.effects.custom-ui-lego/ui-lego-col-w () 24.0)
            (def eseq.effects.custom-ui-lego/ui-lego-strip-w () 7.2)
            (def eseq.effects.custom-ui-lego/ui-control-block-small (title accent body) body)
            (def eseq.effects.custom-ui-lego/ui-control-block-medium (title accent body) body)
            (def eseq.effects.custom-ui-lego/ui-control-block-full (title accent body) body)
            (def eseq.effects.custom-ui-lego/ui-control-block-small-s (title accent section body) body)
            (def eseq.effects.custom-ui-lego/ui-control-block-medium-s (title accent section body) body)
            (def eseq.effects.custom-ui-lego/ui-control-block-small-wide-s (title accent section body) body)
            (def eseq.effects.custom-ui-lego/ui-control-block-medium-wide-s (title accent section body) body)
            (def eseq.effects.custom-ui-lego/ui-control-block-dense-s (title accent section body) body)
            (def eseq.effects.custom-ui-lego/ui-control-panel-dense-s (section body) body)
            (def eseq.effects.custom-ui-lego/ui-control-panel-small-s (section body) body)
            (def eseq.effects.custom-ui-lego/ui-control-panel-medium-s (section body) body)
            (def eseq.effects.custom-ui-lego/ui-control-block-full-s (title accent section body) body)
            (def eseq.effects.custom-ui-lego/ui-readout-block-small (title accent body) body)
            (def eseq.effects.custom-ui-lego/ui-readout-block-small-s (title accent section body) body)
            (def eseq.effects.custom-ui-lego/ui-readout-block-small-wide-s (title accent section body) body)
            (def eseq.effects.custom-ui-lego/ui-readout-block-dense-s (title accent section body) body)
            (def eseq.effects.custom-ui-lego/ui-readout-panel-small-s (section body) body)
            (def eseq.effects.custom-ui-lego/ui-readout-panel-dense-s (section body) body)
            (def eseq.effects.custom-ui-lego/ui-readout-panel-medium-s (section body) body)
            (def eseq.effects.custom-ui-lego/ui-readout-block-medium (title accent body) body)
            (def eseq.effects.custom-ui-lego/ui-readout-block-full (title accent body) body)
            (def eseq.effects.custom-ui-lego/ui-lego-column (a b c) (v-stack a b c))
            (def eseq.effects.custom-ui-lego/ui-lego-column-2 (a b) (v-stack a b))
            (def eseq.effects.custom-ui-lego/ui-lego-column-full (a) (v-stack a))
            (def eseq.effects.custom-ui-lego/ui-lego-column-wide (a b c) (v-stack a b c))
            (def eseq.effects.custom-ui-lego/ui-lego-column-wide-2 (a b) (v-stack a b))
            (def eseq.effects.custom-ui-lego/ui-lego-column-wide-full (a) (v-stack a))
            (def eseq.effects.custom-ui-lego/ui-lego-strip-s (title accent section body) body)
            (def eseq.effects.custom-ui-lego/ui-lego-strip-half-s (title accent section body) body)
            (def eseq.effects.custom-ui-lego/ui-lego-strip-panel-s (section body) body)
            (def eseq.effects.custom-ui-lego/ui-lego-badge (title width accent) (label title :font-size 10 :color :gray :bg :transparent))
            (def eseq.effects.custom-ui-lego/ui-lego-badge-s (section title width accent) (label title :font-size 10 :color :gray :bg :transparent))
            (def eseq.effects.custom-ui-lego/ui-lego-knob (name title width accent decimals) (label title :font-size 10 :color :gray :bg :transparent))
            (def eseq.effects.custom-ui-lego/ui-lego-knob-s (section name title width accent decimals) (label title :font-size 10 :color :gray :bg :transparent))
            (def eseq.effects.custom-ui-lego/ui-lego-num (name title width decimals unit accent) (label title :font-size 10 :color :gray :bg :transparent))
            (def eseq.effects.custom-ui-lego/ui-lego-num-s (section name title width decimals unit accent) (label title :font-size 10 :color :gray :bg :transparent))
            (def eseq.effects.custom-ui-lego/ui-lego-micro-num-s (section name title width decimals unit accent) (label title :font-size 10 :color :gray :bg :transparent))
            (def eseq.effects.custom-ui-lego/ui-lego-option (name title width options accent) (label title :font-size 10 :color :gray :bg :transparent))
            (def eseq.effects.custom-ui-lego/ui-lego-option-s (section name title width options accent) (label title :font-size 10 :color :gray :bg :transparent))
            (def eseq.effects.custom-ui-lego/ui-lego-micro-option-s (section name title width options accent) (label title :font-size 10 :color :gray :bg :transparent))
            (def eseq.effects.custom-ui-lego/ui-lego-row (name title decimals unit accent) (label title :font-size 10 :color :gray :bg :transparent))
            (def eseq.effects.custom-ui-lego/ui-lego-base-note (width accent) (label "base" :font-size 10 :color :gray :bg :transparent))
            (def eseq.effects.custom-ui-lego/ui-lego-micro-base-note-s (section width accent) (label "base" :font-size 10 :color :gray :bg :transparent))
            (def eseq.effects.custom-ui-lego/ui-lego-text-row-3 (a b c) (h-stack a b c))
            (def eseq.effects.custom-ui-lego/ui-lego-text-row-4 (a b c d) (h-stack a b c d))
            (def eseq.effects.custom-ui-runtime/inst-param (inst name) (dict :name name :value 0 :min 0 :max 1))
            (def effect-param (fx name) (dict :name name :value 0 :min 0 :max 1))
            (def eseq.effects.custom-ui-runtime/inst-base-note-param (inst) (dict :name "base_note" :value 0 :min -48 :max 48))
            (def eseq.effects.custom-ui-runtime/custom-ui-current-scope () (dict :kind custom-ui-current-kind :name synth-ui-current-name :inst synth-ui-current-inst))
            (def eseq.effects.custom-ui-sections/custom-ui-select-section-in-scope (scope section) section)
            (def eseq.effects.custom-ui-runtime/custom-ui-set-param-in-scope (scope p value) value)
            (def eseq.effects.custom-ui-runtime/custom-ui-set-param-by-name-in-scope (scope name value) value)
            (def eseq.effects.custom-effect-ui/audio-fx-ui-param (fx name) '())
            (def eseq.effects.param-controls/param-set-option (fx p value) value)
            (def string-starts-with? (s prefix) false)
            "#,
        )
        .map_err(|error| format!("ui validation runtime setup failed: {error:?}"))?;
    runtime
        .eval_str(ui_source)
        .map_err(|error| format!("ui.lisp evaluation error: {error:?}"))?;
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum UiContext {
    Root,
    RowPanel,
}

fn validate_layout_contract(expr: &Expression, context: UiContext) -> Result<(), String> {
    if let Expression::Symbol(symbol) = expr {
        if symbol.starts_with('@') {
            return Err(format!(
                "ui.lisp uses invalid UI attribute `{symbol}`. Custom UI uses keyword attributes like `:width`/`:gap`, and helper arguments are positional. For accents, pass `(eseq.effects.custom-ui-lego/ui-accent-blue)`, `(eseq.effects.custom-ui-lego/ui-accent-cyan)`, `(eseq.effects.custom-ui-lego/ui-accent-orange)`, `(eseq.effects.custom-ui-lego/ui-accent-green)`, or `(eseq.effects.custom-ui-lego/ui-accent-violet)` as the positional accent argument; do not write `{symbol}`."
            ));
        }
        return Ok(());
    }
    let Expression::List(items) = expr else {
        return Ok(());
    };
    let qualified_head = match items.first() {
        Some(Expression::Symbol(head)) => head.as_str(),
        _ => "",
    };
    let head = qualified_head.rsplit('/').next().unwrap_or(qualified_head);
    validate_known_ui_helper_arity(head, items.len().saturating_sub(1))?;

    if head == "scroll" {
        return Err(
            "ui.lisp must not use scroll; custom synth UIs must fit the fixed-height rack panel"
                .to_string(),
        );
    }
    if matches!(
        head,
        "ui-control-block"
            | "ui-control-block-header"
            | "ui-control-block-grid"
            | "ui-control-block-param"
            | "ui-readout-block"
            | "ui-readout-block-param"
    ) {
        return Err(format!(
            "ui.lisp uses invented UI helper `{head}`. Use the concrete lego helpers instead: `(eseq.effects.custom-ui-lego/ui-control-block-medium-s \"TITLE\" (eseq.effects.custom-ui-lego/ui-accent-blue) section body)`, `(eseq.effects.custom-ui-lego/ui-readout-block-small-s \"TITLE\" (eseq.effects.custom-ui-lego/ui-accent-orange) section body)`, and controls like `(eseq.effects.custom-ui-lego/ui-lego-knob-s section \"param_name\" \"label\" 4.8 (eseq.effects.custom-ui-lego/ui-accent-cyan) decimals)`."
        ));
    }
    if matches!(
        head,
        "ui-panel"
            | "ui-panel-c"
            | "ui-section"
            | "ui-rack"
            | "ui-param-control"
            | "ui-param-knob"
            | "ui-param-knob-c"
            | "base-note"
            | "base-note-c"
    ) {
        return Err(format!(
            "ui.lisp uses legacy UI helper `{head}`; generated instrument UIs must use the current ui-control-block-*/ui-readout-block-* and ui-lego-* building blocks"
        ));
    }
    if matches!(head, "ui-adsr" | "ui-adsr-c") && context == UiContext::RowPanel {
        return Err("ui.lisp must not nest ui-adsr inside a control/readout block; place ADSR as a standalone lego column or use ui-adsr-switch".to_string());
    }
    if head.starts_with("ui-accent-") && !is_known_ui_accent(head) {
        return Err(format!(
            "ui.lisp uses unknown accent helper `{head}`. Use only these accent helpers: {}. For purple/magenta styling, use `ui-accent-violet`.",
            KNOWN_UI_ACCENTS.join(", ")
        ));
    }

    let child_context = if matches!(
        head,
        "ui-control-block-small"
            | "ui-control-block-medium"
            | "ui-control-block-full"
            | "ui-control-block-small-s"
            | "ui-control-block-medium-s"
            | "ui-control-block-full-s"
            | "ui-readout-block-small"
            | "ui-readout-block-small-s"
            | "ui-readout-block-medium"
            | "ui-readout-block-full"
    ) {
        UiContext::RowPanel
    } else {
        context
    };
    for item in items {
        validate_layout_contract(item, child_context)?;
    }
    Ok(())
}

fn validate_known_ui_helper_arity(head: &str, arg_count: usize) -> Result<(), String> {
    match head {
        "ui-lego-column" => require_ui_arity(
            head,
            arg_count,
            3,
            "Use `ui-lego-column-2` for two blocks, or `ui-lego-column-full` for one full-height block.",
        ),
        "ui-lego-column-2" => require_ui_arity(head, arg_count, 2, ""),
        "ui-lego-column-full" => require_ui_arity(head, arg_count, 1, ""),
        "ui-adsr-switch"
        | "ui-adsr-switch-c"
        | "ui-detail-adsr-switch-s"
        | "ui-adsr-compact-switch-s" => {
            if arg_count == 12 {
                Ok(())
            } else {
                let envelope_note = if arg_count % 6 == 0 {
                    format!(" It looks like {head} was given {} envelope slots.", arg_count / 6)
                } else {
                    String::new()
                };
                Err(format!(
                    "ui.lisp calls `{head}` with {arg_count} argument(s), but it expects 12: exactly two envelope slots, each written as `section \"TITLE\" \"attack\" \"decay\" \"sustain\" \"release\"`.{envelope_note} Do not pass three envelopes to `{head}`; use two contextual envelopes, or expose the extra envelope with separate lego controls."
                ))
            }
        }
        "ui-lego-adsr-s" | "ui-detail-adsr-s" | "ui-adsr-compact-s" => require_ui_arity(
            head,
            arg_count,
            6,
            "Use `section \"TITLE\" \"attack\" \"decay\" \"sustain\" \"release\"`.",
        ),
        "ui-control-block-small" | "ui-control-block-medium" | "ui-control-block-full" => {
            require_ui_arity(head, arg_count, 3, "Use `\"TITLE\" accent body`.")
        }
        "ui-control-block-small-s"
        | "ui-control-block-medium-s"
        | "ui-control-block-dense-s"
        | "ui-control-block-full-s"
        | "ui-lego-strip-s"
        | "ui-lego-strip-half-s" => {
            require_ui_arity(head, arg_count, 4, "Use `\"TITLE\" accent section body`.")
        }
        "ui-control-panel-dense-s"
        | "ui-control-panel-small-s"
        | "ui-control-panel-medium-s"
        | "ui-readout-panel-small-s"
        | "ui-readout-panel-dense-s"
        | "ui-readout-panel-medium-s"
        | "ui-lego-strip-panel-s" => require_ui_arity(head, arg_count, 2, "Use `section body`."),
        "ui-readout-block-small" | "ui-readout-block-medium" | "ui-readout-block-full" => {
            require_ui_arity(head, arg_count, 3, "Use `\"TITLE\" accent body`.")
        }
        "ui-readout-block-small-s" | "ui-readout-block-dense-s" => {
            require_ui_arity(head, arg_count, 4, "Use `\"TITLE\" accent section body`.")
        }
        "ui-lego-knob" => require_ui_arity(
            head,
            arg_count,
            5,
            "Use `\"param_name\" \"label\" width accent decimals`.",
        ),
        "ui-lego-knob-s" => require_ui_arity(
            head,
            arg_count,
            6,
            "Use `section \"param_name\" \"label\" width accent decimals`.",
        ),
        "ui-lego-num" => require_ui_arity(
            head,
            arg_count,
            6,
            "Use `\"param_name\" \"label\" width decimals unit accent`.",
        ),
        "ui-lego-num-s" | "ui-lego-micro-num-s" => require_ui_arity(
            head,
            arg_count,
            7,
            "Use `section \"param_name\" \"label\" width decimals unit accent`.",
        ),
        "ui-lego-option" => require_ui_arity(
            head,
            arg_count,
            5,
            "Use `\"param_name\" \"label\" width '(\"opt0\" \"opt1\") accent`.",
        ),
        "ui-lego-option-s" | "ui-lego-micro-option-s" => require_ui_arity(
            head,
            arg_count,
            6,
            "Use `section \"param_name\" \"label\" width '(\"opt0\" \"opt1\") accent`.",
        ),
        "ui-lego-row" => require_ui_arity(
            head,
            arg_count,
            5,
            "Use `\"param_name\" \"label\" decimals unit accent`.",
        ),
        "ui-lego-base-note" => require_ui_arity(head, arg_count, 2, "Use `width accent`."),
        "ui-lego-micro-base-note-s" => {
            require_ui_arity(head, arg_count, 3, "Use `section width accent`.")
        }
        "ui-lego-badge" => require_ui_arity(head, arg_count, 3, "Use `\"TITLE\" width accent`."),
        "ui-lego-badge-s" => {
            require_ui_arity(head, arg_count, 4, "Use `section \"TITLE\" width accent`.")
        }
        "ui-lego-text-row-3" => require_ui_arity(head, arg_count, 3, ""),
        "ui-lego-text-row-4" => require_ui_arity(head, arg_count, 4, ""),
        _ => Ok(()),
    }
}

fn require_ui_arity(
    head: &str,
    actual: usize,
    expected: usize,
    guidance: &str,
) -> Result<(), String> {
    if actual == expected {
        return Ok(());
    }
    let guidance = if guidance.is_empty() {
        String::new()
    } else {
        format!(" {guidance}")
    };
    Err(format!(
        "ui.lisp calls `{head}` with {actual} argument(s), but it expects {expected}.{guidance}"
    ))
}

const KNOWN_UI_ACCENTS: [&str; 5] = [
    "ui-accent-blue",
    "ui-accent-cyan",
    "ui-accent-orange",
    "ui-accent-green",
    "ui-accent-violet",
];

fn is_known_ui_accent(name: &str) -> bool {
    KNOWN_UI_ACCENTS.contains(&name)
}

fn collect_ui_validation_refs(
    expr: &Expression,
    root: UiRoot,
    root_count: &mut usize,
    referenced_params: &mut BTreeSet<String>,
) {
    let Expression::List(items) = expr else {
        return;
    };
    let Some(Expression::Symbol(head)) = items.first() else {
        for item in items {
            collect_ui_validation_refs(item, root, root_count, referenced_params);
        }
        return;
    };

    let head = head.rsplit('/').next().unwrap_or(head);
    match head {
        symbol if symbol == root.symbol() => *root_count += 1,
        "param" | "ui-param-control" | "ui-param-knob" | "ui-param-knob-c" | "ui-lego-knob"
        | "ui-lego-num" | "ui-lego-option" | "ui-lego-row" => {
            if let Some(name) = items.get(1).and_then(ui_param_ref_name) {
                referenced_params.insert(name);
            }
        }
        "ui-lego-knob-s"
        | "ui-lego-num-s"
        | "ui-lego-option-s"
        | "ui-lego-micro-num-s"
        | "ui-lego-micro-option-s" => {
            if let Some(name) = items.get(2).and_then(ui_param_ref_name) {
                referenced_params.insert(name);
            }
        }
        "params" => {
            for item in items.iter().skip(1) {
                if matches!(item, Expression::Keyword(_)) {
                    continue;
                }
                if let Some(name) = ui_param_ref_name(item) {
                    referenced_params.insert(name);
                }
            }
        }
        "ui-adsr" | "ui-adsr-c" => {
            for item in items.iter().skip(2).take(4) {
                if let Some(name) = ui_param_ref_name(item) {
                    referenced_params.insert(name);
                }
            }
        }
        "ui-lego-adsr-s" => {
            for item in items.iter().skip(3).take(4) {
                if let Some(name) = ui_param_ref_name(item) {
                    referenced_params.insert(name);
                }
            }
        }
        "ui-adsr-number-s" => {
            if let Some(name) = items.get(2).and_then(ui_param_ref_name) {
                referenced_params.insert(name);
            }
        }
        "inst-param" => {
            if let Some(name) = items.get(2).and_then(ui_param_ref_name) {
                referenced_params.insert(name);
            }
        }
        "effect-param" => {
            if let Some(name) = items.get(2).and_then(ui_param_ref_name) {
                referenced_params.insert(name);
            }
        }
        "custom-ui-current-param" => {
            if let Some(name) = items.get(1).and_then(ui_param_ref_name) {
                referenced_params.insert(name);
            }
        }
        "custom-ui-param-in-scope" | "custom-ui-set-param-by-name-in-scope" => {
            if let Some(name) = items.get(2).and_then(ui_param_ref_name) {
                referenced_params.insert(name);
            }
        }
        "ui-adsr-switch"
        | "ui-adsr-switch-c"
        | "ui-adsr-compact-switch-s"
        | "ui-detail-adsr-switch-s" => {
            for item in items.iter().skip(3).take(4) {
                if let Some(name) = ui_param_ref_name(item) {
                    referenced_params.insert(name);
                }
            }
            for item in items.iter().skip(9).take(4) {
                if let Some(name) = ui_param_ref_name(item) {
                    referenced_params.insert(name);
                }
            }
        }
        "ui-adsr-compact-s" | "ui-detail-adsr-s" => {
            for item in items.iter().skip(3).take(4) {
                if let Some(name) = ui_param_ref_name(item) {
                    referenced_params.insert(name);
                }
            }
        }
        _ => {}
    }

    for item in items {
        collect_ui_validation_refs(item, root, root_count, referenced_params);
    }
}

/// Only a string literal names a param. A symbol is a variable (a helper's
/// `name` argument) and a list is a computed name; neither can be checked
/// against the manifest statically.
fn ui_param_ref_name(expr: &Expression) -> Option<String> {
    match expr {
        Expression::String(name) => Some(name.clone()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::{validate_effect_ui_source, validate_instrument_ui_source};
    use crate::lisp_host::{DGenManifest, DGenParam};

    fn manifest_with_params(names: &[&str]) -> DGenManifest {
        DGenManifest {
            effect_latency_samples: None, tail_sleep: None,
            dylib_path: std::path::PathBuf::new(),
            asset_base: None,
            version: 2,
            process_abi: "dgen-host-abi-v1".to_string(),
            total_memory_slots: 0,
            params: names
                .iter()
                .map(|name| DGenParam {
                    name: name.to_string(),
                    display_name: name.to_string(),
                    cell_id: 0,
                    cell_span: 4,
                    default: 0.0,
                    min: 0.0,
                    max: 1.0,
                    unit: None,
                    hidden: false,
                    group: None,
                    env: None,
                    role: None,
                    options: None,
                })
                .collect(),
            groups: Vec::new(),
            envelopes: Vec::new(),
            inputs: Vec::new(),
            modulators: Vec::new(),
            mod_outputs: Vec::new(),
            amp_output_channel: None,
            probes: Vec::new(),
            mod_destinations: Vec::new(),
            n_inputs: 0,
            n_outputs: 1,
            tensors: Vec::new(),
            tensor_init_data: Vec::new(),
            voice_cell_id: None,
            binding_shapes: Default::default(),
        }
    }

    #[test]
    fn validates_defsynth_ui_and_param_refs() {
        let manifest = manifest_with_params(&[
            "amp_attack",
            "amp_decay",
            "amp_sustain",
            "amp_release",
            "cutoff",
        ]);
        validate_instrument_ui_source(
            r#"
            (defsynth-ui
              (h-stack :width :fill :gap 0.35 :align :stretch
                (eseq.effects.custom-ui-lego/ui-lego-column-full
                  (eseq.effects.custom-ui-lego/ui-control-block-medium-s "FILT" (eseq.effects.custom-ui-lego/ui-accent-green) 1
                    (h-stack :gap 0.32 :align :start
                      (eseq.effects.custom-ui-lego/ui-lego-knob-s 1 "cutoff" "cut" 4.8 (eseq.effects.custom-ui-lego/ui-accent-green) 0))))
                (eseq.effects.custom-ui-lego/ui-lego-column-full
                  (eseq.effects.custom-ui-lego/ui-lego-adsr-s 0 "AMP ENV" "amp_attack" "amp_decay" "amp_sustain" "amp_release"))))
            "#,
            &manifest,
        )
        .unwrap();
    }

    #[test]
    fn structure_check_reads_only_string_literals_as_param_refs() {
        use super::check_ui_structure;
        use crate::agent::verify::ArtifactKind;

        let manifest = manifest_with_params(&["gain"]);
        // A local helper passes its `name` argument on; `name` and the
        // `(get …)` head are variables, not params. The helper module is not
        // one Agent Mode's stub runtime knows, which structure does not care
        // about.
        let source = r#"
            (def knob (section name title)
              (eseq.effects.drum-surface/panel-knob section name title (get labels name)))
            (defsynth-ui
              (v-stack (knob 0 "gain" "Gain")))
            "#;
        check_ui_structure(source, &manifest, ArtifactKind::Instrument)
            .expect("symbol arguments are not param refs");
        assert!(validate_instrument_ui_source(source, &manifest).is_err());
    }

    #[test]
    fn structure_check_rejects_unqualified_lego_helpers() {
        use super::check_ui_structure;
        use crate::agent::verify::ArtifactKind;

        let manifest = manifest_with_params(&["gain"]);
        let err = check_ui_structure(
            r#"(defeffect-ui (ui-lego-knob-s 0 "gain" "Gain" 4.8 (ui-accent-blue) 2))"#,
            &manifest,
            ArtifactKind::Effect,
        )
        .unwrap_err();
        assert!(err.contains("`ui-lego-knob-s` -> `eseq.effects.custom-ui-lego/ui-lego-knob-s`"), "{err}");

        check_ui_structure(
            r#"(defeffect-ui (eseq.effects.custom-ui-lego/ui-lego-knob-s 0 "gain" "Gain" 4.8 (eseq.effects.custom-ui-lego/ui-accent-blue) 2))"#,
            &manifest,
            ArtifactKind::Effect,
        )
        .expect("qualified helpers pass");
    }

    #[test]
    fn unknown_param_error_lists_panel_params_without_host_mod_cells() {
        use super::check_ui_structure;
        use crate::agent::verify::ArtifactKind;

        let manifest = manifest_with_params(&["gain", "__mod__gain__active"]);
        let err = check_ui_structure(
            r#"(defsynth-ui (v-stack (eseq.effects.custom-ui-lego/ui-lego-knob "gian" "Gain" 4 :blue 0)))"#,
            &manifest,
            ArtifactKind::Instrument,
        )
        .unwrap_err();
        assert!(err.contains("gian"), "{err}");
        assert!(err.contains("gain"), "{err}");
        assert!(!err.contains("__mod__"), "{err}");
    }

    #[test]
    fn rejects_unknown_param_refs() {
        let manifest = manifest_with_params(&["gain"]);
        let err = validate_instrument_ui_source(
            r#"
            (defsynth-ui
              (eseq.effects.custom-ui-lego/ui-lego-column-full
                (eseq.effects.custom-ui-lego/ui-control-block-medium-s "OUT" (eseq.effects.custom-ui-lego/ui-accent-orange) 0
                  (h-stack
                    (eseq.effects.custom-ui-lego/ui-lego-knob-s 0 "gaim" "gain" 4.8 (eseq.effects.custom-ui-lego/ui-accent-orange) 2)))))
            "#,
            &manifest,
        )
        .unwrap_err();
        assert!(err.contains("gaim"));
        assert!(err.contains("gain"));
    }

    #[test]
    fn rejects_empty_param_refs_with_adsr_guidance() {
        let manifest =
            manifest_with_params(&["amp_attack", "amp_decay", "amp_sustain", "amp_release"]);
        let err = validate_instrument_ui_source(
            r#"
            (defsynth-ui
              (eseq.effects.custom-ui-lego/ui-lego-column-full
                (box :width (eseq.effects.custom-ui-lego/ui-lego-col-w) :height (eseq.effects.custom-ui-lego/ui-lego-full-h)
                  (eseq.effects.custom-ui-lego/ui-adsr-switch
                    0 "AMP ENV" "amp_attack" "amp_decay" "amp_sustain" "amp_release"
                    0 " " "" "" "" ""))))
            "#,
            &manifest,
        )
        .unwrap_err();

        assert!(err.contains("empty parameter name"));
        assert!(err.contains("ui-lego-adsr-s"));
        assert!(err
            .contains("Use `eseq.effects.custom-ui-lego/ui-adsr-switch` only when both ADSR slots reference real DSP params"));
    }

    #[test]
    fn rejects_unknown_ui_accent_helpers() {
        let manifest = manifest_with_params(&["gain"]);
        let err = validate_instrument_ui_source(
            r#"
            (defsynth-ui
              (eseq.effects.custom-ui-lego/ui-lego-column-full
                (eseq.effects.custom-ui-lego/ui-control-block-medium-s "OUT" (ui-accent-magenta) 0
                  (h-stack
                    (eseq.effects.custom-ui-lego/ui-lego-knob-s 0 "gain" "gain" 4.8 (ui-accent-magenta) 2)))))
            "#,
            &manifest,
        )
        .unwrap_err();

        assert!(err.contains("unknown accent helper `ui-accent-magenta`"));
        assert!(err.contains("ui-accent-violet"));
    }

    #[test]
    fn rejects_ui_eval_errors() {
        let manifest = manifest_with_params(&["gain"]);
        let err =
            validate_instrument_ui_source(r#"(defsynth-ui (missing-widget "gain"))"#, &manifest)
                .unwrap_err();
        assert!(err.contains("evaluation error"));
    }

    #[test]
    fn rejects_scroll_and_nested_adsr() {
        let manifest =
            manifest_with_params(&["amp_attack", "amp_decay", "amp_sustain", "amp_release"]);
        let scroll_err =
            validate_instrument_ui_source(r#"(defsynth-ui (scroll (label "bad")))"#, &manifest)
                .unwrap_err();
        assert!(scroll_err.contains("must not use scroll"));

        let nested_err = validate_instrument_ui_source(
            r#"
            (defsynth-ui
              (eseq.effects.custom-ui-lego/ui-control-block-medium-s "AMP" (eseq.effects.custom-ui-lego/ui-accent-orange) 0
                (eseq.effects.custom-ui-lego/ui-adsr "amp" "amp_attack" "amp_decay" "amp_sustain" "amp_release")))
            "#,
            &manifest,
        )
        .unwrap_err();
        assert!(nested_err.contains("must not nest ui-adsr"));
    }

    #[test]
    fn rejects_legacy_ui_helpers() {
        let manifest = manifest_with_params(&["cutoff"]);
        for helper_source in [
            r#"(defsynth-ui (eseq.effects.custom-ui-sections/ui-panel "FILT" 0 (h-stack)))"#,
            r#"(defsynth-ui (eseq.effects.custom-ui-controls/ui-param-knob "cutoff" "cut"))"#,
            r#"(defsynth-ui (eseq.effects.custom-ui-runtime/base-note))"#,
        ] {
            let err = validate_instrument_ui_source(helper_source, &manifest).unwrap_err();
            assert!(err.contains("legacy UI helper"), "{err}");
        }
    }

    #[test]
    fn validates_lego_dimension_helpers_used_by_generated_ui() {
        let manifest = manifest_with_params(&[
            "amp_attack",
            "amp_decay",
            "amp_sustain",
            "amp_release",
            "filt_attack",
            "filt_decay",
            "filt_sustain",
            "filt_release",
            "cutoff",
        ]);

        validate_instrument_ui_source(
            r#"
            (def envelope-column ()
              (eseq.effects.custom-ui-lego/ui-lego-column-full
                (box :width (eseq.effects.custom-ui-lego/ui-lego-col-w) :height (eseq.effects.custom-ui-lego/ui-lego-full-h)
                  (eseq.effects.custom-ui-lego/ui-adsr-switch
                    0 "AMP ENV" "amp_attack" "amp_decay" "amp_sustain" "amp_release"
                    1 "FILTER ENV" "filt_attack" "filt_decay" "filt_sustain" "filt_release"))))

            (defsynth-ui
              (h-stack :width :fill :gap 0.35 :align :stretch
                (eseq.effects.custom-ui-lego/ui-lego-column-full
                  (eseq.effects.custom-ui-lego/ui-control-block-medium-s "FILTER" (eseq.effects.custom-ui-lego/ui-accent-green) 1
                    (h-stack :gap 0.32 :align :start
                      (eseq.effects.custom-ui-lego/ui-lego-knob-s 1 "cutoff" "cut" 4.8 (eseq.effects.custom-ui-lego/ui-accent-green) 0))))
                (envelope-column)))
            "#,
            &manifest,
        )
        .unwrap();
    }

    #[test]
    fn rejects_three_envelope_adsr_switch_with_specific_guidance() {
        let manifest = manifest_with_params(&[
            "amp_attack",
            "amp_decay",
            "amp_sustain",
            "amp_release",
            "index_attack",
            "index_decay",
            "index_sustain",
            "index_release",
            "filt_attack",
            "filt_decay",
            "filt_sustain",
            "filt_release",
        ]);

        let err = validate_instrument_ui_source(
            r#"
            (defsynth-ui
              (eseq.effects.custom-ui-lego/ui-lego-column-full
                (box :width (eseq.effects.custom-ui-lego/ui-lego-col-w) :height (eseq.effects.custom-ui-lego/ui-lego-full-h)
                  (eseq.effects.custom-ui-lego/ui-adsr-switch
                    0 "AMP ENV" "amp_attack" "amp_decay" "amp_sustain" "amp_release"
                    1 "FM ENV" "index_attack" "index_decay" "index_sustain" "index_release"
                    2 "FILTER ENV" "filt_attack" "filt_decay" "filt_sustain" "filt_release"))))
            "#,
            &manifest,
        )
        .unwrap_err();

        assert!(err.contains("ui-adsr-switch"));
        assert!(err.contains("expects 12"));
        assert!(err.contains("given 3 envelope slots"));
        assert!(err.contains("Do not pass three envelopes"));
    }

    #[test]
    fn rejects_two_block_lego_column_with_specific_guidance() {
        let manifest = manifest_with_params(&["gain", "drive"]);

        let err = validate_instrument_ui_source(
            r#"
            (defsynth-ui
              (eseq.effects.custom-ui-lego/ui-lego-column
                (eseq.effects.custom-ui-lego/ui-control-block-medium-s "OUT" (eseq.effects.custom-ui-lego/ui-accent-orange) 0
                  (eseq.effects.custom-ui-lego/ui-lego-knob-s 0 "gain" "gain" 4.8 (eseq.effects.custom-ui-lego/ui-accent-orange) 2))
                (eseq.effects.custom-ui-lego/ui-readout-block-small-s "DRIVE" (eseq.effects.custom-ui-lego/ui-accent-cyan) 0
                  (eseq.effects.custom-ui-lego/ui-lego-num-s 0 "drive" "drive" 4.2 2 false (eseq.effects.custom-ui-lego/ui-accent-cyan)))))
            "#,
            &manifest,
        )
        .unwrap_err();

        assert!(err.contains("ui-lego-column"));
        assert!(err.contains("expects 3"));
        assert!(err.contains("ui-lego-column-2"));
    }

    #[test]
    fn validates_dropdown_ui_and_inst_param_refs() {
        let manifest = manifest_with_params(&["filter_model", "cutoff", "resonance"]);

        validate_instrument_ui_source(
            r#"
            (def filter-model-label (value)
              (if (= value 1) "ladder" "svf"))

            (def filter-model-value (label)
              (if (= label "ladder") 1 0))

            (def filter-model-dropdown (section)
              (let ((p (eseq.effects.custom-ui-runtime/inst-param synth-ui-current-inst "filter_model")))
                (if p
                  (let ((scope (eseq.effects.custom-ui-runtime/custom-ui-current-scope)))
                    (subtree :key (str "filter-model-dropdown-" synth-ui-current-name)
                      (v-stack :width 5.0 :height 1.12 :gap 0.08 :align :start
                        (label "model" :font-size 8.2 :width 5.0 :color :dim :bg :transparent)
                        (dropdown :value (filter-model-label (get p :value))
                          :options '("svf" "ladder")
                          :width 5.6 :height 0.78 :font-size 8.0
                          :on-change (lambda (v)
                            (do
                              (eseq.effects.custom-ui-sections/custom-ui-select-section-in-scope scope section)
                              (eseq.effects.custom-ui-runtime/custom-ui-set-param-in-scope scope p (filter-model-value v))))))))
                  (label "missing: filter_model" :font-size 9 :color :red :bg :transparent))))

            (defsynth-ui
              (h-stack :width :fill :gap 0.35 :align :stretch
                (eseq.effects.custom-ui-lego/ui-lego-column-full
                  (eseq.effects.custom-ui-lego/ui-control-block-medium-s "FILTER" (eseq.effects.custom-ui-lego/ui-accent-green) 1
                    (h-stack :gap 0.32 :align :start
                      (filter-model-dropdown 1)
                      (eseq.effects.custom-ui-lego/ui-lego-knob-s 1 "cutoff" "cut" 4.8 (eseq.effects.custom-ui-lego/ui-accent-green) 0)
                      (eseq.effects.custom-ui-lego/ui-lego-knob-s 1 "resonance" "res" 4.8 (eseq.effects.custom-ui-lego/ui-accent-green) 2))))))
            "#,
            &manifest,
        )
        .unwrap();
    }

    #[test]
    fn rejects_unknown_inst_param_refs_in_dropdown_ui() {
        let manifest = manifest_with_params(&["cutoff", "resonance"]);

        let err = validate_instrument_ui_source(
            r#"
            (def filter-model-dropdown ()
              (let ((p (eseq.effects.custom-ui-runtime/inst-param synth-ui-current-inst "filter_modle")))
                (if p
                  (dropdown :value "svf" :options '("svf" "ladder"))
                  (label "missing" :font-size 9 :color :red :bg :transparent))))

            (defsynth-ui
              (eseq.effects.custom-ui-lego/ui-lego-column-full
                (eseq.effects.custom-ui-lego/ui-control-block-medium-s "FILTER" (eseq.effects.custom-ui-lego/ui-accent-green) 1
                  (h-stack
                    (filter-model-dropdown)
                    (eseq.effects.custom-ui-lego/ui-lego-knob-s 1 "cutoff" "cut" 4.8 (eseq.effects.custom-ui-lego/ui-accent-green) 0)))))
            "#,
            &manifest,
        )
        .unwrap_err();

        assert!(err.contains("filter_modle"));
        assert!(err.contains("cutoff"));
    }

    #[test]
    fn validates_lego_option_helper_refs() {
        let manifest = manifest_with_params(&["osc1_wave", "osc2_wave", "cutoff"]);

        validate_instrument_ui_source(
            r#"
            (defsynth-ui
              (h-stack :width :fill :gap 0.35 :align :stretch
                (eseq.effects.custom-ui-lego/ui-lego-column-full
                  (eseq.effects.custom-ui-lego/ui-control-block-medium-s "OSC" (eseq.effects.custom-ui-lego/ui-accent-cyan) 0
                    (h-stack :gap 0.32 :align :start
                      (eseq.effects.custom-ui-lego/ui-lego-option-s 0 "osc1_wave" "wave" 5.2 '("saw" "pulse" "sine" "triangle") (eseq.effects.custom-ui-lego/ui-accent-cyan))
                      (eseq.effects.custom-ui-lego/ui-lego-option-s 0 "osc2_wave" "wave" 5.2 '("saw" "pulse" "sine" "triangle") (eseq.effects.custom-ui-lego/ui-accent-violet))
                      (eseq.effects.custom-ui-lego/ui-lego-knob-s 0 "cutoff" "cut" 4.8 (eseq.effects.custom-ui-lego/ui-accent-green) 0))))))
            "#,
            &manifest,
        )
        .unwrap();
    }

    #[test]
    fn validates_dense_lego_helpers_recommended_by_prompt() {
        let manifest = manifest_with_params(&[
            "osc1_wave",
            "osc1_level",
            "osc2_wave",
            "osc2_level",
            "amp_attack",
            "amp_decay",
            "amp_sustain",
            "amp_release",
            "filt_attack",
            "filt_decay",
            "filt_sustain",
            "filt_release",
            "lfo1_wave",
            "lfo1_rate",
        ]);

        validate_instrument_ui_source(
            r#"
            (def osc-block ()
              (eseq.effects.custom-ui-lego/ui-control-panel-dense-s 0
                (v-stack :width :fill :gap 0.12 :align :start
                  (h-stack :gap 0.18 :align :start
                    (eseq.effects.custom-ui-lego/ui-lego-badge-s 0 "OSC1" 3.6 (eseq.effects.custom-ui-lego/ui-accent-cyan))
                    (eseq.effects.custom-ui-lego/ui-lego-micro-option-s 0 "osc1_wave" "wave" 4.4 '("saw" "pulse") (eseq.effects.custom-ui-lego/ui-accent-cyan))
                    (eseq.effects.custom-ui-lego/ui-lego-micro-num-s 0 "osc1_level" "lvl" 3.4 2 false (eseq.effects.custom-ui-lego/ui-accent-cyan)))
                  (h-stack :gap 0.18 :align :start
                    (eseq.effects.custom-ui-lego/ui-lego-badge-s 0 "OSC2" 3.6 (eseq.effects.custom-ui-lego/ui-accent-blue))
                    (eseq.effects.custom-ui-lego/ui-lego-micro-option-s 0 "osc2_wave" "wave" 4.4 '("saw" "pulse") (eseq.effects.custom-ui-lego/ui-accent-blue))
                    (eseq.effects.custom-ui-lego/ui-lego-micro-num-s 0 "osc2_level" "lvl" 3.4 2 false (eseq.effects.custom-ui-lego/ui-accent-blue))))))

            (def detail-block ()
              (eseq.effects.custom-ui-lego/ui-detail-adsr-switch-s
                0 "AMP" "amp_attack" "amp_decay" "amp_sustain" "amp_release"
                1 "FILTER" "filt_attack" "filt_decay" "filt_sustain" "filt_release"))

            (def lfo-strip ()
              (eseq.effects.custom-ui-lego/ui-lego-strip-panel-s 2
                (v-stack :width :fill :align :center
                  (eseq.effects.custom-ui-lego/ui-lego-badge-s 2 "LFO1" 5.8 (eseq.effects.custom-ui-lego/ui-accent-blue))
                  (eseq.effects.custom-ui-lego/ui-lego-micro-option-s 2 "lfo1_wave" "wave" 5.8 '("sine" "saw") (eseq.effects.custom-ui-lego/ui-accent-blue))
                  (eseq.effects.custom-ui-lego/ui-lego-micro-num-s 2 "lfo1_rate" "rate" 5.8 2 "Hz" (eseq.effects.custom-ui-lego/ui-accent-blue))
                  (eseq.effects.custom-ui-lego/ui-lego-micro-base-note-s 2 5.8 (eseq.effects.custom-ui-lego/ui-accent-orange)))))

            (defsynth-ui
              (h-stack :width :fill :gap 0.35 :align :stretch
                (eseq.effects.custom-ui-lego/ui-lego-column-full (osc-block))
                (eseq.effects.custom-ui-lego/ui-lego-column-full
                  (v-stack :width (eseq.effects.custom-ui-lego/ui-lego-col-w) :gap (eseq.effects.custom-ui-lego/ui-lego-gap)
                    (eseq.effects.custom-ui-lego/ui-control-panel-small-s 0 (h-stack))
                    (eseq.effects.custom-ui-lego/ui-readout-panel-medium-s 0 (detail-block))))
                (lfo-strip)))
            "#,
            &manifest,
        )
        .unwrap();
    }

    #[test]
    fn rejects_unknown_lego_option_helper_refs() {
        let manifest = manifest_with_params(&["osc1_wave"]);

        let err = validate_instrument_ui_source(
            r#"
            (defsynth-ui
              (eseq.effects.custom-ui-lego/ui-lego-column-full
                (eseq.effects.custom-ui-lego/ui-control-block-medium-s "OSC" (eseq.effects.custom-ui-lego/ui-accent-cyan) 0
                  (eseq.effects.custom-ui-lego/ui-lego-option-s 0 "osc1_wvae" "wave" 5.2 '("saw" "pulse") (eseq.effects.custom-ui-lego/ui-accent-cyan)))))
            "#,
            &manifest,
        )
        .unwrap_err();

        assert!(err.contains("osc1_wvae"));
        assert!(err.contains("osc1_wave"));
    }

    #[test]
    fn validates_defeffect_ui_and_param_refs() {
        let manifest = manifest_with_params(&["rate", "depth", "mix"]);
        validate_effect_ui_source(
            r#"
            (defeffect-ui
              (h-stack :width :fill :gap 0.35 :align :stretch
                (eseq.effects.custom-ui-lego/ui-lego-column-full
                  (eseq.effects.custom-ui-lego/ui-control-block-medium-s "MOTION" (eseq.effects.custom-ui-lego/ui-accent-blue) 0
                    (h-stack :gap 0.32 :align :start
                      (eseq.effects.custom-ui-lego/ui-lego-knob-s 0 "rate" "rate" 4.8 (eseq.effects.custom-ui-lego/ui-accent-blue) 2)
                      (eseq.effects.custom-ui-lego/ui-lego-knob-s 0 "depth" "depth" 4.8 (eseq.effects.custom-ui-lego/ui-accent-cyan) 2)
                      (eseq.effects.custom-ui-lego/ui-lego-knob-s 0 "mix" "mix" 4.8 (eseq.effects.custom-ui-lego/ui-accent-orange) 2))))))
            "#,
            &manifest,
        )
        .unwrap();
    }

    #[test]
    fn rejects_defsynth_ui_for_effects() {
        let manifest = manifest_with_params(&["mix"]);
        let err = validate_effect_ui_source(
            r#"(defsynth-ui (eseq.effects.custom-ui-lego/ui-lego-knob "mix" "mix" 4.8 (eseq.effects.custom-ui-lego/ui-accent-blue) 2))"#,
            &manifest,
        )
        .unwrap_err();
        assert!(err.contains("(defeffect-ui ...)"));
    }

    #[test]
    fn rejects_unknown_effect_param_refs() {
        let manifest = manifest_with_params(&["mix"]);
        let err = validate_effect_ui_source(
            r#"
            (defeffect-ui
              (eseq.effects.custom-ui-lego/ui-lego-column-full
                (eseq.effects.custom-ui-lego/ui-control-block-medium-s "OUT" (eseq.effects.custom-ui-lego/ui-accent-orange) 0
                  (eseq.effects.custom-ui-lego/ui-lego-knob-s 0 "mx" "mix" 4.8 (eseq.effects.custom-ui-lego/ui-accent-orange) 2))))
            "#,
            &manifest,
        )
        .unwrap_err();
        assert!(err.contains("mx"));
        assert!(err.contains("mix"));
    }

    #[test]
    fn rejects_invented_effect_ui_block_helpers_before_eval() {
        let manifest = manifest_with_params(&["curve", "drive"]);
        let err = validate_effect_ui_source(
            r#"
            (defeffect-ui
              (ui-control-block
                (ui-control-block-header "Curve" "shape" @accent (eseq.effects.custom-ui-lego/ui-accent-violet))
                (ui-control-block-grid
                  (ui-control-block-param curve "Curve" (eseq.effects.custom-ui-lego/ui-lego-knob-s))
                  (ui-control-block-param drive "Drive" (eseq.effects.custom-ui-lego/ui-lego-knob-s)))))
            "#,
            &manifest,
        )
        .unwrap_err();

        assert!(err.contains("invented UI helper `ui-control-block`"));
        assert!(err.contains("ui-control-block-medium-s"));
        assert!(err.contains("ui-lego-knob-s"));
    }

    #[test]
    fn rejects_at_prefixed_ui_pseudo_attributes_before_eval() {
        let manifest = manifest_with_params(&["mix"]);
        let err = validate_effect_ui_source(
            r#"
            (defeffect-ui
              (eseq.effects.custom-ui-lego/ui-lego-column-full
                (eseq.effects.custom-ui-lego/ui-control-block-medium-s "MIX" @accent 0
                  (eseq.effects.custom-ui-lego/ui-lego-knob-s 0 "mix" "mix" 4.8 (eseq.effects.custom-ui-lego/ui-accent-blue) 2))))
            "#,
            &manifest,
        )
        .unwrap_err();

        assert!(err.contains("invalid UI attribute `@accent`"));
        assert!(err.contains("helper arguments are positional"));
    }
}
