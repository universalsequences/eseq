//! The kinds behind the host-less panel harnesses (kind-bindings spec §13
//! stage 8, eseq-0l17.14): [`seed_panel_kinds`] publishes, from the panel
//! dicts a test set, the eseq.kinds instances the factory panels read.

use super::*;
use crate::host_kinds::tests::{get, items};

/// The kinds behind a host-less panel harness (kind-bindings spec §13
/// stage 8, eseq-0l17.14, .82): the panels lay out from eseq.kinds
/// devices and params (eseq.effects.panel-data), so [`seed_panel_kinds`]
/// publishes, from a test's panel description ([`PanelSeed`]), the
/// current track, its instrument and effect devices, their params (with
/// their modulation lanes) and tensors, as the host-kinds tick does;
/// [`seed_app_panels`] publishes them from an `App`. `fields` maps a test
/// dict's handle name (its `:value-field`, a lane's source and depth
/// fields: test-local names, nothing publishes them) to the instance it
/// stands for, so a test drives a value with [`set_panel_param`].
#[derive(Default)]
pub(super) struct PanelKinds {
    pub(super) fields: HashMap<String, eseqlisp::vm::InstanceId>,
    /// A param's legacy modulation and process display fields, by the
    /// param field each became.
    pub(super) display_fields: HashMap<String, (eseqlisp::vm::InstanceId, &'static str)>,
}

/// Map entry `key` of `value`, if set (host_kinds' test `get`).
pub(super) fn dict_value(value: &Value, key: &str) -> Option<Value> {
    Some(get(value, key)).filter(|v| !matches!(v, Value::Nil))
}

/// The items of a list value, none for anything else (host_kinds' test
/// `items`).
pub(super) fn dict_items(value: Option<Value>) -> Vec<Value> {
    value.map(|value| items(&value)).unwrap_or_default()
}

pub(super) fn dict_number(value: &Value, key: &str) -> Option<f64> {
    match dict_value(value, key) {
        Some(Value::Number(n)) => Some(n),
        _ => None,
    }
}

pub(super) fn dict_string(value: &Value, key: &str) -> Option<String> {
    match dict_value(value, key) {
        Some(Value::String(s)) => Some(s),
        _ => None,
    }
}

thread_local! {
    /// The values a host-less harness test seeds for [`seed_panel_kinds`]
    /// to publish as kinds: the dicts' `:value-field` handles, the track
    /// settings (`tp-*`), the p-lock rows, `current-track`. Test-local Rust
    /// state: no Lisp namespace carries it (the SEQ namespace was removed,
    /// eseq-0l17.78/.80). Per test: libtest and nextest run every test on
    /// a thread of its own (even with `--test-threads=1`), and the harness
    /// constructors start from [`seed_values`]. Not cleared by
    /// [`seed_app_panels`], which reads the p-lock seeds a test set first.
    static SEEDS: RefCell<HashMap<String, Value>> = RefCell::new(HashMap::new());
}

/// Replace every seed with `fields` (a harness's starting values).
pub(super) fn seed_values(fields: Vec<(&str, Value)>) {
    SEEDS.with(|seeds| {
        let mut seeds = seeds.borrow_mut();
        seeds.clear();
        seeds.extend(fields.into_iter().map(|(field, value)| (field.to_string(), value)));
    });
}

/// Seed one value (see [`seed_values`]).
pub(super) fn seed_value(field: &str, value: Value) {
    SEEDS.with(|seeds| seeds.borrow_mut().insert(field.to_string(), value));
}

/// What a test seeded under `field`, if anything.
pub(super) fn seeded(field: &str) -> Option<Value> {
    SEEDS.with(|seeds| seeds.borrow().get(field).cloned())
}

/// What a test seeded under handle `field` (see [`seed_values`]).
fn published(_rt: &Runtime, field: &str) -> Option<Value> {
    seeded(field)
}

/// What a test published under the legacy field `dict`'s `key` names.
fn published_via(rt: &Runtime, dict: &Value, key: &str) -> Option<Value> {
    published(rt, &dict_string(dict, key)?)
}

/// A published number (a flag as 0 or 1).
fn published_number(value: Option<Value>) -> Option<f64> {
    match value {
        Some(Value::Number(n)) => Some(n),
        Some(Value::Bool(b)) => Some(f64::from(u8::from(b))),
        _ => None,
    }
}

/// Whether a published flag is on (true, or a number over 0.5).
fn truthy(value: Option<Value>) -> bool {
    published_number(value).is_some_and(|n| n > 0.5)
}

/// The instances list value `value` holds.
pub(super) fn instance_ids(value: Value) -> Vec<eseqlisp::vm::InstanceId> {
    match value {
        Value::List(items) => items
            .iter()
            .filter_map(|item| match &*item.borrow() {
                Value::Instance(id) => Some(*id),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// The instances instance `id`'s list field `field` holds.
pub(super) fn field_ids(
    rt: &Runtime,
    id: eseqlisp::vm::InstanceId,
    field: &str,
) -> Vec<eseqlisp::vm::InstanceId> {
    instance_ids(rt.instance_field(id, field).unwrap_or(Value::Nil))
}

/// Where a param dict of a test's panel description sits on its panel: the
/// main controls (`:params`, `:synth`), a modulation lane's own params
/// (`:mod`), or modulation source `slot`'s settings (`:sources`).
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Placement {
    Main,
    Mod,
    Source(f64),
}

/// Every param dict of a test's device description, with its placement:
/// its params and synth params, the mod params, its modulation sources'
/// settings.
pub(super) fn device_param_dicts(device: &Value) -> Vec<(Value, Placement)> {
    let mut dicts = Vec::new();
    for key in ["params", "synth"] {
        dicts.extend(dict_items(dict_value(device, key)).into_iter().map(|d| (d, Placement::Main)));
    }
    dicts.extend(dict_items(dict_value(device, "mod")).into_iter().map(|d| (d, Placement::Mod)));
    for section in dict_items(dict_value(device, "sources")) {
        let slot = Placement::Source(dict_number(&section, "slot").unwrap_or(0.0));
        dicts.extend(dict_items(dict_value(&section, "params")).into_iter().map(|d| (d, slot)));
        // A source's type param is labelled `type` (its section reads it so).
        dicts.extend(dict_value(&section, "source-param").map(|d| match d {
            Value::Map(map) => {
                let mut map = map.clone();
                map.insert("label".into(), Rc::new(RefCell::new(Value::String("type".into()))));
                (Value::Map(map), slot)
            }
            d => (d, slot),
        }));
    }
    dicts
}

/// A test's panel description (the dicts the panels used to read from
/// `SEQ.instrument-panel`, `SEQ.effects`, `SEQ.midi-effects` and
/// `SEQ.bus-effects`): [`seed_panel_kinds`] publishes the kinds the panels
/// lay out from (eseq.effects.panel-data), as the host kinds do.
pub(super) struct PanelSeed {
    /// The current track's instrument panel, a list of none or one.
    pub(super) instrument_panel: Value,
    /// Its chain effects.
    pub(super) effects: Value,
    pub(super) midi_effects: Value,
    /// Each bus's effects, one list per bus.
    pub(super) bus_effects: Value,
}

impl Default for PanelSeed {
    fn default() -> Self {
        Self {
            instrument_panel: test_list(Vec::new()),
            effects: test_list(Vec::new()),
            midi_effects: test_list(Vec::new()),
            bus_effects: test_list(Vec::new()),
        }
    }
}

/// Register device `did` of `track` (a track or bus instance) and its
/// params from `dicts`.
/// Register device `did` of `track` (a track or bus instance) at chain
/// position `slot` in `role`, with the device fields of `device` (a test's
/// panel or effect description: its name, type, display name, meter,
/// modulators) and its params from `dicts` (placed as their lists put
/// them).
pub(super) fn seed_panel_device(
    rt: &mut Runtime,
    kinds: &mut PanelKinds,
    (track, did, slot, role): (eseqlisp::vm::InstanceId, u64, f64, &str),
    device_dict: &Value,
    dicts: &[(Value, Placement)],
) -> eseqlisp::vm::InstanceId {
    let name = dict_string(device_dict, "name").unwrap_or_default();
    let device = rt
        .register_keyed_instance("eseq.kinds:device", &[track, did])
        .unwrap();
    let parent = if rt
        .instance_kind(track)
        .is_some_and(|kind| kind.ends_with(":bus"))
    {
        "bus"
    } else {
        "track"
    };
    for (field, value) in [
        (parent, Value::Instance(track)),
        ("slot", Value::Number(slot)),
        ("did", Value::Number(did as f64)),
        ("role", Value::String(role.into())),
        ("name", Value::String(name.clone())),
        (
            "type",
            Value::String(dict_string(device_dict, "type").unwrap_or_else(|| name.clone())),
        ),
        ("instrument-name", Value::String(name.clone())),
        (
            "display-name",
            Value::String(dict_string(device_dict, "display-name").unwrap_or(name)),
        ),
        ("meter", dict_value(device_dict, "meter").unwrap_or(Value::Nil)),
        ("builtin", Value::Bool(truthy(dict_value(device_dict, "builtin")))),
        ("enabled", Value::Bool(true)),
        // A running effect (rack slot effects list only those).
        (
            "node-id",
            Value::Number(dict_number(device_dict, "target-node-id").unwrap_or(1.0)),
        ),
    ] {
        set_field(rt, device, field, value);
    }
    let modulators: Vec<_> = dict_items(dict_value(device_dict, "modulators"))
        .iter()
        .enumerate()
        .map(|(index, modulator)| {
            let id = keyed_or_registered(rt, "eseq.kinds:modulator", &[device, index as u64]);
            set_field(rt, id, "device", Value::Instance(device));
            set_field(rt, id, "index", Value::Number(index as f64));
            let slot = dict_number(modulator, "slot").unwrap_or(0.0);
            set_field(rt, id, "slot", Value::Number(slot));
            let label = dict_string(modulator, "label").unwrap_or_default();
            set_field(rt, id, "label", Value::String(label));
            id
        })
        .collect();
    set_field(rt, device, "modulators", instance_list(modulators));
    let indexed: Vec<(usize, &Value, Placement)> = dicts
        .iter()
        .filter_map(|(dict, placement)| {
            dict_number(dict, "idx").map(|idx| (idx as usize, dict, *placement))
        })
        .collect();
    let lanes: Vec<Value> = dicts
        .iter()
        .flat_map(|(dict, _)| dict_items(dict_value(dict, "mod-targets")))
        .collect();
    let count = indexed
        .iter()
        .map(|(idx, ..)| idx + 1)
        .chain(lanes.iter().flat_map(|lane| {
            ["source-idx", "depth-idx"]
                .into_iter()
                .filter_map(|key| dict_number(lane, key).map(|idx| idx as usize + 1))
        }))
        .max()
        .unwrap_or(0);
    let params: Vec<_> = (0..count)
        .map(|index| {
            let param = rt
                .register_keyed_instance("eseq.kinds:param", &[device, index as u64])
                .unwrap();
            set_field(rt, param, "device", Value::Instance(device));
            set_field(rt, param, "index", Value::Number(index as f64));
            param
        })
        .collect();
    // A value the test published under the legacy field wins over the
    // dict's own (the legacy field was what the panels read).
    for &(index, dict, placement) in &indexed {
        let param = params[index];
        seed_param_placement(rt, param, dict, placement);
        let value = published_number(published_via(rt, dict, "value-field"))
            .or_else(|| dict_number(dict, "value"))
            .unwrap_or(0.0);
        for field in ["value", "base", "process-value"] {
            set_field(rt, param, field, Value::Number(value));
        }
        set_mod_value(rt, param, Value::Number(value));
        set_field(rt, param, "mod-scale", Value::Number(1.0));
        for field in ["min", "max"] {
            if let Some(bound) = dict_number(dict, field) {
                set_field(rt, param, field, Value::Number(bound));
            }
        }
        if let Some(field) = dict_string(dict, "value-field") {
            kinds.fields.insert(field, param);
        }
        for (key, kind_field) in [
            ("mod-offset-field", "mod-offset"),
            ("mod-value-field", "mod-value"),
            ("mod-scale-field", "mod-scale"),
            ("process-value-field", "process-value"),
            ("process-clamped-field", "process-clamped"),
        ] {
            if let Some(field) = dict_string(dict, key) {
                kinds.display_fields.insert(field, (param, kind_field));
            }
        }
        if dict_value(dict, "process-mapped") == Some(Value::Bool(true)) {
            set_field(rt, param, "process-mapped", Value::Bool(true));
        }
        let lanes: Vec<_> = dict_items(dict_value(dict, "mod-targets"))
            .iter()
            .enumerate()
            .map(|(lane_index, lane)| {
                let lane_id = rt
                    .register_keyed_instance("eseq.kinds:mod-target", &[param, lane_index as u64])
                    .unwrap();
                set_field(rt, lane_id, "param", Value::Instance(param));
                set_field(rt, lane_id, "index", Value::Number(lane_index as f64));
                let slot = published_number(published_via(rt, lane, "source-value-field"))
                    .or_else(|| dict_number(lane, "source-slot"))
                    .unwrap_or(0.0);
                set_field(rt, lane_id, "slot", Value::Number(slot));
                if let Some(source) = dict_number(lane, "source-idx") {
                    let source = params[source as usize];
                    set_field(rt, lane_id, "source", Value::Instance(source));
                    set_field(rt, source, "value", Value::Number(slot));
                    if let Some(field) = dict_string(lane, "source-value-field") {
                        kinds.fields.insert(field, source);
                    }
                }
                if let Some(depth) = dict_number(lane, "depth-idx") {
                    let depth = params[depth as usize];
                    set_field(rt, lane_id, "depth", Value::Instance(depth));
                    let value = published_number(published_via(rt, lane, "depth-value-field"))
                        .or_else(|| dict_number(lane, "depth"))
                        .unwrap_or(0.0);
                    set_field(rt, depth, "value", Value::Number(value));
                    if let Some(field) = dict_string(lane, "depth-value-field") {
                        kinds.fields.insert(field, depth);
                    }
                }
                for (key, field) in [("depth-min", "depth-min"), ("depth-max", "depth-max")] {
                    if let Some(bound) = dict_number(lane, key) {
                        set_field(rt, lane_id, field, Value::Number(bound));
                    }
                }
                if let Some(unit) = dict_string(lane, "depth-unit") {
                    set_field(rt, lane_id, "unit", Value::String(unit));
                }
                lane_id
            })
            .collect();
        set_field(rt, param, "mod-targets", instance_list(lanes));
    }
    set_field(rt, device, "params", instance_list(params));
    device
}

/// A param dict's descriptor fields where `placement` puts it, as the host
/// kinds push them at registration: its name (a mod param's with its `mod `
/// prefix) and label, `section`, `mod-slot`, `visible`, `type` (a dict's
/// `:boolean`, an option list's enum), `options` (an unresolved reference:
/// `asset-options`), `text`, `unit`, the UI metadata, and
/// `host-modulatable` (`:modulatable` with no lane).
fn seed_param_placement(
    rt: &mut Runtime,
    param: eseqlisp::vm::InstanceId,
    dict: &Value,
    placement: Placement,
) {
    let shown = dict_string(dict, "name").unwrap_or_default();
    let (section, name, mod_slot) = match placement {
        Placement::Main => ("main", shown.clone(), 0.0),
        Placement::Mod => ("mod", format!("mod {shown}"), 0.0),
        Placement::Source(slot) => ("source", shown.clone(), slot),
    };
    let options = dict_value(dict, "options");
    let labels = match &options {
        Some(Value::List(_)) => options.clone(),
        _ => None,
    };
    let kind = match (truthy(dict_value(dict, "boolean")), &labels) {
        (true, _) => "boolean",
        (false, Some(_)) => "enum",
        (false, None) => "continuous",
    };
    let text = dict_string(dict, "text-value").unwrap_or_else(|| {
        let at = dict_number(dict, "value").unwrap_or(0.0).round().max(0.0) as usize;
        match labels.as_ref().map(|labels| dict_items(Some(labels.clone()))) {
            Some(labels) => match labels.get(at) {
                Some(Value::String(label)) => label.clone(),
                _ => String::new(),
            },
            None => String::new(),
        }
    });
    let metadata = |key| Value::String(dict_string(dict, key).unwrap_or_default());
    let lanes = !dict_items(dict_value(dict, "mod-targets")).is_empty();
    let host_modulatable = truthy(dict_value(dict, "modulatable")) && !lanes;
    for (field, value) in [
        ("name", Value::String(name)),
        ("label", Value::String(dict_string(dict, "label").unwrap_or(shown))),
        ("section", Value::String(section.into())),
        ("mod-slot", Value::Number(mod_slot)),
        ("visible", Value::Bool(true)),
        ("type", Value::String(kind.into())),
        ("options", labels.clone().unwrap_or_else(|| test_list(Vec::new()))),
        (
            "asset-options",
            match options {
                Some(map @ Value::Map(_)) => map,
                _ => Value::Nil,
            },
        ),
        ("text", Value::String(text)),
        ("unit", metadata("unit")),
        ("group", metadata("group")),
        ("env", metadata("env")),
        ("role", metadata("role")),
        ("display-name", metadata("display-name")),
        ("host-modulatable", Value::Bool(host_modulatable)),
    ] {
        set_field(rt, param, field, value);
    }
}

/// Mapping `index` of macro `owner` (a `macro`, or with `rack` a
/// `rack-macro`): its `macro-mapping`, keyed (owner, index), with its owner
/// and index set.
pub(super) fn seed_mapping_row(
    rt: &mut Runtime,
    owner: eseqlisp::vm::InstanceId,
    rack: bool,
    index: usize,
) -> eseqlisp::vm::InstanceId {
    let row = rt
        .register_keyed_instance("eseq.kinds:macro-mapping", &[owner, index as u64])
        .unwrap();
    let owner_field = if rack { "rack-macro" } else { "macro" };
    set_field(rt, row, owner_field, Value::Instance(owner));
    set_field(rt, row, "index", Value::Number(index as f64));
    row
}

/// A rack panel dict's macros (`:macros`, their `:mappings` onto the
/// slots' instrument and effect params) as the rack device's
/// rack-macros.
pub(super) fn seed_panel_rack_macros(
    rt: &mut Runtime,
    kinds: &mut PanelKinds,
    inst: &Value,
    rack: eseqlisp::vm::InstanceId,
    slots: &[eseqlisp::vm::InstanceId],
) {
    let macros: Vec<_> = dict_items(dict_value(inst, "macros"))
        .iter()
        .map(|rack_macro| {
            let index = dict_number(rack_macro, "id").unwrap_or(0.0);
            let id = rt
                .register_keyed_instance("eseq.kinds:rack-macro", &[rack, index as u64])
                .unwrap();
            set_field(rt, id, "device", Value::Instance(rack));
            set_field(rt, id, "index", Value::Number(index));
            // Name, value and lock state: the dict's (a value the test
            // published under the legacy field wins), the legacy fields
            // mapped to the rack macro fields that replaced them.
            if let Some(name) = dict_string(rack_macro, "name") {
                set_field(rt, id, "name", Value::String(name));
            }
            let value = match published_via(rt, rack_macro, "value-field") {
                Some(Value::Number(n)) => n,
                _ => dict_number(rack_macro, "value").unwrap_or(0.0),
            };
            let locked = matches!(
                published_via(rt, rack_macro, "plock-active-field"),
                Some(Value::Number(n)) if n > 0.5
            );
            let base = match published_via(rt, rack_macro, "plock-default-field") {
                Some(Value::Number(n)) if locked => n,
                _ => value,
            };
            for (field, value) in [
                ("value", Value::Number(value)),
                ("base", Value::Number(base)),
                ("locked", Value::Bool(locked)),
                ("has-locks", Value::Bool(false)),
            ] {
                set_field(rt, id, field, value);
            }
            for (key, kind_field) in [
                ("value-field", "value"),
                ("plock-active-field", "locked"),
                ("plock-default-field", "base"),
            ] {
                if let Some(field) = dict_string(rack_macro, key) {
                    kinds.display_fields.insert(field, (id, kind_field));
                }
            }
            let mappings: Vec<_> = dict_items(dict_value(rack_macro, "mappings"))
                .iter()
                .enumerate()
                .map(|(position, mapping)| {
                    let mapping_id = seed_mapping_row(rt, id, true, position);
                    let slot = dict_number(mapping, "rack-slot")
                        .and_then(|slot| slots.get(slot as usize).copied());
                    let device = match dict_string(mapping, "kind").as_deref() {
                        Some("rack-slot-instrument") => slot,
                        Some("rack-slot-effect") => slot.and_then(|slot| {
                            let effect_slot = dict_number(mapping, "effect-slot")?;
                            field_ids(rt, slot, "devices").into_iter().find(|&effect| {
                                rt.instance_field(effect, "slot") == Ok(Value::Number(effect_slot))
                            })
                        }),
                        _ => None,
                    };
                    let target = device.and_then(|device| {
                        let idx = dict_number(mapping, "param-idx")? as usize;
                        field_ids(rt, device, "params").get(idx).copied()
                    });
                    if let Some(target) = target {
                        set_field(rt, mapping_id, "target", Value::Instance(target));
                    }
                    mapping_id
                })
                .collect();
            set_field(rt, id, "mappings", instance_list(mappings));
            id
        })
        .collect();
    set_field(rt, rack, "macros", instance_list(macros));
}

/// A rack panel slot dict's strip (gain, pan, base note, voices, mute,
/// solo, the delete-target highlight) as its slot device's display fields
/// (a value the test published under the dict's legacy field wins), the
/// legacy fields mapped to the device fields that replaced them.
fn seed_rack_slot_strip(
    rt: &mut Runtime,
    kinds: &mut PanelKinds,
    slot: &Value,
    device: eseqlisp::vm::InstanceId,
) {
    for (key, field_key, kind_field) in [
        ("gain", "gain-field", "gain-display"),
        ("pan", "pan-field", "pan-display"),
        ("base-note", "base-note-field", "base-note-display"),
        ("max-polyphony", "max-polyphony-field", "voices-display"),
    ] {
        let value = match published_via(rt, slot, field_key) {
            Some(Value::Number(n)) => Some(n),
            _ => dict_number(slot, key),
        };
        if let Some(value) = value {
            set_field(rt, device, kind_field, Value::Number(value));
        }
        if let Some(field) = dict_string(slot, field_key) {
            kinds.display_fields.insert(field, (device, kind_field));
        }
    }
    if let Some(voices) = dict_number(slot, "max-polyphony") {
        set_field(rt, device, "voices", Value::Number(voices));
    }
    for (key, field_key, kind_field) in [
        ("mute", "mute-field", "muted-display"),
        ("solo", "solo-field", "soloed-display"),
    ] {
        let on = match published_number(published_via(rt, slot, field_key)) {
            Some(n) => n > 0.5,
            None => truthy(dict_value(slot, key)),
        };
        set_field(rt, device, kind_field, Value::Bool(on));
        if let Some(field) = dict_string(slot, field_key) {
            kinds.display_fields.insert(field, (device, kind_field));
        }
    }
    let (track, idx) = (dict_number(slot, "track"), dict_number(slot, "idx"));
    if let (Some(track), Some(idx)) = (track, idx) {
        let field = rack_slot_delete_target_field(track as usize, idx as usize);
        let target = truthy(published(rt, &field));
        set_field(rt, device, "delete-target", Value::Bool(target));
        kinds
            .display_fields
            .insert(field, (device, "delete-target"));
    }
}

/// The rack panel's former delete-target field of slot `slot` of `track`
/// (now `device.delete-target`): a test seeds it as a legacy field
/// ([`seed_rack_slot_strip`] maps it).
pub(super) fn rack_slot_delete_target_field(track: usize, slot: usize) -> String {
    format!("rack-slot-delete-target-{track}-{slot}")
}

/// The legacy p-lock lists a test seeded (`track-plocks`, the
/// selected step's lock rows; `track-plock-any`, the params locked on
/// any step; `track-plock-variants`, the variant chips) as the
/// seeded params' `locked` / `base` / `value` / `has-locks`, the track's
/// variants and the step panel's table ([`seed_plock_table`]).
pub(super) fn seed_panel_locks(rt: &mut Runtime, track: eseqlisp::vm::InstanceId) {
    let row_param = |rt: &Runtime, row: &Value| -> Option<eseqlisp::vm::InstanceId> {
        let target = dict_string(row, "target")?;
        let idx = dict_number(row, "param-idx")? as usize;
        let (list, slot) = match target.as_str() {
            "instrument" => ("devices", -1.0),
            "effect" => ("devices", dict_number(row, "slot-idx")?),
            "midi-fx" => ("midi-devices", dict_number(row, "slot-idx")?),
            _ => return None,
        };
        let device = field_ids(rt, track, list)
            .into_iter()
            .find(|&device| rt.instance_field(device, "slot") == Ok(Value::Number(slot)))?;
        field_ids(rt, device, "params").get(idx).copied()
    };
    // The lists say which params are locked: every other one is not.
    let devices: Vec<_> = ["devices", "midi-devices"]
        .into_iter()
        .flat_map(|list| field_ids(rt, track, list))
        .collect();
    for device in devices {
        for param in field_ids(rt, device, "params") {
            set_field(rt, param, "locked", Value::Bool(false));
            set_field(rt, param, "has-locks", Value::Bool(false));
        }
    }
    for row in dict_items(published(rt, "track-plocks")) {
        if let Some(param) = row_param(rt, &row) {
            set_field(rt, param, "locked", Value::Bool(true));
            if let Some(base) = dict_number(&row, "default") {
                set_field(rt, param, "base", Value::Number(base));
            }
            if let Some(value) = dict_number(&row, "value") {
                set_field(rt, param, "value", Value::Number(value));
            }
        }
    }
    for row in dict_items(published(rt, "track-plock-any")) {
        if let Some(param) = row_param(rt, &row) {
            set_field(rt, param, "has-locks", Value::Bool(true));
        }
    }
    seed_rack_locks(
        rt,
        track,
        &dict_items(published(rt, "track-plocks")),
        &dict_items(published(rt, "track-plock-any")),
    );
    // Track-level locks (no param index) at the selected step:
    // track.setting-locks.
    let settings: Vec<_> = dict_items(published(rt, "track-plocks"))
        .iter()
        .filter(|row| dict_value(row, "param-idx").is_none())
        .filter_map(|row| {
            let name = dict_string(row, "target")?;
            // The row's lock value, else what the legacy display field the
            // test published shows, else the default.
            let value = (dict_value(row, "text-value").or_else(|| dict_value(row, "value")))
                .or_else(|| seeded(&format!("tp-{name}")))
                .or_else(|| dict_value(row, "default"))?;
            Some(map_value([("name", Value::String(name)), ("value", value)]))
        })
        .collect();
    set_field(rt, track, "setting-locks", test_list(settings));
    let rows = dict_items(published(rt, "track-plocks"));
    let chips = dict_items(published(rt, "track-plock-variants"));
    seed_plock_table(rt, track, &rows, &chips);
}

/// Register (or reuse) instance `key` of host kind `kind`.
pub(super) fn keyed_or_registered(
    rt: &mut Runtime,
    kind: &str,
    key: &[u64],
) -> eseqlisp::vm::InstanceId {
    match rt.keyed_instance(kind, key) {
        Some(id) => id,
        None => rt.register_keyed_instance(kind, key).unwrap(),
    }
}

/// The step panel's p-lock table as the host kinds push it, from rows and
/// chips in the legacy table's shape (eseq-0l17.74; the dicts
/// `build_track_plocks_value` builds, the chips `kind` def or variant,
/// `label`, `display`, `current`, `color-r/g/b`): `selection.plock-rows`
/// (a `plock-row` per row; no step, param or rack macro: a host-less
/// harness has no device instance at the row's address, so every edit is
/// the table's host command), `selection.plock-variant` (the current chip's
/// label) and `track`'s variants.
pub(super) fn seed_plock_table(
    rt: &mut Runtime,
    track: eseqlisp::vm::InstanceId,
    rows: &[Value],
    chips: &[Value],
) {
    let text = |value: Option<Value>| match value {
        Some(Value::String(text)) => text,
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    };
    let ids: Vec<_> = rows
        .iter()
        .enumerate()
        .map(|(index, row)| {
            let id = keyed_or_registered(rt, "eseq.kinds:plock-row", &[index as u64]);
            let target = dict_string(row, "target").unwrap_or_default();
            let (source, name) = match row {
                Value::Map(map) => plock_row_source_and_name(map),
                _ => ("step", String::new()),
            };
            let domain =
                dict_string(row, "domain").unwrap_or_else(|| plock_entry_domain(&target).into());
            let number = |key| Value::Number(dict_number(row, key).unwrap_or(0.0));
            let options = dict_value(row, "options").unwrap_or_else(|| test_list(Vec::new()));
            let address = PLOCK_ROW_ADDRESS
                .iter()
                .filter_map(|key| Some((*key, dict_value(row, key)?)))
                .collect::<Vec<_>>();
            set_field(rt, id, "index", Value::Number(index as f64));
            set_field(rt, id, "target", Value::String(target));
            set_field(rt, id, "domain", Value::String(domain));
            set_field(rt, id, "source", Value::String(source.to_string()));
            set_field(rt, id, "name", Value::String(name));
            set_field(rt, id, "value", number("value"));
            let shown = dict_value(row, "text-value").or_else(|| dict_value(row, "value"));
            set_field(rt, id, "text", Value::String(text(shown)));
            set_field(rt, id, "default", number("default"));
            let default = dict_value(row, "default-text").or_else(|| dict_value(row, "default"));
            set_field(rt, id, "default-text", Value::String(text(default)));
            set_field(rt, id, "min", number("min"));
            set_field(rt, id, "max", number("max"));
            set_field(rt, id, "options", options);
            set_field(rt, id, "address", map_value(address));
            id
        })
        .collect();
    let selection = kind_singleton_rt(rt, "selection");
    set_field(rt, selection, "plock-rows", instance_list(ids));
    let current = chips
        .iter()
        .find(|chip| dict_value(chip, "current") == Some(Value::Bool(true)))
        .and_then(|chip| dict_string(chip, "label"))
        .unwrap_or_default();
    set_field(rt, selection, "plock-variant", Value::String(current));
    let variants: Vec<_> = chips
        .iter()
        .filter(|chip| dict_string(chip, "kind").as_deref() == Some("variant"))
        .enumerate()
        .map(|(vid, chip)| {
            let id = keyed_or_registered(rt, "eseq.kinds:variant", &[track, vid as u64]);
            let color =
                ["color-r", "color-g", "color-b"].map(|key| dict_number(chip, key).unwrap_or(0.0));
            let label = dict_string(chip, "label").unwrap_or_default();
            let name = dict_string(chip, "display").unwrap_or_else(|| label.clone());
            set_field(rt, id, "track", Value::Instance(track));
            set_field(rt, id, "label", Value::String(label));
            set_field(rt, id, "name", Value::String(name));
            set_field(rt, id, "color", test_rgb(color));
            set_field(
                rt,
                id,
                "current",
                Value::Bool(dict_value(chip, "current") == Some(Value::Bool(true))),
            );
            id
        })
        .collect();
    if !variants.is_empty() {
        set_field(rt, track, "variants", instance_list(variants));
    }
}

/// The current track's settings a test published under their legacy
/// fields (`tp-*`, `fts-options`) as the track's (and the project's)
/// fields, the legacy fields mapped to the ones that replaced them.
fn seed_track_settings(rt: &mut Runtime, kinds: &mut PanelKinds, track: eseqlisp::vm::InstanceId) {
    for (legacy, field) in [
        ("tp-poly", "poly"),
        ("tp-gate", "gate"),
        ("tp-supports-mono-trigger", "supports-mono-trigger"),
        ("tp-max-polyphony", "max-polyphony"),
        ("tp-num-steps", "num-steps"),
        ("tp-swing", "swing"),
        ("tp-voice-priority", "voice-priority"),
        ("tp-mono-trigger", "mono-trigger"),
        ("tp-swing-resolution", "swing-resolution"),
        ("tp-timebase", "timebase"),
        ("tp-fts", "fts"),
        ("tp-accumulator", "accumulator"),
        ("tp-accum-mode", "accum-mode"),
        ("tp-accum-limit", "accum-limit"),
    ] {
        // Only a value of the field's type (a test may publish a legacy
        // placeholder, a 0 for a label).
        let value = match (field, published(rt, legacy)) {
            ("poly" | "gate" | "supports-mono-trigger", Some(Value::Number(n))) => {
                Some(Value::Bool(n > 0.5))
            }
            ("poly" | "gate" | "supports-mono-trigger", Some(Value::Bool(b))) => {
                Some(Value::Bool(b))
            }
            ("max-polyphony" | "num-steps" | "swing" | "accum-limit", Some(Value::Number(n))) => {
                Some(Value::Number(n))
            }
            (
                "voice-priority" | "mono-trigger" | "swing-resolution" | "timebase" | "fts"
                | "accumulator" | "accum-mode",
                Some(Value::String(label)),
            ) => Some(Value::String(label)),
            _ => None,
        };
        if let Some(value) = value {
            set_field(rt, track, field, value);
        }
        kinds
            .display_fields
            .insert(legacy.to_string(), (track, field));
    }
    if let Some(Value::String(label)) = published(rt, "tp-mute-group") {
        let group = label.parse::<f64>().unwrap_or(0.0);
        set_field(rt, track, "mute-group", Value::Number(group));
    }
    if let Some(options) = published(rt, "fts-options") {
        let project = kind_singleton_rt(rt, "project");
        set_field(rt, project, "fts-options", options);
    }
    seed_track_tuning(rt, track);
    // A drum rack edits its selected slot's voices (`tp-is-rack`, its slot
    // `tp-rack-slot-idx`, the voices `tp-max-polyphony`).
    if published(rt, "tp-is-rack") == Some(Value::Bool(true)) {
        let slot = match published(rt, "tp-rack-slot-idx") {
            Some(Value::Number(n)) => n,
            _ => 0.0,
        };
        set_field(rt, track, "rack", Value::Bool(true));
        let selection = kind_singleton_rt(rt, "selection");
        set_field(rt, selection, "rack-slot", Value::Number(slot));
    }
}

/// The seeded legacy scale fields (`tp-tuning-*`) as the track's
/// tuning and its degrees.
fn seed_track_tuning(rt: &mut Runtime, track: eseqlisp::vm::InstanceId) {
    let Some(Value::Bool(on)) = published(rt, "tp-tuning-on") else {
        return;
    };
    let tuning = rt
        .register_keyed_instance("eseq.kinds:tuning", &[track, 0])
        .unwrap();
    set_field(rt, tuning, "track", Value::Instance(track));
    set_field(rt, tuning, "on", Value::Bool(on));
    for (legacy, field) in [("tp-tuning-root", "root"), ("tp-tuning-mode", "mode")] {
        if let Some(Value::String(label)) = published(rt, legacy) {
            set_field(rt, tuning, field, Value::String(label));
        }
    }
    if let Some(Value::Number(percent)) = published(rt, "tp-tuning-morph") {
        set_field(rt, tuning, "morph", Value::Number(percent / 100.0));
    }
    if let Some(Value::Number(period)) = published(rt, "tp-tuning-period") {
        set_field(rt, tuning, "period", Value::Number(period));
    }
    let column = |rt: &Runtime, field: &str| dict_items(published(rt, field));
    let bases = column(rt, "tp-tuning-base");
    let offsets = column(rt, "tp-tuning-offsets");
    let pitches = column(rt, "tp-tuning-pitches");
    let enabled = column(rt, "tp-tuning-enabled");
    let labels = column(rt, "tp-tuning-labels");
    let degrees: Vec<_> = (0..bases.len())
        .map(|index| {
            let degree = rt
                .register_keyed_instance("eseq.kinds:degree", &[tuning, index as u64])
                .unwrap();
            set_field(rt, degree, "tuning", Value::Instance(tuning));
            set_field(rt, degree, "index", Value::Number(index as f64));
            for (field, values) in [
                ("base", &bases),
                ("offset", &offsets),
                ("pitch", &pitches),
                ("enabled", &enabled),
                ("label", &labels),
            ] {
                if let Some(value) = values.get(index) {
                    set_field(rt, degree, field, value.clone());
                }
            }
            degree
        })
        .collect();
    set_field(rt, tuning, "degrees", instance_list(degrees));
    set_field(rt, track, "tuning", Value::Instance(tuning));
}

/// An instrument dict's sampler media (`:buffer`, `:duration`, `:slices`,
/// `:slice-active`, the selection times; a test's published
/// `sampler-playhead` and selection time fields win) as the sampler
/// device's media fields, the legacy fields mapped to them; a modulator's
/// `:phase-field` / `:level-field` too.
fn seed_device_media(
    rt: &mut Runtime,
    kinds: &mut PanelKinds,
    inst: &Value,
    device: eseqlisp::vm::InstanceId,
) {
    if let Some(buffer) = dict_value(inst, "buffer") {
        set_field(rt, device, "sample-buffer", buffer);
    }
    for (key, field) in [
        ("duration", "sample-duration"),
        ("start-time", "start-time"),
        ("end-time", "end-time"),
    ] {
        if let Some(value) = dict_number(inst, key) {
            set_field(rt, device, field, Value::Number(value));
        }
    }
    for key in ["slices", "slice-active"] {
        if let Some(list) = dict_value(inst, key) {
            set_field(rt, device, key, list);
        }
    }
    for (key, field) in [
        ("start-time-field", "start-time"),
        ("end-time-field", "end-time"),
        ("phase-field", "modulator-phase"),
        ("level-field", "modulator-level"),
    ] {
        if let Some(Value::Number(value)) = published_via(rt, inst, key) {
            set_field(rt, device, field, Value::Number(value));
        }
        if let Some(legacy) = dict_string(inst, key) {
            kinds.display_fields.insert(legacy, (device, field));
        }
    }
    if let Some(Value::Number(playhead)) = published(rt, "sampler-playhead") {
        set_field(rt, device, "playhead", Value::Number(playhead));
    }
    kinds
        .display_fields
        .insert("sampler-playhead".to_string(), (device, "playhead"));
}

/// An effect dict's tables (a Filter Table's `:table-*`, a Convolution
/// Reverb's `:ir-name`) as its device's fields, and its response editor
/// session (`:editor`) as the table-editor singleton's.
fn seed_effect_tables(rt: &mut Runtime, fx: &Value, device: eseqlisp::vm::InstanceId) {
    for key in [
        "table-name",
        "table-mode",
        "table-engine",
        "table-data-key",
        "ir-name",
        "ir-category",
        "ir-duration",
        "ir-waveform-key",
    ] {
        if let Some(Value::String(text)) = dict_value(fx, key) {
            set_field(rt, device, key, Value::String(text));
        }
    }
    if let Some(options) = dict_value(fx, "table-options") {
        set_field(rt, device, "table-options", options);
    }
    if let Some(options) = dict_value(fx, "ir-options") {
        set_field(rt, device, "ir-options", options);
    }
    let Some(editor) = dict_value(fx, "editor") else {
        return;
    };
    let session = kind_singleton_rt(rt, "table-editor");
    set_field(rt, session, "device", Value::Instance(device));
    set_field(rt, session, "open", Value::Bool(true));
    for key in [
        "frames",
        "selected-frame",
        "selected-frame-normalized",
        "op-count",
    ] {
        if let Some(value) = dict_number(&editor, key) {
            set_field(rt, session, key, Value::Number(value));
        }
    }
    for key in ["can-undo", "can-redo", "dirty"] {
        let on = dict_value(&editor, key) == Some(Value::Bool(true));
        set_field(rt, session, key, Value::Bool(on));
    }
    if let Some(band) = dict_value(&editor, "band") {
        if let Some(kind) = dict_string(&band, "kind") {
            set_field(rt, session, "band-kind", Value::String(kind));
        }
        for (key, field) in [
            ("freq", "band-freq"),
            ("gain", "band-gain"),
            ("q", "band-q"),
        ] {
            if let Some(value) = dict_number(&band, key) {
                set_field(rt, session, field, Value::Number(value));
            }
        }
    }
}

/// The drum rack rows of the legacy p-lock lists (`rack-macro`,
/// `rack-slot-param`) as the rack's macros' `locked` / `has-locks` and its
/// slots' `strip-locks`.
fn seed_rack_locks(
    rt: &mut Runtime,
    track: eseqlisp::vm::InstanceId,
    plocks: &[Value],
    any: &[Value],
) {
    let Some(rack) = field_ids(rt, track, "devices")
        .into_iter()
        .find(|&device| rt.instance_field(device, "slot") == Ok(Value::Number(-1.0)))
    else {
        return;
    };
    let rows = |list: &[Value], target: &str| -> Vec<(usize, usize)> {
        list.iter()
            .filter(|row| dict_string(row, "target").as_deref() == Some(target))
            .filter_map(|row| {
                let idx = dict_number(row, "param-idx")? as usize;
                let slot = dict_number(row, "slot-idx").unwrap_or(0.0) as usize;
                Some((slot, idx))
            })
            .collect()
    };
    let macros = field_ids(rt, rack, "macros");
    for (_, idx) in rows(plocks, "rack-macro") {
        if let Some(&rm) = macros.get(idx) {
            set_field(rt, rm, "locked", Value::Bool(true));
        }
    }
    for (_, idx) in rows(any, "rack-macro") {
        if let Some(&rm) = macros.get(idx) {
            set_field(rt, rm, "has-locks", Value::Bool(true));
        }
    }
    let slots = field_ids(rt, rack, "devices");
    for (position, &slot) in slots.iter().enumerate() {
        let names: Vec<_> = rows(any, "rack-slot-param")
            .into_iter()
            .filter(|(at, _)| *at == position)
            .filter_map(|(_, idx)| sequencer::sequencer::RackSlotParam::ALL.get(idx))
            .map(|param| Value::String(param.name().to_string()))
            .collect();
        set_field(rt, slot, "strip-locks", test_list(names));
    }
}

/// An instrument dict's key locks (`:key-locks` per param, the locked
/// notes, the key-lock variants and the notes stamped with them) as the
/// instrument device's and its params' fields, and its track's sounding
/// notes (`:active-notes`).
pub(super) fn seed_panel_key_locks(
    rt: &mut Runtime,
    inst: &Value,
    track: eseqlisp::vm::InstanceId,
    device: eseqlisp::vm::InstanceId,
) {
    let Ok(params @ Value::List(_)) = rt.instance_field(device, "params") else {
        return;
    };
    let params = instance_ids(params);
    for (index, rows) in dict_items(dict_value(inst, "key-locks")).iter().enumerate() {
        let rows: Vec<_> = dict_items(Some(rows.clone()))
            .iter()
            .map(|row| {
                test_list(vec![
                    Value::Number(dict_number(row, "note").unwrap_or(0.0)),
                    Value::Number(dict_number(row, "value").unwrap_or(0.0)),
                ])
            })
            .collect();
        if let Some(&param) = params.get(index) {
            set_field(rt, param, "key-locks", test_list(rows));
        }
    }
    set_field(
        rt,
        device,
        "key-locked-notes",
        dict_value(inst, "key-locked-notes").unwrap_or_else(|| test_list(vec![])),
    );
    let stamped = dict_items(dict_value(inst, "key-lock-note-variants"));
    let variants: Vec<_> = dict_items(dict_value(inst, "key-lock-variants"))
        .iter()
        .filter(|chip| dict_string(chip, "kind").as_deref() == Some("variant"))
        .enumerate()
        .map(|(vid, chip)| {
            let label = dict_string(chip, "label").unwrap_or_default();
            let id = rt
                .register_keyed_instance("eseq.kinds:variant", &[device, vid as u64])
                .unwrap();
            let color =
                ["color-r", "color-g", "color-b"].map(|key| dict_number(chip, key).unwrap_or(0.0));
            let notes: Vec<_> = stamped
                .iter()
                .filter(|row| dict_string(row, "label").as_deref() == Some(label.as_str()))
                .filter_map(|row| dict_number(row, "note").map(Value::Number))
                .collect();
            for (field, value) in [
                ("track", Value::Instance(track)),
                ("device", Value::Instance(device)),
                (
                    "name",
                    Value::String(dict_string(chip, "display").unwrap_or(label.clone())),
                ),
                ("label", Value::String(label)),
                ("color", test_rgb(color)),
                ("notes", test_list(notes)),
            ] {
                set_field(rt, id, field, value);
            }
            id
        })
        .collect();
    set_field(rt, device, "variants", instance_list(variants));
    // The notes sounding on the track (`:active-notes`, a harness key of
    // the dict) as `track.active-notes` rows.
    let active = dict_items(dict_value(inst, "active-notes"));
    if !active.is_empty() {
        let rows = active
            .into_iter()
            .map(|note| test_list(vec![note, Value::Number(1.0), Value::Number(0.0)]))
            .collect();
        set_field(rt, track, "active-notes", test_list(rows));
    }
}

/// The kinds behind a host-less panel harness: from `seed` (a test's panel
/// description), the current track, its instrument (a drum rack's slots,
/// their effects and macros) and effect devices, its MIDI effects, each
/// bus's effects, their params with their lanes, the track settings and the
/// p-lock state, as the host kinds publish them.
pub(super) fn seed_panel_kinds(editor: &mut Editor, seed: &PanelSeed) -> PanelKinds {
    let mut kinds = PanelKinds::default();
    let rt = editor.runtime_mut();
    if !has_host_kinds(rt) {
        return kinds;
    }
    let current = match seeded("current-track") {
        Some(Value::Number(n)) => n as usize,
        _ => 0,
    };
    // The harness's own tracks when it publishes them (seed_kind_tracks).
    let mut tracks = project_list(rt, "tracks");
    if tracks.len() <= current {
        tracks = register_kind_range(rt, "eseq.kinds:track", current + 1);
        for (index, &track) in tracks.iter().enumerate() {
            set_field(rt, track, "index", Value::Number(index as f64));
            set_field(rt, track, "tid", Value::Number(index as f64));
            set_field(rt, track, "selected", Value::Bool(index == current));
        }
        let project = kind_singleton_rt(rt, "project");
        set_field(rt, project, "tracks", instance_list(tracks.iter().copied()));
    }
    let selection = kind_singleton_rt(rt, "selection");
    let track = tracks[current];
    set_field(rt, selection, "track", Value::Instance(track));
    set_field(rt, selection, "rack-slot", Value::Number(-1.0));
    let mut devices = Vec::new();
    let instrument = dict_items(Some(seed.instrument_panel.clone())).into_iter().next();
    if let Some(inst) = instrument
        .as_ref()
        .filter(|inst| dict_value(inst, "slots").is_some())
    {
        // A drum rack: its slots, the selected slot's instrument and
        // every slot's effects, and its macros.
        if let Some(tid) = dict_string(inst, "track-id").and_then(|tid| tid.parse::<f64>().ok()) {
            set_field(rt, track, "tid", Value::Number(tid));
        }
        if let Some(name) = dict_string(inst, "name") {
            set_field(rt, track, "name", Value::String(name));
        }
        let selected_slot = dict_number(inst, "selected-slot").unwrap_or(-1.0);
        set_field(rt, selection, "rack-slot", Value::Number(selected_slot));
        let rack = seed_panel_device(rt, &mut kinds, (track, 0, -1.0, "instrument"), inst, &[]);
        let selected = dict_value(inst, "selected-instrument");
        let slots: Vec<_> = dict_items(dict_value(inst, "slots"))
            .iter()
            .map(|slot| {
                let idx = dict_number(slot, "idx").unwrap_or(0.0);
                let selected = selected
                    .as_ref()
                    .filter(|selected| dict_number(selected, "rack-slot") == Some(idx));
                let dicts = selected.map(device_param_dicts).unwrap_or_default();
                let mut description = selected.cloned().unwrap_or_else(|| slot.clone());
                for key in ["name", "type", "display-name"] {
                    if let (Value::Map(map), Some(value)) = (&mut description, dict_value(slot, key)) {
                        map.insert(key.to_string(), Rc::new(RefCell::new(value)));
                    }
                }
                let device = seed_panel_device(
                    rt,
                    &mut kinds,
                    (track, 3000 + idx as u64, idx, "rack-slot"),
                    &description,
                    &dicts,
                );
                set_field(rt, device, "container", Value::Instance(rack));
                let enabled = dict_value(slot, "enabled") != Some(Value::Bool(false));
                set_field(rt, device, "enabled", Value::Bool(enabled));
                if let Some(selected) = selected {
                    seed_device_media(rt, &mut kinds, selected, device);
                }
                let effects: Vec<_> = dict_items(dict_value(slot, "effects"))
                    .iter()
                    .map(|fx| {
                        let effect_slot = dict_number(fx, "slot-idx").unwrap_or(0.0);
                        let did = 4000 + (idx as u64) * 100 + effect_slot as u64;
                        let effect = seed_panel_device(
                            rt,
                            &mut kinds,
                            (track, did, effect_slot, "rack-effect"),
                            fx,
                            &device_param_dicts(fx),
                        );
                        set_field(rt, effect, "container", Value::Instance(device));
                        seed_effect_tables(rt, fx, effect);
                        effect
                    })
                    .collect();
                set_field(rt, device, "devices", instance_list(effects));
                device
            })
            .collect();
        set_field(rt, rack, "devices", instance_list(slots.iter().copied()));
        for (slot, &device) in dict_items(dict_value(inst, "slots")).iter().zip(&slots) {
            seed_rack_slot_strip(rt, &mut kinds, slot, device);
        }
        seed_panel_rack_macros(rt, &mut kinds, inst, rack, &slots);
        devices.push(rack);
    } else if let Some(inst) = instrument.as_ref() {
        let dicts = device_param_dicts(inst);
        let device = seed_panel_device(rt, &mut kinds, (track, 0, -1.0, "instrument"), inst, &dicts);
        let tensors: Vec<_> = dict_items(dict_value(inst, "tensors"))
            .iter()
            .map(|tensor| {
                let index = dict_number(tensor, "idx").unwrap_or(0.0) as u64;
                let id = rt
                    .register_keyed_instance("eseq.kinds:tensor", &[device, index])
                    .unwrap();
                let (rows, cols) = (
                    dict_number(tensor, "rows").unwrap_or(0.0),
                    dict_number(tensor, "cols").unwrap_or(0.0),
                );
                let zeros = vec![Value::Number(0.0); (rows * cols) as usize];
                set_field(rt, id, "device", Value::Instance(device));
                set_field(rt, id, "index", Value::Number(index as f64));
                set_field(rt, id, "rows", Value::Number(rows));
                set_field(rt, id, "cols", Value::Number(cols));
                for key in ["name", "min", "max"] {
                    if let Some(value) = dict_value(tensor, key) {
                        set_field(rt, id, key, value);
                    }
                }
                set_field(rt, id, "values", test_list(zeros.clone()));
                set_field(rt, id, "base", test_list(zeros));
                if let Some(field) = dict_string(tensor, "value-field") {
                    kinds.fields.insert(field, id);
                }
                id
            })
            .collect();
        set_field(rt, device, "tensors", instance_list(tensors));
        seed_panel_key_locks(rt, inst, track, device);
        seed_device_media(rt, &mut kinds, inst, device);
        devices.push(device);
    }
    for (position, fx) in dict_items(Some(seed.effects.clone())).iter().enumerate() {
        let slot = dict_number(fx, "slot-idx").unwrap_or(position as f64);
        let dicts = device_param_dicts(fx);
        let address = (track, 1000 + slot as u64, slot, "effect");
        let device = seed_panel_device(rt, &mut kinds, address, fx, &dicts);
        seed_effect_tables(rt, fx, device);
        devices.push(device);
    }
    set_field(rt, track, "devices", instance_list(devices));
    let midi: Vec<_> = dict_items(Some(seed.midi_effects.clone()))
        .iter()
        .enumerate()
        .map(|(position, fx)| {
            let slot = dict_number(fx, "slot-idx").unwrap_or(position as f64);
            let address = (track, 2000 + slot as u64, slot, "midi-fx");
            seed_panel_device(rt, &mut kinds, address, fx, &device_param_dicts(fx))
        })
        .collect();
    set_field(rt, track, "midi-devices", instance_list(midi));
    // Each bus's effects (one list per bus), on the harness's own buses
    // when it publishes them.
    let bus_effects = dict_items(Some(seed.bus_effects.clone()));
    if bus_effects
        .iter()
        .any(|effects| !dict_items(Some(effects.clone())).is_empty())
    {
        let mut buses = project_list(rt, "buses");
        if buses.len() < bus_effects.len() {
            buses = register_kind_range(rt, "eseq.kinds:bus", bus_effects.len());
            for (index, &bus) in buses.iter().enumerate() {
                set_field(rt, bus, "index", Value::Number(index as f64));
                set_field(rt, bus, "bid", Value::Number(index as f64));
            }
            let project = kind_singleton_rt(rt, "project");
            set_field(rt, project, "buses", instance_list(buses.iter().copied()));
        }
        for (bus, effects) in buses.iter().zip(&bus_effects) {
            let devices: Vec<_> = dict_items(Some(effects.clone()))
                .iter()
                .enumerate()
                .map(|(position, fx)| {
                    let slot = dict_number(fx, "slot-idx").unwrap_or(position as f64);
                    let address = (*bus, 5000 + slot as u64, slot, "bus-effect");
                    let device =
                        seed_panel_device(rt, &mut kinds, address, fx, &device_param_dicts(fx));
                    seed_effect_tables(rt, fx, device);
                    device
                })
                .collect();
            set_field(rt, *bus, "devices", instance_list(devices));
        }
    }
    seed_track_settings(rt, &mut kinds, track);
    seed_panel_locks(rt, track);
    rt.run_reactive_cycle();
    SEEDED_PANEL_FIELDS.with(|fields| {
        let mut fields = fields.borrow_mut();
        for (name, &id) in &kinds.fields {
            fields.insert((id, "value".to_string()), name.clone());
            fields.insert((id, "values".to_string()), name.clone());
        }
        for (name, &(id, kind_field)) in &kinds.display_fields {
            fields.insert((id, kind_field.to_string()), name.clone());
        }
    });
    SEEDED_DISPLAY_FIELDS.with(|fields| {
        let mut fields = fields.borrow_mut();
        for (name, &(id, kind_field)) in &kinds.display_fields {
            fields.insert(name.clone(), (id, kind_field));
        }
        for (name, &id) in &kinds.fields {
            fields.insert(name.clone(), (id, "value"));
        }
    });
    kinds
}

/// The kinds behind a host-less panel harness built on a real `App`: the
/// current track (`track`), its instrument (a drum rack's slots, their
/// effects and macros) and chain effects, its MIDI effects and each bus's
/// effects, their params from the devices' descriptors and their own values
/// (no p-lock: the harness selects none), as the host kinds publish them.
pub(super) fn seed_app_panels(editor: &mut Editor, app: &app::App, track: usize) -> PanelKinds {
    use crate::host_kinds::seed_device_params;
    use sequencer::sequencer::{InstrumentType, RackSlotParam};
    let mut kinds = PanelKinds::default();
    let rt = editor.runtime_mut();
    if !has_host_kinds(rt) {
        return kinds;
    }
    seed_value("current-track", Value::Number(track as f64));
    let mut tracks = project_list(rt, "tracks");
    if tracks.len() <= track {
        tracks = register_kind_range(rt, "eseq.kinds:track", app.tracks.len().max(track + 1));
        let project = kind_singleton_rt(rt, "project");
        set_field(rt, project, "tracks", instance_list(tracks.iter().copied()));
    }
    for (index, &id) in tracks.iter().enumerate() {
        set_field(rt, id, "index", Value::Number(index as f64));
        let tid = app.track_registry.id_at(index).map_or(index as f64, |id| id.0 as f64);
        set_field(rt, id, "tid", Value::Number(tid));
        let name = app.tracks.get(index).cloned().unwrap_or_default();
        set_field(rt, id, "name", Value::String(name));
        set_field(rt, id, "selected", Value::Bool(index == track));
        let seqs = crate::host_kinds::track_sequencers_value(&app.state, index, None);
        set_field(rt, id, "sequencers", seqs);
    }
    let selection = kind_singleton_rt(rt, "selection");
    let track_id = tracks[track];
    set_field(rt, selection, "track", Value::Instance(track_id));
    let state = &app.state;
    // A device of `track_id` (or a bus) with its params from `desc` at the
    // stored values `value`.
    let device = |rt: &mut Runtime,
                      owner: eseqlisp::vm::InstanceId,
                      (did, slot, role, kind): (u64, DeviceSlot, &str, &str),
                      (name, display): (&str, &str),
                      desc: &sequencer::effects::EffectDescriptor,
                      value: &dyn Fn(usize) -> f32| {
        let id = keyed_or_registered(rt, "eseq.kinds:device", &[owner, did]);
        let parent = match role {
            "bus-effect" => "bus",
            _ => "track",
        };
        let meter = match slot {
            DeviceSlot::Instrument => device_meter_value("track", &[("index", track as f64)]),
            DeviceSlot::Effect(at) => device_meter_value(
                "track-effect",
                &[("index", track as f64), ("slot", at as f64)],
            ),
            DeviceSlot::RackSlot(at) => device_meter_value(
                "rack-slot",
                &[("index", track as f64), ("rack-slot", at as f64)],
            ),
            DeviceSlot::RackEffect { rack_slot, slot } => device_meter_value(
                "rack-effect",
                &[
                    ("index", track as f64),
                    ("rack-slot", rack_slot as f64),
                    ("slot", slot as f64),
                ],
            ),
            _ => Value::Nil,
        };
        for (field, value) in [
            (parent, Value::Instance(owner)),
            ("slot", Value::Number(slot.chain_slot() as f64)),
            ("did", Value::Number(did as f64)),
            ("role", Value::String(role.into())),
            ("type", Value::String(kind.into())),
            ("name", Value::String(name.into())),
            ("instrument-name", Value::String(name.into())),
            ("display-name", Value::String(display.into())),
            ("builtin", Value::Bool(sequencer::effects::is_builtin_effect(name))),
            ("enabled", Value::Bool(true)),
            ("node-id", Value::Number(1.0)),
            ("meter", meter),
        ] {
            set_field(rt, id, field, value);
        }
        // A reseed's descriptor may differ (another effect in the slot):
        // fresh params, as the host kinds replace them.
        for param in field_ids(rt, id, "params") {
            rt.drop_instance(param);
        }
        let params = seed_device_params(rt, id, slot, desc);
        let shown = sequencer::instruments::voice_modulator::selected_source_param_indices(
            &desc.params,
            |idx, _| value(idx),
        );
        for (index, &param) in params.iter().enumerate() {
            let pdesc = &desc.params[index];
            let user = Value::Number(f64::from(DeviceSlot::to_user(pdesc, value(index))));
            let text = match &pdesc.kind {
                sequencer::effects::ParamKind::Boolean if value(index) >= 0.5 => "on",
                sequencer::effects::ParamKind::Boolean => "off",
                _ => pdesc.option_label(value(index)).unwrap_or(""),
            };
            let section = rt.instance_field(param, "section").unwrap_or(Value::Nil);
            let visible = match section {
                Value::String(section) if section == "source" => shown.contains(&index),
                Value::String(section) => section != "hidden",
                _ => false,
            };
            for (field, value) in [
                ("value", user.clone()),
                ("base", user.clone()),
                ("mod-value", user.clone()),
                ("process-value", user),
                ("mod-scale", Value::Number(1.0)),
                ("text", Value::String(text.into())),
                ("visible", Value::Bool(visible)),
                ("locked", Value::Bool(false)),
                ("has-locks", Value::Bool(false)),
            ] {
                set_field(rt, param, field, value);
            }
        }
        let modulators: Vec<_> = (desc.instrument_modulators.iter())
            .enumerate()
            .map(|(index, modulator)| {
                let m = keyed_or_registered(rt, "eseq.kinds:modulator", &[id, index as u64]);
                set_field(rt, m, "device", Value::Instance(id));
                set_field(rt, m, "index", Value::Number(index as f64));
                set_field(rt, m, "slot", Value::Number(modulator.slot as f64));
                set_field(rt, m, "label", Value::String(modulator.label.clone()));
                set_field(rt, m, "ext", Value::Number(modulator.ext.unwrap_or(0) as f64));
                m
            })
            .collect();
        set_field(rt, id, "modulators", instance_list(modulators));
        id
    };
    let mut chain = Vec::new();
    let instrument_type = app.graph.track_instrument_types.get(track).copied();
    if instrument_type == Some(InstrumentType::Rack) {
        // Slot `enabled` resolved through the playing scene (rig spec §3.2).
        let rack = state.resolved_live_rack_track(track).expect("a rack");
        let display = instrument_panel_display_name(app, track);
        let empty = sequencer::effects::EffectDescriptor::empty_custom_slot();
        let rack_id = device(
            rt,
            track_id,
            (0, DeviceSlot::Instrument, "instrument", "rack"),
            (&app.tracks[track], &display),
            &empty,
            &|_| 0.0,
        );
        let selected = app.selected_rack_slot_index_for_rack(track, &rack);
        set_field(rt, selection, "rack-slot", Value::Number(selected.map_or(-1.0, |s| s as f64)));
        let mut slots = Vec::new();
        for (idx, slot) in rack.slots.iter().enumerate() {
            let raw = rack_slot_raw_name(app, idx, slot);
            let desc = app.rack_slot_descriptor(slot).cloned().unwrap_or_else(|| empty.clone());
            let kind = instrument_type_label(slot.instrument_type);
            let sd = device(
                rt,
                track_id,
                (3000 + idx as u64, DeviceSlot::RackSlot(idx), "rack-slot", kind),
                (&raw, &instrument_display_name(&raw)),
                &desc,
                &|i| {
                    let default = desc.params.get(i).map_or(0.0, |p| p.default);
                    rack_slot_instrument_param_display(&rack, idx, slot, default, i, None).0
                },
            );
            set_field(rt, sd, "container", Value::Instance(rack_id));
            set_field(rt, sd, "enabled", Value::Bool(slot.enabled));
            set_field(rt, sd, "voices", Value::Number(slot.max_polyphony as f64));
            for (param, field) in [
                (RackSlotParam::BaseNote, "base-note-display"),
                (RackSlotParam::Gain, "gain-display"),
                (RackSlotParam::Pan, "pan-display"),
                (RackSlotParam::MaxPolyphony, "voices-display"),
            ] {
                let shown = rack_slot_control_value(&rack, idx, slot, param, None);
                set_field(rt, sd, field, Value::Number(f64::from(shown)));
            }
            for (param, field) in [
                (RackSlotParam::Mute, "muted-display"),
                (RackSlotParam::Solo, "soloed-display"),
            ] {
                let shown = rack_slot_control_value(&rack, idx, slot, param, None);
                set_field(rt, sd, field, Value::Bool(shown > 0.5));
            }
            // As the host's rack macro sync pushes it.
            set_field(rt, sd, "strip-macros", crate::host_kinds::strip_macros(&rack, idx));
            let effects: Vec<_> = (slot.effect_descriptors.iter())
                .zip(&slot.effect_slots)
                .enumerate()
                .filter(|(_, (desc, effect))| !desc.name.is_empty() && effect.node_id != 0)
                .map(|(at, (desc, effect))| {
                    let fx = device(
                        rt,
                        track_id,
                        (
                            4000 + (idx as u64) * 100 + at as u64,
                            DeviceSlot::RackEffect { rack_slot: idx, slot: at },
                            "rack-effect",
                            &desc.name,
                        ),
                        (&desc.name, &desc.name),
                        desc,
                        &|i| {
                            let default = desc.params.get(i).map_or(0.0, |p| p.default);
                            super::rack_panel::rack_effect_param_display(
                                &rack, idx, at, effect, default, i, None,
                            )
                            .0
                        },
                    );
                    set_field(rt, fx, "container", Value::Instance(sd));
                    fx
                })
                .collect();
            set_field(rt, sd, "devices", instance_list(effects));
            slots.push(sd);
        }
        set_field(rt, rack_id, "devices", instance_list(slots.iter().copied()));
        let macros: Vec<_> = (rack.macros.iter())
            .enumerate()
            .map(|(index, rack_macro)| {
                let id = keyed_or_registered(rt, "eseq.kinds:rack-macro", &[rack_id, index as u64]);
                set_field(rt, id, "device", Value::Instance(rack_id));
                set_field(rt, id, "index", Value::Number(index as f64));
                set_field(rt, id, "name", Value::String(rack_macro.name.clone()));
                let value = Value::Number(f64::from(rack_macro.value));
                set_field(rt, id, "value", value.clone());
                set_field(rt, id, "base", value);
                set_field(rt, id, "locked", Value::Bool(false));
                set_field(rt, id, "has-locks", Value::Bool(false));
                let mappings: Vec<_> = (rack_macro.mappings.iter())
                    .enumerate()
                    .map(|(position, mapping)| {
                        let row = seed_mapping_row(rt, id, true, position);
                        let target = match &mapping.target {
                            sequencer::sequencer::RackMacroTarget::SlotInstrumentParam {
                                slot,
                                param_index,
                                ..
                            } => slots.get(*slot).and_then(|sd| {
                                field_ids(rt, *sd, "params").get(*param_index).copied()
                            }),
                            sequencer::sequencer::RackMacroTarget::SlotEffectParam {
                                slot,
                                effect_slot,
                                param_index,
                                ..
                            } => slots.get(*slot).and_then(|sd| {
                                let effect = field_ids(rt, *sd, "devices").into_iter().find(|fx| {
                                    rt.instance_field(*fx, "slot")
                                        == Ok(Value::Number(*effect_slot as f64))
                                })?;
                                field_ids(rt, effect, "params").get(*param_index).copied()
                            }),
                            _ => None,
                        };
                        if let Some(target) = target {
                            set_field(rt, row, "target", Value::Instance(target));
                        }
                        row
                    })
                    .collect();
                set_field(rt, id, "mappings", instance_list(mappings));
                id
            })
            .collect();
        set_field(rt, rack_id, "macros", instance_list(macros));
        chain.push(rack_id);
    } else if let (Some(kind), Some(desc)) =
        (instrument_type, app.graph.instrument_descriptors.get(track))
    {
        let slot = &state.pattern.instrument_slots[track];
        let name = instrument_panel_name(app, track);
        let id = device(
            rt,
            track_id,
            (0, DeviceSlot::Instrument, "instrument", instrument_type_label(kind)),
            (&name, &instrument_panel_display_name(app, track)),
            desc,
            &|i| slot.defaults.get(i),
        );
        chain.push(id);
    }
    if let Some(descs) = app.graph.effect_descriptors.get(track) {
        for (at, desc) in descs.iter().enumerate().filter(|(_, d)| !d.name.is_empty()) {
            let slot = state.pattern.effect_chains.get(track).and_then(|chain| chain.get(at));
            let default = |i: usize| desc.params.get(i).map_or(0.0, |p| p.default);
            let id = device(
                rt,
                track_id,
                (1000 + at as u64, DeviceSlot::Effect(at), "effect", &desc.name),
                (&desc.name, &desc.name),
                desc,
                &|i| match slot {
                    Some(slot) if i < slot.num_params.load(Ordering::Relaxed) as usize => {
                        slot.defaults.get(i)
                    }
                    _ => default(i),
                },
            );
            chain.push(id);
        }
    }
    set_field(rt, track_id, "devices", instance_list(chain));
    let library = sequencer::lisp_host::load_midi_fx_descriptors();
    let midi_chain = state.pattern.track_params[track].midi_fx_chain();
    let midi: Vec<_> = midi_fx_device_chain(&midi_chain, &library)
        .into_iter()
        .map(|(at, desc)| {
            let slot = state.pattern.midi_fx_slots.get(track).and_then(|s| s.get(at));
            device(
                rt,
                track_id,
                (2000 + at as u64, DeviceSlot::MidiFx(at), "midi-fx", &desc.name),
                (&desc.name, &desc.name),
                desc,
                &|i| slot.map_or(0.0, |slot| slot.defaults.get(i)),
            )
        })
        .collect();
    set_field(rt, track_id, "midi-devices", instance_list(midi));
    if !app.buses.is_empty() {
        let mut buses = project_list(rt, "buses");
        if buses.len() < app.buses.len() {
            buses = register_kind_range(rt, "eseq.kinds:bus", app.buses.len());
            let project = kind_singleton_rt(rt, "project");
            set_field(rt, project, "buses", instance_list(buses.iter().copied()));
        }
        for (index, (bus, channel)) in buses.iter().zip(&app.buses).enumerate() {
            set_field(rt, *bus, "index", Value::Number(index as f64));
            set_field(rt, *bus, "bid", Value::Number(channel.id.0 as f64));
            let devices: Vec<_> = (channel.effect_descriptors.iter())
                .enumerate()
                .filter(|(_, d)| !d.name.is_empty())
                .map(|(at, desc)| {
                    let slot = channel.effect_slots.get(at);
                    let id = device(
                        rt,
                        *bus,
                        (5000 + at as u64, DeviceSlot::BusEffect(at), "bus-effect", &desc.name),
                        (&desc.name, &desc.name),
                        desc,
                        &|i| slot.and_then(|slot| slot.defaults.get(i).copied()).unwrap_or(0.0),
                    );
                    if let Some(slot) = slot {
                        seed_node_tables(rt, id, &desc.name, slot.node_id as i32);
                    }
                    id
                })
                .collect();
            set_field(rt, *bus, "devices", instance_list(devices));
        }
    }
    seed_track_settings(rt, &mut kinds, track_id);
    seed_panel_locks(rt, track_id);
    rt.run_reactive_cycle();
    kinds
}

/// Effect device `id`'s graph node and its table fields (a Filter
/// Table's, a Convolution Reverb's IR), from the node's registries as the
/// host kinds read them.
fn seed_node_tables(rt: &mut Runtime, id: eseqlisp::vm::InstanceId, name: &str, node: i32) {
    set_field(rt, id, "node-id", Value::Number(f64::from(node)));
    if !EffectTableFields::applies(name) {
        return;
    }
    let fields = EffectTableFields::of(name, node);
    for (key, value) in [
        ("table-name", &fields.name),
        ("table-mode", &fields.mode),
        ("table-engine", &fields.engine),
        ("table-data-key", &fields.data_key),
        ("ir-name", &fields.ir_name),
        ("ir-category", &fields.ir_category),
        ("ir-duration", &fields.ir_duration),
        ("ir-waveform-key", &fields.ir_waveform_key),
    ] {
        set_field(rt, id, key, Value::String(value.clone().unwrap_or_default()));
    }
}

/// The legacy value field a control's binding stands for: a seeded
/// param's (or tensor's) `#'` binding names the `:value-field` it
/// replaced ([`seed_panel_kinds`]); a legacy ref names its own field.
pub(super) fn bound_field(value: Option<&Value>) -> Option<String> {
    let Some(Value::ReactiveRef {
        namespace, field, ..
    }) = value
    else {
        return None;
    };
    match namespace.strip_prefix("%instance/") {
        Some(id) => {
            let id: eseqlisp::vm::InstanceId = id.parse().ok()?;
            SEEDED_PANEL_FIELDS.with(|fields| fields.borrow().get(&(id, field.clone())).cloned())
        }
        None => Some(field.clone()),
    }
}

thread_local! {
    /// [`seed_panel_kinds`]'s instances by the legacy field each
    /// replaced (the test's own thread: nextest runs one per process).
    static SEEDED_PANEL_FIELDS: RefCell<HashMap<(eseqlisp::vm::InstanceId, String), String>> =
        RefCell::new(HashMap::new());
    /// Every legacy field [`seed_panel_kinds`] replaced, by the instance
    /// field that replaced it.
    static SEEDED_DISPLAY_FIELDS: RefCell<HashMap<String, (eseqlisp::vm::InstanceId, &'static str)>> =
        RefCell::new(HashMap::new());
}

/// Push the instance field that replaced legacy field `field` (a value,
/// modulation or process display field; [`seed_panel_kinds`]), as the
/// host-kinds tick does. A value sets the param's base too.
/// A field nothing seeded (set before the panels were seeded) is still
/// the test's own seed ([`seed_value`]), which seeding reads from the dicts.
pub(super) fn set_seeded_field(editor: &mut Editor, field: &str, value: Value) {
    let Some((id, kind_field)) =
        SEEDED_DISPLAY_FIELDS.with(|fields| fields.borrow().get(field).copied())
    else {
        seed_value(field, value);
        return;
    };
    let rt = editor.runtime_mut();
    let value = match (kind_field, value) {
        (
            "process-clamped" | "locked" | "muted-display" | "soloed-display" | "delete-target",
            Value::Number(n),
        ) => Value::Bool(n > 0.5),
        (_, value) => value,
    };
    match kind_field {
        "mod-value" => set_mod_value(rt, id, value),
        "value" => {
            set_field(rt, id, "value", value.clone());
            set_field(rt, id, "base", value.clone());
            set_mod_value(rt, id, value);
        }
        _ => set_field(rt, id, kind_field, value),
    }
    rt.run_reactive_cycle();
}

/// The instance and field a control's `#'` binding reads, if it binds an
/// instance field.
pub(super) fn bound_instance(value: Option<&Value>) -> Option<(eseqlisp::vm::InstanceId, String)> {
    let Some(Value::ReactiveRef {
        namespace, field, ..
    }) = value
    else {
        return None;
    };
    let id = namespace.strip_prefix("%instance/")?.parse().ok()?;
    Some((id, field.clone()))
}

/// An enum param's `text` follows its value (clamped into its options), as
/// the host-kinds tick derives it.
fn set_enum_text(rt: &mut Runtime, id: eseqlisp::vm::InstanceId, value: &Value) {
    let (Ok(Value::String(kind)), Value::Number(n)) = (rt.instance_field(id, "type"), value) else {
        return;
    };
    if kind != "enum" {
        return;
    }
    let labels = dict_items(rt.instance_field(id, "options").ok());
    if labels.is_empty() {
        return;
    }
    let at = (n.round().max(0.0) as usize).min(labels.len() - 1);
    if let Value::String(label) = &labels[at] {
        set_field(rt, id, "text", Value::String(label.clone()));
    }
}

/// Whether a control's value binds a device's base note (the panel's
/// base-note row, which edits through `set-instrument-base-note`).
pub(super) fn binds_base_note(value: Option<&Value>) -> bool {
    bound_instance(value).is_some_and(|(_, field)| field == "base-note-display")
}

/// The base-note controls among `controls` (the panel's base-note row, a
/// surface's own note picker): each sets the base note
/// (`set-instrument-base-note`), never a param; how many there are.
pub(super) fn check_base_note_controls(
    editor: &mut Editor,
    controls: &[&eseqlisp::layout::LayoutNode],
    context: &str,
) -> usize {
    let base: Vec<_> = (controls.iter())
        .filter(|control| binds_base_note(control.props.get("value")))
        .collect();
    for control in &base {
        editor
            .runtime_mut()
            .register_native("seq-has-selection?", |_args, _ctx| Ok(Value::Bool(false)));
        editor.drain_host_commands();
        let on_change = control.props["on-change"].clone();
        editor.runtime_mut().invoke(on_change, vec![Value::Number(3.0)]).unwrap();
        let commands = editor.drain_host_commands();
        assert!(
            commands.iter().any(|command| matches!(command,
                eseqlisp::host::HostCommand::Custom { name, .. } if name == "set-instrument-base-note")),
            "{context}: the base-note control sets the base note: {commands:?}"
        );
    }
    base.len()
}

/// Push param `id`'s value (its base and modulated value too), as the
/// host-kinds tick does.
pub(super) fn set_param_value(editor: &mut Editor, id: eseqlisp::vm::InstanceId, value: Value) {
    let rt = editor.runtime_mut();
    for name in ["value", "base"] {
        set_field(rt, id, name, value.clone());
    }
    set_mod_value(rt, id, value);
    rt.run_reactive_cycle();
}

/// Param `idx` of the seeded current track's device at chain position
/// `slot` (-1: the instrument; [`seed_panel_kinds`]).
pub(super) fn seeded_param(editor: &Editor, slot: f64, idx: usize) -> eseqlisp::vm::InstanceId {
    let rt = editor.runtime();
    let selection = kind_singleton_rt(rt, "selection");
    let Ok(Value::Instance(track)) = rt.instance_field(selection, "track") else {
        panic!("no seeded track");
    };
    let device = field_ids(rt, track, "devices")
        .into_iter()
        .find(|&device| rt.instance_field(device, "slot") == Ok(Value::Number(slot)))
        .unwrap_or_else(|| panic!("no seeded device at slot {slot}"));
    field_ids(rt, device, "params")[idx]
}

/// Param `idx` of rack slot `slot` of the seeded current track's drum
/// rack ([`seed_panel_kinds`]).
pub(super) fn seeded_rack_slot_param(
    editor: &Editor,
    slot: usize,
    idx: usize,
) -> eseqlisp::vm::InstanceId {
    let rt = editor.runtime();
    let ids = |id, field: &str| field_ids(rt, id, field);
    let selection = kind_singleton_rt(rt, "selection");
    let Ok(Value::Instance(track)) = rt.instance_field(selection, "track") else {
        panic!("no seeded track");
    };
    let rack = ids(track, "devices")[0];
    ids(ids(rack, "devices")[slot], "params")[idx]
}

/// Push `field` of a seeded instance as the host-kinds tick does.
pub(super) fn push_seeded(
    editor: &mut Editor,
    id: eseqlisp::vm::InstanceId,
    field: &str,
    value: Value,
) {
    let rt = editor.runtime_mut();
    set_field(rt, id, field, value);
    rt.run_reactive_cycle();
}

/// Write the source a binding reads: an instance field (pushed as the
/// host-kinds tick does) or a legacy reactive field.
pub(super) fn set_binding_source(editor: &mut Editor, namespace: &str, field: &str, value: Value) {
    let rt = editor.runtime_mut();
    match namespace
        .strip_prefix("%instance/")
        .and_then(|id| id.parse().ok())
    {
        Some(id) => {
            set_field(rt, id, field, value);
            rt.run_reactive_cycle();
        }
        None => {
            rt.set_reactive(namespace, field, value);
        }
    }
}

/// Push `kind_field` of the param that replaced legacy value field
/// `field` ([`seed_panel_kinds`]), as the host-kinds tick does.
pub(super) fn set_panel_param_field(
    editor: &mut Editor,
    kinds: &PanelKinds,
    field: &str,
    kind_field: &str,
    value: Value,
) {
    let id = *kinds
        .fields
        .get(field)
        .unwrap_or_else(|| panic!("no seeded param for {field}"));
    let rt = editor.runtime_mut();
    set_field(rt, id, kind_field, value);
    rt.run_reactive_cycle();
}

/// Drive the param (or lane source or depth) that replaced legacy value
/// field `field` ([`seed_panel_kinds`]), as the host-kinds tick does.
pub(super) fn set_panel_param(editor: &mut Editor, kinds: &PanelKinds, field: &str, value: Value) {
    let id = *kinds
        .fields
        .get(field)
        .unwrap_or_else(|| panic!("no seeded param for {field}"));
    let rt = editor.runtime_mut();
    let tensor = rt
        .instance_kind(id)
        .is_some_and(|kind| kind.ends_with(":tensor"));
    if tensor {
        set_field(rt, id, "values", value.clone());
        set_field(rt, id, "base", value);
    } else {
        for name in ["value", "base"] {
            set_field(rt, id, name, value.clone());
        }
        set_mod_value(rt, id, value);
    }
    rt.run_reactive_cycle();
}

/// Param `id`'s modulated value and its ratio form (`mod-ratio`: / 100 for
/// a percent param), as the host-kinds tick pushes them.
fn set_mod_value(rt: &mut Runtime, id: eseqlisp::vm::InstanceId, value: Value) {
    set_enum_text(rt, id, &value);
    let percent = matches!(rt.instance_field(id, "percent"), Ok(Value::Bool(true)));
    let ratio = match (&value, percent) {
        (Value::Number(n), true) => Value::Number(n / 100.0),
        _ => value.clone(),
    };
    set_field(rt, id, "mod-value", value);
    set_field(rt, id, "mod-ratio", ratio);
}
