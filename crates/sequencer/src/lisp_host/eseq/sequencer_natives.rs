/*!
The registration hub for the scheduler-side sequencing natives.

`register_sequencer_natives` (and the `_with_accumulators` variant) installs
the bulk of what a scratch-buffer or scheduler script can call: step editing
and querying (`seq-toggle-step`, `seq-step-on`/`-off`, `seq-plock-*`,
`seq-track-steps`, `seq-emit`, ...), `def-sequencer` (dispatching to
`graph_manifest` when a `def-node` sub-form makes it graph-mode),
accumulator emission (`acc-emit`, `acc-chord`, `acc-set-*`/`acc-add-*`
param natives), MIDI-FX scripting (`fx-*`, bodies in `midi_fx`), generator
tick natives (`gen-tick`, `gen-beat`, `gen-rand`, ...), and the `neural-*`
authoring natives (arg parsing in `neural_natives`). The `__register-*`
natives are the internal hooks `def-accumulator`/`def-midi-fx`/
`def-sequencer` expand into.
*/

use super::super::*;

/// Reactive namespace injected for `defscene` slot reads. History replay
/// re-dirties readers through this same namespace, so it is shared rather
/// than restated at each invalidation site.
pub const SCENE_SLOT_REACTIVE_NAMESPACE: &str = "__scene-slot";

pub const DEF_SEQUENCER_SIGNATURE: &str =
    "(def-sequencer name :resolution timebase :res timebase :tick callback :tick-source source :init callback :requires (module ...) :before-steps bool :shape shape :energy-decay amount :reset-every duration :seed-on-reset amount :max-poly count :max-poly-selection mode :duration duration :dur duration :swing amount ...)";
pub const DEF_SEQUENCER_DOCS: &str =
    "Define a self-clocked Lisp generator with :tick, or a graph sequencer with :shape and graph forms. :resolution/:res select the timebase; :tick-source is the internal prebuilt-source path; :init is reserved for generator initialization; :requires lists module names the tick body calls into, imported by the scheduler VM before compiling the shipped tick. :before-steps true ticks the generator before each chunk's step sequencer instead of after it, so a `seq-emit :lock` hold that starts on a boundary covers the steps on that boundary; such a generator cannot read this chunk's step outputs, and step or generator hits on its :trigger track open its gate a boundary late. A graph gating it overrides :before-steps (its locks are then refused).";
pub const DEF_SEQUENCER_KEYWORDS: &[&str] = &[
    ":resolution", ":res", ":tick", ":tick-source", ":init", ":requires", ":before-steps", ":shape", ":energy-decay", ":reset-every",
    ":seed-on-reset", ":max-poly", ":max-poly-selection", ":duration", ":dur", ":swing",
];
pub const SEQ_EMIT_SIGNATURE: &str =
    "(seq-emit :track t :at offset :vel v :note n :dur beats :speed ratio :pan amount :chop count :chord (...) :quantize grid :params (label value ...) :lock bool)";
pub const SEQ_EMIT_DOCS: &str =
    "Emit an event from a generator :tick at a musical offset; the engine resolves timing to samples. Long and abbreviated parameter names are both accepted. :params is a flat list of macro-editor labels and values (\"instrument:cutoff\" 5535 \"fx2:filterbank:freq\" 0.8), in each parameter's own units; they apply to this hit only, resolved by name on the destination track when it lands (unknown names are skipped). :lock true plays no note: it holds :params on :track from :at for :dur beats, and every hit another source plays there in that window takes them (a hit's own :params still win).";
pub const SEQ_EMIT_KEYWORDS: &[&str] = &[
    ":track", ":at", ":vel", ":velocity", ":note", ":transpose", ":trn", ":dur",
    ":duration", ":speed", ":spd", ":pan", ":chop", ":chp", ":chord", ":quantize", ":q", ":params", ":lock",
];
pub const SEQ_EMIT_CONTROL_SIGNATURE: &str =
    "(seq-emit-control :op \"mute\"|\"solo\" :track idx | :group \"name\" :at offset-beats :dur beats)";
pub const SEQ_EMIT_CONTROL_DOCS: &str =
    "Emit a timed mixer-control hold from a generator :tick: the target track or group is \
     muted/soloed from :at for :dur beats. Targets are validated when the hold is applied; \
     an unknown track or group reports a host error and applies nothing.";
pub const SEQ_EMIT_CONTROL_KEYWORDS: &[&str] = &[":op", ":track", ":group", ":at", ":dur"];
pub const SEQ_EMIT_SLICE_SIGNATURE: &str =
    "(seq-emit-slice :track t :clip id :at offset-beats :offset frames :len frames :dur beats :rate ratio :pitch semitones :gain g :fade ms | (in-ms out-ms) :combo c :voice key)";
pub const SEQ_EMIT_SLICE_DOCS: &str =
    "Emit a slice of an audio clip from a generator :tick: :track's player starts it on the exact sample :at lands on, with no sampler. :clip is one of the track's clips (audio-clip-create / audio-clip-ensure); its source must be loaded (audio-clip-preload). :offset is where the slice starts, in source frames from the clip's start (default 0); :len is its length in source frames (default: to the clip's end). :dur caps how long it sounds, in beats. :rate is the playback speed (1 = the source's own, negative = backwards from the slice's end) and :pitch transposes in semitones; both repitch, neither time-stretches. :gain is linear. :fade is the fade at each edge in milliseconds (default 2), or a list (in out); 0 is a hard cut. Slices overlap freely, up to 16 per track. With :combo (a combo's id or name, combo-ensure) the slice plays on a voice of the project's voice pool instead of on :track, which then only names the clip's owner: the chop :voice names (a keyword, string or number; default: the clip) claims a hidden pool track of its own, routed into the combo's submix bus, so each chop of a combo has its own mixer strip (combo-voice-set!). More of the same chop plays on the voice it has. A one-shot's voice returns to the pool when it ends; with every voice busy the oldest (or quietest, voice-pool-ensure :steal) one-shot is cut and its voice taken; voices held with combo-hold are never taken.";
pub const SEQ_EMIT_SLICE_KEYWORDS: &[&str] = &[
    ":track", ":clip", ":at", ":offset", ":len", ":dur", ":rate", ":pitch", ":gain", ":fade", ":combo", ":voice",
];

/// Install the `defscene` lowering targets (`__defscene-register`,
/// `__defscene-resolve`, `__defscene-set`) that `compiler.rs` emits for a
/// scene-slot declaration, bare read, and `set!`.
///
/// Every VM that can evaluate user source needs these: the scratch/scheduler
/// runtimes get them through `register_sequencer_natives_with_accumulators`,
/// and the UI runtime — the primary consumer, since panels read and `set!`
/// slots — registers them directly in `ui::natives::init_runtime`. The
/// declaration table is per-runtime (it only caches defaults); the values
/// themselves live in the shared `SequencerState` pattern store.
pub fn register_scene_slot_natives(
    runtime: &mut Runtime,
    state: Arc<crate::sequencer::SequencerState>,
) {
    register_scene_slot_natives_with_snapshot(runtime, state, None, false);
}

/// Register scene-slot writes for the UI authoring VM. Writes still land
/// synchronously so a handler can read its own `set!`, while an explicit host
/// command carries the stable target and before/after values into App history.
pub fn register_scene_slot_authoring_natives(
    runtime: &mut Runtime,
    state: Arc<crate::sequencer::SequencerState>,
) {
    register_scene_slot_natives_with_snapshot(runtime, state, None, true);
}

pub(in crate::lisp_host) fn register_scene_slot_natives_with_snapshot(
    runtime: &mut Runtime,
    state: Arc<crate::sequencer::SequencerState>,
    scheduler_slots: Option<SharedSceneSlotSnapshot>,
    record_history: bool,
) {
    register_instance_document_natives(
        runtime,
        Arc::clone(&state),
        scheduler_slots.clone(),
        record_history,
    );
    let declarations = Arc::new(Mutex::new(BTreeMap::<
        String,
        crate::process::ProcessLiteral,
    >::new()));

    let declarations_for_register = Arc::clone(&declarations);
    let state_for_register = Arc::clone(&state);
    runtime.register_native("__defscene-register", move |args, _ctx| {
        let [EValue::String(name), default] = args.as_slice() else {
            return Err("defscene expects a symbol name and default value".to_string());
        };
        let literal = crate::process::ProcessLiteral::from_value(default)
            .map_err(|error| format!("scene slot '{}': {}", name, error))?;
        crate::sequencer::SceneSlotStore::validate_literal(name, &literal)?;
        declarations_for_register
            .lock()
            .map_err(|_| "failed to lock scene-slot declarations".to_string())?
            .insert(name.clone(), literal.clone());
        // Cross-VM publish: a scheduler runtime compiling a shipped tick
        // resolves declarations it never evaluated through this table.
        state_for_register.publish_scene_slot_declaration(name.clone(), literal);
        Ok(default.clone())
    });

    let declarations_for_scenes = Arc::clone(&declarations);
    let state_for_scenes = Arc::clone(&state);
    runtime.register_native_with_docs(
        "scenes",
        "(scenes)",
        "List project patterns, declared scene slots, and their resolved or overridden values.",
        move |args, _ctx| {
            if !args.is_empty() {
                return Err("scenes expects no arguments".to_string());
            }
            let declarations = declarations_for_scenes
                .lock()
                .map_err(|_| "failed to lock scene-slot declarations".to_string())?
                .clone();
            // Introspection reads the live bank under its own lock rather
            // than taking the history-grade `capture_project_scenes` clone:
            // this native is also registered in the scheduler-side runtime,
            // where deep-cloning every pattern's pools to print slot names
            // would be paid on a script callback.
            let patterns = state_for_scenes.with_project_scenes(|project| {
                let current = project.current_scene;
                project
                    .scenes
                    .iter()
                    .enumerate()
                    .map(|(index, scene)| {
                        let slots = declarations
                            .iter()
                            .map(|(name, default)| {
                                let resolved = scene.scene_slots.resolve(name, default);
                                let mut slot = HashMap::new();
                                slot.insert("name".to_string(), lisp_string(name));
                                slot.insert("default".to_string(), lisp_value(default.to_value()));
                                slot.insert("value".to_string(), lisp_value(resolved.value.to_value()));
                                slot.insert("overridden".to_string(), lisp_bool(resolved.overridden));
                                slot.insert(
                                    "epoch".to_string(),
                                    lisp_string(resolved.epoch.to_string()),
                                );
                                EValue::Map(slot)
                            })
                            .collect();
                        let mut pattern = HashMap::new();
                        pattern.insert("pattern".to_string(), lisp_number(index as f64));
                        pattern.insert("id".to_string(), lisp_string(scene.id.0.to_string()));
                        pattern.insert("name".to_string(), lisp_string(&scene.name));
                        pattern.insert("current".to_string(), lisp_bool(index == current));
                        pattern.insert("slots".to_string(), lisp_value(lisp_list(slots)));
                        EValue::Map(pattern)
                    })
                    .collect::<Vec<_>>()
            });
            Ok(lisp_list(patterns))
        },
    );

    // A snapshot-backed runtime reads the pattern selected for its scheduler
    // chunk, which is not necessarily the UI's current pattern. A write there
    // would land in the wrong scene and stay invisible to its own next read.
    let snapshot_backed = scheduler_slots.is_some();

    let declarations_for_resolve = Arc::clone(&declarations);
    let state_for_resolve = Arc::clone(&state);
    runtime.register_native("__defscene-resolve", move |args, ctx| {
        let [EValue::String(name)] = args.as_slice() else {
            return Err("scene-slot read expects one declaration name".to_string());
        };
        let local = declarations_for_resolve
            .lock()
            .map_err(|_| "failed to lock scene-slot declarations".to_string())?
            .get(name)
            .cloned();
        // Fall back to the cross-VM published table: shipped ticks read slots
        // whose `defscene` only ever ran in an authoring VM.
        let default = local
            .or_else(|| state_for_resolve.published_scene_slot_declaration(name))
            .ok_or_else(|| format!("scene slot '{}' is not declared", name))?;
        let (value, _epoch, _overridden) = if let Some(slots) = &scheduler_slots {
            let slots = slots
                .lock()
                .map_err(|_| "failed to lock scheduler scene-slot snapshot".to_string())?;
            let resolved = slots.resolve(name, &default);
            (resolved.value.clone(), resolved.epoch, resolved.overridden)
        } else {
            state_for_resolve.resolve_current_scene_slot(name, &default)
        };
        // Writes and scene switches advance this qualified slot source.
        // NativeContext retains the edge only during reactive rendering.
        ctx.track_reactive_read(SCENE_SLOT_REACTIVE_NAMESPACE, name);
        Ok(value.to_value())
    });

    let declarations_for_set = Arc::clone(&declarations);
    runtime.register_native("__defscene-set", move |args, ctx| {
        let [EValue::String(name), value] = args.as_slice() else {
            return Err("set! on a scene slot expects a declaration name and value".to_string());
        };
        if snapshot_backed {
            return Err(format!(
                "scene slot '{}' cannot be written from a scheduler callback; \
                 set! it from the UI or a panel handler",
                name
            ));
        }
        let declared_locally = declarations_for_set
            .lock()
            .map_err(|_| "failed to lock scene-slot declarations".to_string())?
            .contains_key(name);
        if !declared_locally && state.published_scene_slot_declaration(name).is_none() {
            return Err(format!("scene slot '{}' is not declared", name));
        }
        let literal = crate::process::ProcessLiteral::from_value(value)
            .map_err(|error| format!("scene slot '{}': {}", name, error))?;
        let (scene_id, previous, epoch) = state
            .write_current_scene_slot_identified(name.clone(), literal.clone())?;
        // Diagnosed after the write lands: the cap is soft, and a value the
        // store rejects outright deserves its own portability error instead.
        if let Some(diagnostic) =
            crate::sequencer::SceneSlotStore::soft_size_diagnostic(name, &literal)
        {
            ctx.set_status(diagnostic);
        }
        if record_history {
            let mut payload = HashMap::new();
            payload.insert(
                "scene-id".to_string(),
                lisp_string(scene_id.0.to_string()),
            );
            payload.insert("slot".to_string(), lisp_string(name.clone()));
            payload.insert("old-present".to_string(), lisp_bool(previous.is_some()));
            payload.insert(
                "old".to_string(),
                lisp_value(previous.map_or(EValue::Nil, |value| value.to_value())),
            );
            payload.insert("new".to_string(), lisp_value(literal.to_value()));
            ctx.enqueue_command(HostCommand::Custom {
                name: "scene-slot-history-write".to_string(),
                payload: EValue::Map(payload),
            });
        }
        ctx.invalidate_reactive_source(
            SCENE_SLOT_REACTIVE_NAMESPACE,
            name,
            EValue::String(epoch.to_string()),
        );
        Ok(value.clone())
    });
}

/// Kind `:document` fields (docs/jaki-kind-spec.md §3) are scene slots named
/// `%instance/<id>/<field>`: the same per-pattern store, reactive source,
/// scheduler snapshot and history command as a `defscene`, addressed by
/// instance instead of by declaration. `__instance-doc-read` /
/// `__instance-doc-write` back `self.field` / `(set! self.field v)` in the
/// VM; `__instance-document` hands a generator tick the whole document.
/// Host native `(__instance-doc-write-many id field value ...)`: one
/// atomic, one-undo-step write of several document fields.
pub(crate) const INSTANCE_DOC_WRITE_MANY_NATIVE: &str = "__instance-doc-write-many";

fn register_instance_document_natives(
    runtime: &mut Runtime,
    state: Arc<crate::sequencer::SequencerState>,
    scheduler_slots: Option<SharedSceneSlotSnapshot>,
    record_history: bool,
) {
    fn instance_id_arg(value: &EValue) -> Result<u64, String> {
        match value {
            EValue::Number(id) if *id >= 0.0 && id.fract() == 0.0 => Ok(*id as u64),
            EValue::Instance(id) => Ok(*id),
            other => Err(format!("expected an instance id, got {other:?}")),
        }
    }

    // Resolve one slot against the scheduler chunk's pattern when this
    // runtime is snapshot-backed, else the current pattern.
    let resolver = {
        let state = Arc::clone(&state);
        let scheduler_slots = scheduler_slots.clone();
        move |name: &str, default: &crate::process::ProcessLiteral|
              -> Result<(crate::process::ProcessLiteral, u64), String> {
            if let Some(slots) = &scheduler_slots {
                let slots = slots
                    .lock()
                    .map_err(|_| "failed to lock scheduler scene-slot snapshot".to_string())?;
                let resolved = slots.resolve(name, default);
                Ok((resolved.value.clone(), resolved.epoch))
            } else {
                let (value, epoch, _) = state.resolve_current_scene_slot(name, default);
                Ok((value, epoch))
            }
        }
    };
    let resolver = Arc::new(resolver);

    let read_resolver = Arc::clone(&resolver);
    runtime.register_native("__instance-doc-read", move |args, ctx| {
        let [id, EValue::String(field), default] = args.as_slice() else {
            return Err("instance document read expects an id, a field and a default".to_string());
        };
        let name = super::kinds::instance_document_slot(instance_id_arg(id)?, field);
        let default = crate::process::ProcessLiteral::from_value(default)
            .map_err(|error| format!("document field '{field}': {error}"))?;
        let (value, _epoch) = read_resolver(&name, &default)?;
        ctx.track_reactive_read(SCENE_SLOT_REACTIVE_NAMESPACE, name);
        Ok(value.to_value())
    });

    let snapshot_backed = scheduler_slots.is_some();
    let write_state = Arc::clone(&state);
    runtime.register_native("__instance-doc-write", move |args, ctx| {
        let [id, EValue::String(field), value] = args.as_slice() else {
            return Err("instance document write expects an id, a field and a value".to_string());
        };
        if snapshot_backed {
            return Err(format!(
                "document field '{field}' cannot be written from a scheduler callback"
            ));
        }
        let name = super::kinds::instance_document_slot(instance_id_arg(id)?, field);
        let literal = crate::process::ProcessLiteral::from_value(value)
            .map_err(|error| format!("document field '{field}': {error}"))?;
        let (scene_id, previous, epoch) =
            write_state.write_current_scene_slot_identified(name.clone(), literal.clone())?;
        if let Some(diagnostic) =
            crate::sequencer::SceneSlotStore::soft_size_diagnostic(&name, &literal)
        {
            ctx.set_status(diagnostic);
        }
        if record_history {
            let mut payload = HashMap::new();
            payload.insert("scene-id".to_string(), lisp_string(scene_id.0.to_string()));
            payload.insert("slot".to_string(), lisp_string(name.clone()));
            payload.insert("old-present".to_string(), lisp_bool(previous.is_some()));
            payload.insert(
                "old".to_string(),
                lisp_value(previous.map_or(EValue::Nil, |value| value.to_value())),
            );
            payload.insert("new".to_string(), lisp_value(literal.to_value()));
            ctx.enqueue_command(HostCommand::Custom {
                name: "scene-slot-history-write".to_string(),
                payload: EValue::Map(payload),
            });
        }
        ctx.invalidate_reactive_source(
            SCENE_SLOT_REACTIVE_NAMESPACE,
            name,
            EValue::String(epoch.to_string()),
        );
        Ok(value.clone())
    });

    // `(__instance-doc-write-many id field value field value ...)`: several
    // fields of one document as one edit. Every slot lands under one lock
    // with one scheduler publish, and one history command carries every
    // write so a single undo restores the whole document (a jaki pattern
    // removal rewrites figures/rows/row-count/patterns together).
    runtime.register_native(INSTANCE_DOC_WRITE_MANY_NATIVE, move |args, ctx| {
        let Some((id, pairs)) = args.split_first() else {
            return Err(
                "instance document write-many expects an id and field/value pairs".to_string(),
            );
        };
        if pairs.is_empty() || pairs.len() % 2 != 0 {
            return Err(
                "instance document write-many expects an id and field/value pairs".to_string(),
            );
        }
        let id = instance_id_arg(id)?;
        let mut writes = Vec::with_capacity(pairs.len() / 2);
        for pair in pairs.chunks(2) {
            let field = match &pair[0] {
                EValue::String(field) | EValue::Keyword(field) => {
                    field.trim_start_matches(':').to_string()
                }
                other => return Err(format!("expected a document field name, got {other:?}")),
            };
            if snapshot_backed {
                return Err(format!(
                    "document field '{field}' cannot be written from a scheduler callback"
                ));
            }
            let literal = crate::process::ProcessLiteral::from_value(&pair[1])
                .map_err(|error| format!("document field '{field}': {error}"))?;
            writes.push((super::kinds::instance_document_slot(id, &field), literal));
        }
        let (scene_id, results) = state.write_current_scene_slots_identified(writes.clone())?;
        let mut history_slots = Vec::with_capacity(writes.len());
        for ((name, literal), (previous, epoch)) in writes.into_iter().zip(results) {
            if let Some(diagnostic) =
                crate::sequencer::SceneSlotStore::soft_size_diagnostic(&name, &literal)
            {
                ctx.set_status(diagnostic);
            }
            if record_history {
                let mut slot = HashMap::new();
                slot.insert("slot".to_string(), lisp_string(name.clone()));
                slot.insert("old-present".to_string(), lisp_bool(previous.is_some()));
                slot.insert(
                    "old".to_string(),
                    lisp_value(previous.map_or(EValue::Nil, |value| value.to_value())),
                );
                slot.insert("new".to_string(), lisp_value(literal.to_value()));
                history_slots.push(EValue::Map(slot));
            }
            ctx.invalidate_reactive_source(
                SCENE_SLOT_REACTIVE_NAMESPACE,
                name,
                EValue::String(epoch.to_string()),
            );
        }
        if record_history {
            let mut payload = HashMap::new();
            payload.insert("scene-id".to_string(), lisp_string(scene_id.0.to_string()));
            payload.insert("slots".to_string(), lisp_value(lisp_list(history_slots)));
            ctx.enqueue_command(HostCommand::Custom {
                name: "scene-slot-history-write".to_string(),
                payload: EValue::Map(payload),
            });
        }
        Ok(EValue::Nil)
    });

    let document_resolver = Arc::clone(&resolver);
    runtime.register_native(super::kinds::INSTANCE_DOCUMENT_NATIVE, move |args, ctx| {
        let [id, EValue::String(kind)] = args.as_slice() else {
            return Err("__instance-document expects an instance id and a kind id".to_string());
        };
        let id = instance_id_arg(id)?;
        let definition = super::kinds::registered_kind(kind)
            .ok_or_else(|| format!("instance {id}: kind '{kind}' is not registered"))?;
        let mut document = HashMap::new();
        for (field, default) in &definition.document {
            let name = super::kinds::instance_document_slot(id, field);
            let (value, _epoch) = document_resolver(&name, default)?;
            ctx.track_reactive_read(SCENE_SLOT_REACTIVE_NAMESPACE, name);
            document.insert(field.clone(), lisp_value(value.to_value()));
        }
        document.insert("id".to_string(), lisp_number(id as f64));
        Ok(EValue::Map(document))
    });
}

pub(in crate::lisp_host) fn register_sequencer_natives(
    runtime: &mut Runtime,
    state: Arc<crate::sequencer::SequencerState>,
    context: SharedSequencerEvalContext,
    metadata: SharedSequencerNativeMetadata,
) {
    register_sequencer_natives_with_accumulators(
        runtime,
        state,
        context,
        metadata,
        Arc::new(Mutex::new(Vec::new())),
        Arc::new(Mutex::new(Vec::new())),
        Arc::new(Mutex::new(Vec::new())),
        Arc::new(Mutex::new(HashMap::new())),
        Arc::new(Mutex::new(None)),
        Arc::new(Mutex::new(Vec::new())),
        Arc::new(Mutex::new(None)),
        Arc::new(Mutex::new(GeneratorChannelSnapshot::default())),
    );
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct SelectedNeuralNeuron {
    pub pattern_idx: usize,
    pub network_id: u64,
    pub neuron_idx: usize,
}

pub type SharedSelectedNeuralNeurons = Arc<Mutex<BTreeSet<SelectedNeuralNeuron>>>;

/// Neuron `neuron_idx` of the current scene's network `network_id` as a
/// selection entry; a network the scene does not hold or a neuron past its
/// count is an error.
pub fn resolve_selected_neuron(
    state: &crate::sequencer::SequencerState,
    network_id: u64,
    neuron_idx: usize,
) -> Result<SelectedNeuralNeuron, String> {
    let networks = state.current_neural_networks();
    let network = (networks.iter())
        .find(|network| network.id == network_id)
        .ok_or_else(|| "the network is gone".to_string())?;
    if neuron_idx >= network.num_neurons {
        return Err("neuron index out of range".to_string());
    }
    Ok(SelectedNeuralNeuron {
        pattern_idx: state.current_scene_index(),
        network_id,
        neuron_idx,
    })
}

pub fn register_neural_authoring_natives(
    runtime: &mut Runtime,
    state: Arc<crate::sequencer::SequencerState>,
) {
    register_neural_authoring_natives_with_selection(
        runtime,
        state,
        Arc::new(Mutex::new(BTreeSet::new())),
    );
}

pub fn register_neural_authoring_natives_with_selection(
    runtime: &mut Runtime,
    state: Arc<crate::sequencer::SequencerState>,
    selected_neural_neurons: SharedSelectedNeuralNeurons,
) {
    let state_for_neural_list = Arc::clone(&state);
    runtime.register_native_with_docs(
        "neural-list",
        "(neural-list)",
        "Return the current pattern's neural network definitions.",
        move |_args, _ctx| {
            Ok(lisp_list(
                state_for_neural_list
                    .current_neural_networks()
                    .iter()
                    .map(neural_network_to_value)
                    .collect(),
            ))
        },
    );

    let state_for_neural_create = Arc::clone(&state);
    runtime.register_native_with_docs(
        "neural-create",
        "(neural-create :name \"name\" :neurons n [:enabled true] [:weights matrix])",
        "Create a neural network in the current pattern and return its structured description.",
        move |args, ctx| {
            let options = parse_neural_create_args(&args)?;
            let id = state_for_neural_create.mint_neural_network_id();
            let created = state_for_neural_create.edit_current_neural_networks(|networks| {
                let mut network = ProjectNeuralNetwork {
                    id,
                    name: options.name.clone(),
                    enabled: options.enabled,
                    num_neurons: options.num_neurons,
                    weights: options.weights.clone().unwrap_or_else(|| {
                        vec![vec![0.0; options.num_neurons]; options.num_neurons]
                    }),
                    neurons: vec![ProjectNeuron::default(); options.num_neurons],
                    ..ProjectNeuralNetwork::default()
                };
                normalize_project_neural_network_shape(&mut network)?;
                networks.push(network.clone());
                Ok(network)
            })?;
            ctx.set_status(format!("created neural network '{}'", created.name));
            Ok(neural_network_to_value(&created))
        },
    );

    let state_for_neural_describe = Arc::clone(&state);
    runtime.register_native_with_docs(
        "neural-describe",
        "(neural-describe id-or-name)",
        "Return one neural network definition from the current pattern.",
        move |args, _ctx| {
            let reference = parse_neural_network_ref(
                args.first()
                    .ok_or_else(|| "neural-describe expects network id or name".to_string())?,
            )?;
            let networks = state_for_neural_describe.current_neural_networks();
            let idx = neural_network_index(&networks, &reference)?;
            Ok(neural_network_to_value(&networks[idx]))
        },
    );

    let state_for_neural_select = Arc::clone(&state);
    let selection_for_neural_select = Arc::clone(&selected_neural_neurons);
    runtime.register_native_with_docs(
        "neural-select-neuron",
        "(neural-select-neuron id-or-name neuron-index)",
        "Select one neuron for UI authoring and return the full selected-neuron list.",
        move |args, ctx| {
            if args.len() != 2 {
                return Err(
                    "neural-select-neuron expects network id/name and neuron index".to_string(),
                );
            }
            let reference = parse_neural_network_ref(&args[0])?;
            let neuron_idx = parse_nonnegative_usize(&args[1], "neuron index")?;
            let networks = state_for_neural_select.current_neural_networks();
            let network_id = networks[neural_network_index(&networks, &reference)?].id;
            let neuron = resolve_selected_neuron(&state_for_neural_select, network_id, neuron_idx)?;
            let mut selection = selection_for_neural_select.lock().unwrap();
            selection.clear();
            selection.insert(neuron);
            ctx.set_status(format!(
                "selected neural neuron {}:{}:{}",
                neuron.pattern_idx, network_id, neuron_idx
            ));
            Ok(selected_neural_neurons_to_value(&selection))
        },
    );

    let selection_for_neural_clear = Arc::clone(&selected_neural_neurons);
    runtime.register_native_with_docs(
        "neural-clear-selection",
        "(neural-clear-selection)",
        "Clear selected neural neurons and return the empty selected-neuron list.",
        move |_args, _ctx| {
            let mut selection = selection_for_neural_clear.lock().unwrap();
            selection.clear();
            Ok(selected_neural_neurons_to_value(&selection))
        },
    );

    let selection_for_neural_selected = Arc::clone(&selected_neural_neurons);
    runtime.register_native_with_docs(
        "neural-selected-neurons",
        "(neural-selected-neurons)",
        "Return selected neural neurons as maps containing :pattern, :network-id, and :neuron.",
        move |_args, _ctx| {
            let selection = selection_for_neural_selected.lock().unwrap();
            Ok(selected_neural_neurons_to_value(&selection))
        },
    );

    let selection_for_neural_selected_predicate = Arc::clone(&selected_neural_neurons);
    let state_for_neural_selected_predicate = Arc::clone(&state);
    runtime.register_native_with_docs(
        "neural-neuron-selected?",
        "(neural-neuron-selected? network-id neuron-index)",
        "Return true when a neural network neuron is selected in the current pattern.",
        move |args, _ctx| {
            if args.len() != 2 {
                return Err(
                    "neural-neuron-selected? expects network id and neuron index".to_string(),
                );
            }
            let network_id = match &args[0] {
                EValue::Number(id) if id.is_finite() && *id >= 0.0 => *id as u64,
                _ => return Err("network id must be a non-negative number".to_string()),
            };
            let neuron_idx = parse_nonnegative_usize(&args[1], "neuron index")?;
            // A network or neuron the scene does not hold is not selected.
            let neuron = resolve_selected_neuron(
                &state_for_neural_selected_predicate,
                network_id,
                neuron_idx,
            );
            let selection = selection_for_neural_selected_predicate.lock().unwrap();
            Ok(EValue::Bool(
                neuron.is_ok_and(|neuron| selection.contains(&neuron)),
            ))
        },
    );

    let selection_for_neural_set_selected = Arc::clone(&selected_neural_neurons);
    let state_for_neural_set_selected = Arc::clone(&state);
    runtime.register_native_with_docs(
        "neural-set-neuron-selected",
        "(neural-set-neuron-selected network-id neuron-index on)",
        "Select one neuron of the current pattern alone (on true, as neural-select-neuron) or deselect it (false); the setter of the host kind neuron.selected.",
        move |args, _ctx| {
            let [network_id, neuron_idx, on] = args.as_slice() else {
                return Err(
                    "neural-set-neuron-selected expects network id, neuron index and a bool"
                        .to_string(),
                );
            };
            let network_id = match network_id {
                EValue::Number(id) if *id >= 0.0 && id.fract() == 0.0 => *id as u64,
                _ => return Err("network id must be a non-negative integer".to_string()),
            };
            let neuron_idx = parse_nonnegative_usize(neuron_idx, "neuron index")?;
            let EValue::Bool(on) = *on else {
                return Err("neural-set-neuron-selected takes true or false".to_string());
            };
            let neuron =
                resolve_selected_neuron(&state_for_neural_set_selected, network_id, neuron_idx)?;
            let mut selection = selection_for_neural_set_selected.lock().unwrap();
            if on {
                selection.clear();
                selection.insert(neuron);
            } else {
                selection.remove(&neuron);
            }
            Ok(EValue::Bool(on))
        },
    );

    let state_for_neural_delete = Arc::clone(&state);
    let selection_for_neural_delete = Arc::clone(&selected_neural_neurons);
    runtime.register_native_with_docs(
        "neural-delete",
        "(neural-delete id-or-name)",
        "Delete one neural network from the current pattern.",
        move |args, ctx| {
            let reference = parse_neural_network_ref(
                args.first()
                    .ok_or_else(|| "neural-delete expects network id or name".to_string())?,
            )?;
            let deleted = state_for_neural_delete.edit_current_neural_networks(|networks| {
                let idx = neural_network_index(networks, &reference)?;
                Ok(networks.remove(idx))
            })?;
            let pattern_idx = state_for_neural_delete.current_scene_index();
            selection_for_neural_delete
                .lock()
                .unwrap()
                .retain(|selected| {
                    selected.pattern_idx != pattern_idx || selected.network_id != deleted.id
                });
            ctx.set_status(format!("deleted neural network '{}'", deleted.name));
            Ok(EValue::Bool(true))
        },
    );

    let state_for_neural_enable = Arc::clone(&state);
    runtime.register_native_with_docs(
        "neural-enable",
        "(neural-enable id-or-name true)",
        "Enable or disable one neural network in the current pattern.",
        move |args, ctx| {
            if args.len() != 2 {
                return Err("neural-enable expects network id/name and bool".to_string());
            }
            let reference = parse_neural_network_ref(&args[0])?;
            let enabled = parse_bool_value(&args[1], "neural-enable")?;
            let updated = state_for_neural_enable.edit_current_neural_networks(|networks| {
                let idx = neural_network_index(networks, &reference)?;
                networks[idx].enabled = enabled;
                Ok(networks[idx].clone())
            })?;
            ctx.set_status(format!(
                "neural network '{}' enabled={}",
                updated.name, updated.enabled
            ));
            Ok(neural_network_to_value(&updated))
        },
    );

    let state_for_neural_set = Arc::clone(&state);
    runtime.register_native_with_docs(
        "neural-set",
        "(neural-set id-or-name :reset-bars 4 :energy-decay 0.994 :max-poly 2)",
        "Set global neural network options.",
        move |args, ctx| {
            if args.is_empty() {
                return Err("neural-set expects network id/name".to_string());
            }
            let reference = parse_neural_network_ref(&args[0])?;
            let edits = parse_neural_set_args(&args[1..])?;
            let updated = state_for_neural_set.edit_current_neural_networks(|networks| {
                let idx = neural_network_index(networks, &reference)?;
                apply_neural_set_edits(&mut networks[idx], &edits)?;
                Ok(networks[idx].clone())
            })?;
            ctx.set_status(format!("updated neural network '{}'", updated.name));
            Ok(neural_network_to_value(&updated))
        },
    );

    let state_for_neural_neuron = Arc::clone(&state);
    runtime.register_native_with_docs(
        "neural-neuron",
        "(neural-neuron id-or-name index :route track :resolution :16 :threshold 0.8 :delay 2 :quantize :8 :transpose 0)",
        "Set one neuron's route, clock, threshold, delay, quantize, transpose, and dampening options.",
        move |args, ctx| {
            if args.len() < 2 {
                return Err("neural-neuron expects network id/name and neuron index".to_string());
            }
            let reference = parse_neural_network_ref(&args[0])?;
            let neuron_idx = parse_nonnegative_usize(&args[1], "neuron index")?;
            let edits = parse_neural_neuron_args(&args[2..])?;
            let track_count = state_for_neural_neuron.active_track_count();
            let updated = state_for_neural_neuron.edit_current_neural_networks(|networks| {
                let idx = neural_network_index(networks, &reference)?;
                if neuron_idx >= networks[idx].num_neurons {
                    return Err("neuron index out of range".to_string());
                }
                apply_neural_neuron_edits(
                    &mut networks[idx].neurons[neuron_idx],
                    &edits,
                    track_count,
                )?;
                Ok(networks[idx].clone())
            })?;
            ctx.set_status(format!(
                "updated neural network '{}' neuron {}",
                updated.name, neuron_idx
            ));
            Ok(neural_network_to_value(&updated))
        },
    );

    let state_for_neural_plock_instrument = Arc::clone(&state);
    runtime.register_native_with_docs(
        "neural-plock-instrument",
        "(neural-plock-instrument id-or-name neuron track param value)",
        "Set a target-track instrument parameter p-lock for one neuron using a stored engine value.",
        move |args, ctx| {
            if args.len() != 5 {
                return Err(
                    "neural-plock-instrument expects network, neuron, track, param, value"
                        .to_string(),
                );
            }
            let reference = parse_neural_network_ref(&args[0])?;
            let neuron_idx = parse_nonnegative_usize(&args[1], "neuron index")?;
            let target_track = parse_nonnegative_usize(&args[2], "track")?;
            let param_idx = parse_nonnegative_usize(&args[3], "instrument param")?;
            let value = parse_value_arg(&args, 4, "instrument p-lock")?;
            let param_id = neural_instrument_param_id(
                &state_for_neural_plock_instrument,
                target_track,
                param_idx,
            )?;
            let updated = state_for_neural_plock_instrument.edit_current_neural_networks(
                |networks| {
                    let idx = neural_network_index(networks, &reference)?;
                    upsert_neural_instrument_plock(
                        &mut networks[idx],
                        neuron_idx,
                        target_track,
                        param_idx,
                        param_id,
                        value,
                    )?;
                    Ok(networks[idx].clone())
                },
            )?;
            ctx.set_status(format!(
                "updated neural network '{}' neuron {} instrument p-lock",
                updated.name, neuron_idx
            ));
            Ok(neural_network_to_value(&updated))
        },
    );

    let state_for_neural_plock_effect = Arc::clone(&state);
    runtime.register_native_with_docs(
        "neural-plock-effect",
        "(neural-plock-effect id-or-name neuron track slot param value)",
        "Set a target-track audio effect parameter p-lock for one neuron using a stored engine value.",
        move |args, ctx| {
            if args.len() != 6 {
                return Err(
                    "neural-plock-effect expects network, neuron, track, slot, param, value"
                        .to_string(),
                );
            }
            let reference = parse_neural_network_ref(&args[0])?;
            let neuron_idx = parse_nonnegative_usize(&args[1], "neuron index")?;
            let target_track = parse_nonnegative_usize(&args[2], "track")?;
            let slot_idx = parse_nonnegative_usize(&args[3], "effect slot")?;
            let param_idx = parse_nonnegative_usize(&args[4], "effect param")?;
            let value = parse_value_arg(&args, 5, "effect p-lock")?;
            let param_id =
                neural_effect_param_id(&state_for_neural_plock_effect, target_track, slot_idx, param_idx)?;
            let updated = state_for_neural_plock_effect.edit_current_neural_networks(|networks| {
                let idx = neural_network_index(networks, &reference)?;
                upsert_neural_effect_plock(
                    &mut networks[idx],
                    neuron_idx,
                    target_track,
                    slot_idx,
                    param_idx,
                    param_id,
                    value,
                )?;
                Ok(networks[idx].clone())
            })?;
            ctx.set_status(format!(
                "updated neural network '{}' neuron {} effect p-lock",
                updated.name, neuron_idx
            ));
            Ok(neural_network_to_value(&updated))
        },
    );

    let state_for_neural_clear_instrument = Arc::clone(&state);
    runtime.register_native_with_docs(
        "neural-clear-instrument-plock",
        "(neural-clear-instrument-plock id-or-name neuron track param)",
        "Clear a target-track instrument parameter p-lock from one neuron.",
        move |args, ctx| {
            if args.len() != 4 {
                return Err(
                    "neural-clear-instrument-plock expects network, neuron, track, param"
                        .to_string(),
                );
            }
            let reference = parse_neural_network_ref(&args[0])?;
            let neuron_idx = parse_nonnegative_usize(&args[1], "neuron index")?;
            let target_track = parse_nonnegative_usize(&args[2], "track")?;
            let param_idx = parse_nonnegative_usize(&args[3], "instrument param")?;
            let updated =
                state_for_neural_clear_instrument.edit_current_neural_networks(|networks| {
                    let idx = neural_network_index(networks, &reference)?;
                    clear_neural_instrument_plock(
                        &mut networks[idx],
                        neuron_idx,
                        target_track,
                        param_idx,
                    )?;
                    Ok(networks[idx].clone())
                })?;
            ctx.set_status(format!(
                "cleared neural network '{}' neuron {} instrument p-lock",
                updated.name, neuron_idx
            ));
            Ok(neural_network_to_value(&updated))
        },
    );

    let state_for_neural_clear_effect = Arc::clone(&state);
    runtime.register_native_with_docs(
        "neural-clear-effect-plock",
        "(neural-clear-effect-plock id-or-name neuron track slot param)",
        "Clear a target-track audio effect parameter p-lock from one neuron.",
        move |args, ctx| {
            if args.len() != 5 {
                return Err(
                    "neural-clear-effect-plock expects network, neuron, track, slot, param"
                        .to_string(),
                );
            }
            let reference = parse_neural_network_ref(&args[0])?;
            let neuron_idx = parse_nonnegative_usize(&args[1], "neuron index")?;
            let target_track = parse_nonnegative_usize(&args[2], "track")?;
            let slot_idx = parse_nonnegative_usize(&args[3], "effect slot")?;
            let param_idx = parse_nonnegative_usize(&args[4], "effect param")?;
            let updated =
                state_for_neural_clear_effect.edit_current_neural_networks(|networks| {
                    let idx = neural_network_index(networks, &reference)?;
                    clear_neural_effect_plock(
                        &mut networks[idx],
                        neuron_idx,
                        target_track,
                        slot_idx,
                        param_idx,
                    )?;
                    Ok(networks[idx].clone())
                })?;
            ctx.set_status(format!(
                "cleared neural network '{}' neuron {} effect p-lock",
                updated.name, neuron_idx
            ));
            Ok(neural_network_to_value(&updated))
        },
    );

    let state_for_neural_weights = Arc::clone(&state);
    runtime.register_native_with_docs(
        "neural-weights",
        "(neural-weights id-or-name '((0 1) (0 0)))",
        "Replace a neural network's full NxN weight matrix. Rows are from-neuron, columns are to-neuron.",
        move |args, ctx| {
            if args.len() != 2 {
                return Err("neural-weights expects network id/name and matrix".to_string());
            }
            let reference = parse_neural_network_ref(&args[0])?;
            let updated = state_for_neural_weights.edit_current_neural_networks(|networks| {
                let idx = neural_network_index(networks, &reference)?;
                networks[idx].weights =
                    parse_neural_weight_matrix(&args[1], networks[idx].num_neurons)?;
                Ok(networks[idx].clone())
            })?;
            ctx.set_status(format!("updated neural network '{}' weights", updated.name));
            Ok(neural_network_to_value(&updated))
        },
    );

    let state_for_neural_weight = Arc::clone(&state);
    runtime.register_native_with_docs(
        "neural-weight",
        "(neural-weight id-or-name :from 0 :to 1 :value 0.8)",
        "Set one matrix cell. Rows are from-neuron, columns are to-neuron.",
        move |args, ctx| {
            if args.is_empty() {
                return Err("neural-weight expects network id/name".to_string());
            }
            let reference = parse_neural_network_ref(&args[0])?;
            let edit = parse_neural_weight_args(&args[1..])?;
            let updated = state_for_neural_weight.edit_current_neural_networks(|networks| {
                let idx = neural_network_index(networks, &reference)?;
                let n = networks[idx].num_neurons;
                if edit.from >= n || edit.to >= n {
                    return Err("neural-weight from/to index out of range".to_string());
                }
                normalize_project_neural_network_shape(&mut networks[idx])?;
                networks[idx].weights[edit.from][edit.to] = edit.value;
                Ok(networks[idx].clone())
            })?;
            ctx.set_status(format!(
                "updated neural network '{}' weight {} -> {}",
                updated.name, edit.from, edit.to
            ));
            Ok(neural_network_to_value(&updated))
        },
    );

    let state_for_neural_reset_step = Arc::clone(&state);
    runtime.register_native_with_docs(
        "neural-reset-step",
        "(neural-reset-step :track 0 :step 0 true) | (neural-reset-step track step true)",
        "Set or clear the dedicated neural reset flag for a step.",
        move |args, ctx| {
            let reset = parse_neural_reset_step_args(&args)?;
            state_for_neural_reset_step.set_neural_reset_step(
                reset.track,
                reset.step,
                reset.enabled,
            )?;
            ctx.set_status(format!(
                "track {} step {} neural-reset={}",
                reset.track, reset.step, reset.enabled
            ));
            Ok(EValue::Bool(reset.enabled))
        },
    );
}

/// The docs of the natives a generator `:tick` calls, which only the
/// scheduler's runtime registers: they register from here, and the UI
/// runtime documents them from here, so `describe` and the agent tools can
/// explain a tick being written there.
pub const GENERATOR_TICK_NATIVE_DOCS: &[(&str, &str, &str)] = &[
    ("param-label?", "(param-label? label)", "True when label is a per-hit parameter label seq-emit :params accepts (e.g. \"instrument:cutoff\", \"fx2:filterbank:freq\", \"rack-macro:macro_1\"); false otherwise, including non-strings. Existence on a track is checked only when the hit lands."),
    ("gen-tick", "(gen-tick)", "0-based count of this generator's boundary crossings since reset."),
    ("gen-beat", "(gen-beat)", "Musical position of this boundary in quarter-note beats."),
    ("gen-bar", "(gen-bar)", "0-based bar index of this boundary (4 beats per bar)."),
    ("gen-phase", "(gen-phase)", "Position within the current bar in beats (0..4)."),
    ("gen-rand", "(gen-rand)", "Deterministic pseudo-random float in [0,1), seeded per generator."),
    ("state-get", "(state-get \"key\") | (state-get \"key\" default)", "Read a persistent per-generator scalar state cell (0.0, or the given default, if unset)."),
    ("state-set!", "(state-set! \"key\" value)", "Write a persistent per-generator scalar state cell; returns the value."),
    ("gen-gate", "(gen-gate)", "The gate other sequencers hold on this generator at this boundary (docs/jaki-trig-modes-spec.md): (dict :epoch n :open bool :note st :vel v :restart n). :epoch/:restart count boundaries that delivered a play/restart trigger; never triggered is epoch 0, closed, note 0, vel 1."),
    ("chan-get", "(chan-get \"name\") | (chan-get \"name\" default)", "Read a process channel's current value from a generator :tick (nil, or the given default, if unset). Read-only: values are a per-chunk snapshot, so a process write lands on subsequent ticks."),
    ("gen-mark", "(gen-mark value [key] [at-beats])", "Stamp a number at this boundary's audio time (plus at-beats); the UI reads the latest sounded one as (generator-mark-named g key).value (key \"\" unkeyed)."),
    ("gen-track-harmony", "(gen-track-harmony track)", "Track TRACK's harmony at this tick's beat, for a generator :tick: (list chord key) — chord pitches in semitones from the track root, key its pitch classes — the step it is on (else what it sounds), or nil before it has played. Refreshed once per lookahead chunk."),
    ("gen-track-events", "(gen-track-events track)", "Recent audible hits played on TRACK (from steps, neural graphs, or other generators) as a list of (dict :beat b :note st :vel v), ascending by beat."),
    ("gen-offset", "(gen-offset :16 n)", "Beats offset = n steps at a timebase, for seq-emit :at."),
    ("beats", "(beats :8) | (beats 0.25)", "Beats in one step of a timebase, or a numeric beat duration."),
];

/// A tick native's (signature, docs) from [`GENERATOR_TICK_NATIVE_DOCS`].
fn tick_doc(name: &str) -> (&'static str, &'static str) {
    GENERATOR_TICK_NATIVE_DOCS
        .iter()
        .find(|(native, _, _)| *native == name)
        .map(|(_, signature, docs)| (*signature, *docs))
        .unwrap_or_else(|| panic!("{name} is not in GENERATOR_TICK_NATIVE_DOCS"))
}

#[allow(clippy::too_many_arguments)]
pub(in crate::lisp_host) fn register_sequencer_natives_with_accumulators(
    runtime: &mut Runtime,
    state: Arc<crate::sequencer::SequencerState>,
    context: SharedSequencerEvalContext,
    metadata: SharedSequencerNativeMetadata,
    accumulators: SharedRegisteredAccumulators,
    midi_fx: SharedRegisteredMidiFx,
    pending_midi_fx_params: SharedPendingMidiFxParams,
    midi_fx_state: SharedMidiFxState,
    accumulator_eval: SharedAccumulatorEvalContext,
    sequencers: SharedRegisteredSequencers,
    generator_tick: SharedGeneratorTickContext,
    generator_channels: SharedGeneratorChannels,
) {
    let current_track =
        |ctx: &SharedSequencerEvalContext| ctx.lock().map(|guard| guard.track).unwrap_or(0);
    let current_step =
        |ctx: &SharedSequencerEvalContext| ctx.lock().map(|guard| guard.cursor_step).unwrap_or(0);

    let _ = install_runtime_globals(runtime, &context, &metadata, &[]);
    register_scene_slot_natives(runtime, Arc::clone(&state));
    super::voice_pool_natives::register_voice_pool_natives(runtime, Arc::clone(&state));

    // `def-sequencer` is a plain variadic builtin (NOT a macro): eseqlisp macros are
    // fixed-arity with no unquote-splicing, and builtins already receive variadic
    // evaluated args — so `(def-sequencer "name" :resolution :16 :tick (lambda () ...))`
    // works directly, with the :tick closure usable on whichever VM evaluates the form.
    // `__register-sequencer` is kept as the lower-level alias.
    let sequencers_for_register = Arc::clone(&sequencers);
    runtime.register_native_with_docs_and_keywords(
        "def-sequencer",
        DEF_SEQUENCER_SIGNATURE,
        DEF_SEQUENCER_DOCS,
        DEF_SEQUENCER_KEYWORDS.iter().copied(),
        move |args, _ctx| register_sequencer_impl(&args, &sequencers_for_register),
    );
    // Modules that define instance kinds import cleanly here too; the
    // registration is idempotent, and only the host publishes instances.
    super::kinds::register_def_kind_native(runtime);
    let sequencers_for_register_alias = Arc::clone(&sequencers);
    runtime.register_native_with_docs(
        "__register-sequencer",
        "(__register-sequencer name :resolution timebase :tick callback | :tick-source source)",
        "Lower-level alias for def-sequencer; :tick-source registers prebuilt scheduler source.",
        move |args, _ctx| register_sequencer_impl(&args, &sequencers_for_register_alias),
    );

    let generator_tick_for_emit = Arc::clone(&generator_tick);
    runtime.register_native_with_docs_and_keywords(
        "seq-emit",
        SEQ_EMIT_SIGNATURE,
        SEQ_EMIT_DOCS,
        SEQ_EMIT_KEYWORDS.iter().copied(),
        move |args, _ctx| {
            let mut guard = generator_tick_for_emit
                .lock()
                .map_err(|_| "failed to lock generator tick context".to_string())?;
            let Some(ctx) = guard.as_mut() else {
                return Err("seq-emit called outside a generator tick".to_string());
            };
            let (event, lock_mode) = build_seq_emit_event(&args, ctx)?;
            if let Some(sustain_only) = lock_mode {
                if event.named_params.is_empty() {
                    return Err("seq-emit :lock needs :params".to_string());
                }
                ctx.locks.push(crate::generator::EmittedLockHold {
                    track: event.track,
                    offset_beats: event.offset_beats,
                    duration_beats: event.resolved.duration,
                    params: event.named_params,
                    sustain_only,
                });
            } else {
                ctx.emitted.push(event);
            }
            Ok(EValue::Bool(true))
        },
    );

    let generator_tick_for_control = Arc::clone(&generator_tick);
    runtime.register_native_with_docs_and_keywords(
        "seq-emit-control",
        SEQ_EMIT_CONTROL_SIGNATURE,
        SEQ_EMIT_CONTROL_DOCS,
        SEQ_EMIT_CONTROL_KEYWORDS.iter().copied(),
        move |args, _ctx| {
            let mut guard = generator_tick_for_control
                .lock()
                .map_err(|_| "failed to lock generator tick context".to_string())?;
            let Some(ctx) = guard.as_mut() else {
                return Err("seq-emit-control called outside a generator tick".to_string());
            };
            let control = build_seq_emit_control(&args)?;
            ctx.controls.push(control);
            Ok(EValue::Bool(true))
        },
    );

    let generator_tick_for_slice = Arc::clone(&generator_tick);
    runtime.register_native_with_docs_and_keywords(
        "seq-emit-slice",
        SEQ_EMIT_SLICE_SIGNATURE,
        SEQ_EMIT_SLICE_DOCS,
        SEQ_EMIT_SLICE_KEYWORDS.iter().copied(),
        move |args, _ctx| {
            let mut guard = generator_tick_for_slice
                .lock()
                .map_err(|_| "failed to lock generator tick context".to_string())?;
            let Some(ctx) = guard.as_mut() else {
                return Err("seq-emit-slice called outside a generator tick".to_string());
            };
            let slice = build_seq_emit_slice(&args)?;
            ctx.slices.push(slice);
            Ok(EValue::Bool(true))
        },
    );

    // Jaki validates `(plock NAME V)` labels once when a route is prepared,
    // so a mistyped label drops only that lock instead of failing seq-emit
    // (which rejects the whole call, silencing the note).
    runtime.register_native_with_docs(
        "param-label?",
        tick_doc("param-label?").0,
        tick_doc("param-label?").1,
        |args, _ctx| {
            Ok(EValue::Bool(matches!(
                args.first(),
                Some(EValue::String(s)) if crate::process::ParamRef::parse(s).is_ok()
            )))
        },
    );

    let generator_tick_for_tick = Arc::clone(&generator_tick);
    runtime.register_native_with_docs(
        "gen-tick",
        tick_doc("gen-tick").0,
        tick_doc("gen-tick").1,
        move |_args, _ctx| {
            let guard = generator_tick_for_tick
                .lock()
                .map_err(|_| "failed to lock generator tick context".to_string())?;
            let Some(ctx) = guard.as_ref() else {
                return Err("gen-tick called outside a generator tick".to_string());
            };
            Ok(EValue::Number(ctx.tick_index as f64))
        },
    );

    let generator_tick_for_beat = Arc::clone(&generator_tick);
    runtime.register_native_with_docs(
        "gen-beat",
        tick_doc("gen-beat").0,
        tick_doc("gen-beat").1,
        move |_args, _ctx| {
            let guard = generator_tick_for_beat
                .lock()
                .map_err(|_| "failed to lock generator tick context".to_string())?;
            let Some(ctx) = guard.as_ref() else {
                return Err("gen-beat called outside a generator tick".to_string());
            };
            Ok(EValue::Number(ctx.beat))
        },
    );

    let generator_tick_for_bar = Arc::clone(&generator_tick);
    runtime.register_native_with_docs(
        "gen-bar",
        tick_doc("gen-bar").0,
        tick_doc("gen-bar").1,
        move |_args, _ctx| {
            let guard = generator_tick_for_bar
                .lock()
                .map_err(|_| "failed to lock generator tick context".to_string())?;
            let Some(ctx) = guard.as_ref() else {
                return Err("gen-bar called outside a generator tick".to_string());
            };
            Ok(EValue::Number((ctx.beat / 4.0).floor()))
        },
    );

    let generator_tick_for_phase = Arc::clone(&generator_tick);
    runtime.register_native_with_docs(
        "gen-phase",
        tick_doc("gen-phase").0,
        tick_doc("gen-phase").1,
        move |_args, _ctx| {
            let guard = generator_tick_for_phase
                .lock()
                .map_err(|_| "failed to lock generator tick context".to_string())?;
            let Some(ctx) = guard.as_ref() else {
                return Err("gen-phase called outside a generator tick".to_string());
            };
            Ok(EValue::Number(ctx.beat.rem_euclid(4.0)))
        },
    );

    let generator_tick_for_rand = Arc::clone(&generator_tick);
    runtime.register_native_with_docs(
        "gen-rand",
        tick_doc("gen-rand").0,
        tick_doc("gen-rand").1,
        move |_args, _ctx| {
            let mut guard = generator_tick_for_rand
                .lock()
                .map_err(|_| "failed to lock generator tick context".to_string())?;
            let Some(ctx) = guard.as_mut() else {
                return Err("gen-rand called outside a generator tick".to_string());
            };
            ctx.random_state = ctx.random_state.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let bits = gen_splitmix64(ctx.random_state);
            Ok(EValue::Number((bits >> 11) as f64 / (1u64 << 53) as f64))
        },
    );

    let generator_tick_for_state_get = Arc::clone(&generator_tick);
    runtime.register_native_with_docs(
        "state-get",
        tick_doc("state-get").0,
        tick_doc("state-get").1,
        move |args, _ctx| {
            let key = match args.first() {
                Some(EValue::String(s) | EValue::Symbol(s) | EValue::Keyword(s)) => s.clone(),
                _ => return Err("state-get expects a string key".to_string()),
            };
            let default = match args.get(1) {
                Some(EValue::Number(n)) => *n,
                _ => 0.0,
            };
            let guard = generator_tick_for_state_get
                .lock()
                .map_err(|_| "failed to lock generator tick context".to_string())?;
            let Some(ctx) = guard.as_ref() else {
                return Err("state-get called outside a generator tick".to_string());
            };
            Ok(EValue::Number(
                ctx.state.get(&key).copied().unwrap_or(default),
            ))
        },
    );

    let generator_tick_for_state_set = Arc::clone(&generator_tick);
    runtime.register_native_with_docs(
        "state-set!",
        tick_doc("state-set!").0,
        tick_doc("state-set!").1,
        move |args, _ctx| {
            let key = match args.first() {
                Some(EValue::String(s) | EValue::Symbol(s) | EValue::Keyword(s)) => s.clone(),
                _ => return Err("state-set! expects a string key".to_string()),
            };
            let Some(EValue::Number(value)) = args.get(1) else {
                return Err("state-set! expects (state-set! \"key\" number)".to_string());
            };
            let mut guard = generator_tick_for_state_set
                .lock()
                .map_err(|_| "failed to lock generator tick context".to_string())?;
            let Some(ctx) = guard.as_mut() else {
                return Err("state-set! called outside a generator tick".to_string());
            };
            ctx.state.insert(key, *value);
            Ok(EValue::Number(*value))
        },
    );

    let generator_tick_for_gate = Arc::clone(&generator_tick);
    runtime.register_native_with_docs(
        "gen-gate",
        tick_doc("gen-gate").0,
        tick_doc("gen-gate").1,
        move |_args, _ctx| {
            let guard = generator_tick_for_gate
                .lock()
                .map_err(|_| "failed to lock generator tick context".to_string())?;
            let Some(ctx) = guard.as_ref() else {
                return Err("gen-gate called outside a generator tick".to_string());
            };
            let gate = ctx.gate;
            let cell = |value| std::rc::Rc::new(std::cell::RefCell::new(value));
            Ok(EValue::Map(HashMap::from([
                ("epoch".to_string(), cell(EValue::Number(gate.epoch as f64))),
                ("open".to_string(), cell(EValue::Bool(gate.open))),
                ("note".to_string(), cell(EValue::Number(gate.note as f64))),
                ("vel".to_string(), cell(EValue::Number(gate.velocity as f64))),
                ("restart".to_string(), cell(EValue::Number(gate.restart_epoch as f64))),
            ])))
        },
    );

    let generator_tick_for_chan_get = Arc::clone(&generator_tick);
    let generator_channels_for_chan_get = Arc::clone(&generator_channels);
    runtime.register_native_with_docs(
        "chan-get",
        tick_doc("chan-get").0,
        tick_doc("chan-get").1,
        move |args, _ctx| {
            let name = match args.first() {
                Some(EValue::String(s) | EValue::Symbol(s) | EValue::Keyword(s)) => s.clone(),
                _ => return Err("chan-get expects a string channel name".to_string()),
            };
            {
                let guard = generator_tick_for_chan_get
                    .lock()
                    .map_err(|_| "failed to lock generator tick context".to_string())?;
                if guard.is_none() {
                    return Err("chan-get called outside a generator tick".to_string());
                }
            }
            let channels = generator_channels_for_chan_get
                .lock()
                .map_err(|_| "failed to lock generator channel snapshot".to_string())?
                .clone();
            Ok(channels
                .values
                .get(&name)
                .cloned()
                .unwrap_or_else(|| args.get(1).cloned().unwrap_or(EValue::Nil)))
        },
    );

    // UI telemetry: the tick stamps a number at the audio sample it plays at
    // (the boundary, plus `at` beats); the UI shows the latest one sounded as
    // the generator's mark of that key (`generator-mark.value`: the jaki
    // kind's playhead and lit row items).
    let generator_tick_for_mark = Arc::clone(&generator_tick);
    let state_for_mark = Arc::clone(&state);
    runtime.register_native_with_docs(
        "gen-mark",
        tick_doc("gen-mark").0,
        tick_doc("gen-mark").1,
        move |args, _ctx| {
            let Some(EValue::Number(value)) = args.first() else {
                return Err("gen-mark expects a number".to_string());
            };
            let key = match args.get(1) {
                None | Some(EValue::Nil) => String::new(),
                Some(EValue::String(key)) => key.clone(),
                Some(EValue::Number(n)) => format!("{n}"),
                Some(other) => return Err(format!("gen-mark key must be a string, got {other:?}")),
            };
            let at = match args.get(2) {
                Some(EValue::Number(at)) => at.max(0.0),
                _ => 0.0,
            };
            let guard = generator_tick_for_mark
                .lock()
                .map_err(|_| "failed to lock generator tick context".to_string())?;
            let Some(ctx) = guard.as_ref() else {
                return Err("gen-mark called outside a generator tick".to_string());
            };
            let sample = ctx.boundary_sample + (at * ctx.samples_per_quarter).round() as u64;
            state_for_mark.push_generator_mark(ctx.id, &key, sample, *value);
            Ok(EValue::Nil)
        },
    );

    let generator_tick_for_harmony = Arc::clone(&generator_tick);
    let generator_channels_for_harmony = Arc::clone(&generator_channels);
    runtime.register_native_with_docs(
        "gen-track-harmony",
        tick_doc("gen-track-harmony").0,
        tick_doc("gen-track-harmony").1,
        move |args, _ctx| {
            let Some(EValue::Number(track)) = args.first() else {
                return Err("gen-track-harmony expects a track number".to_string());
            };
            let beat = {
                let guard = generator_tick_for_harmony
                    .lock()
                    .map_err(|_| "failed to lock generator tick context".to_string())?;
                let Some(ctx) = guard.as_ref() else {
                    return Err("gen-track-harmony called outside a generator tick".to_string());
                };
                ctx.beat
            };
            let harmony = Arc::clone(
                &generator_channels_for_harmony
                    .lock()
                    .map_err(|_| "failed to lock generator channel snapshot".to_string())?
                    .harmony,
            );
            let Some(timeline) = usize::try_from(track.round() as i64)
                .ok()
                .and_then(|track| harmony.get(track))
            else {
                return Ok(EValue::Nil);
            };
            let Some(current) = harmony_at(timeline, beat) else {
                return Ok(EValue::Nil);
            };
            let numbers = |values: Vec<f64>| {
                EValue::List(
                    values
                        .into_iter()
                        .map(|v| std::rc::Rc::new(std::cell::RefCell::new(EValue::Number(v))))
                        .collect(),
                )
            };
            let cell = |value| std::rc::Rc::new(std::cell::RefCell::new(value));
            Ok(EValue::List(vec![
                cell(numbers(current.chord.iter().map(|p| f64::from(*p)).collect())),
                cell(numbers(
                    (0..12).filter(|pc| current.key_mask & (1 << pc) != 0).map(f64::from).collect(),
                )),
            ]))
        },
    );

    let generator_tick_for_events = Arc::clone(&generator_tick);
    let generator_channels_for_events = Arc::clone(&generator_channels);
    runtime.register_native_with_docs(
        "gen-track-events",
        tick_doc("gen-track-events").0,
        tick_doc("gen-track-events").1,
        move |args, _ctx| {
            let Some(EValue::Number(track)) = args.first() else {
                return Err("gen-track-events expects a track number".to_string());
            };
            {
                let guard = generator_tick_for_events
                    .lock()
                    .map_err(|_| "failed to lock generator tick context".to_string())?;
                if guard.is_none() {
                    return Err("gen-track-events called outside a generator tick".to_string());
                }
            }
            let track_events = Arc::clone(
                &generator_channels_for_events
                    .lock()
                    .map_err(|_| "failed to lock generator channel snapshot".to_string())?
                    .track_events,
            );
            let Some(events) = usize::try_from(track.round() as i64)
                .ok()
                .and_then(|t| track_events.get(t))
            else {
                return Ok(EValue::List(Vec::new()));
            };
            let cell = |value| std::rc::Rc::new(std::cell::RefCell::new(value));
            let items = events
                .iter()
                .map(|ev| {
                    let mut map = HashMap::new();
                    map.insert("beat".to_string(), cell(EValue::Number(ev.beat)));
                    map.insert("note".to_string(), cell(EValue::Number(ev.note as f64)));
                    map.insert("vel".to_string(), cell(EValue::Number(ev.velocity as f64)));
                    cell(EValue::Map(map))
                })
                .collect();
            Ok(EValue::List(items))
        },
    );

    let generator_channels_for_chan_epoch = Arc::clone(&generator_channels);
    runtime.register_native_with_docs(
        "chan-epoch",
        "(chan-epoch)",
        "Return the current process-channel payload generation.",
        move |_args, _ctx| {
            let epoch = generator_channels_for_chan_epoch
                .lock()
                .map_err(|_| "failed to lock generator channel snapshot".to_string())?
                .payload_epoch;
            Ok(EValue::Number(epoch as f64))
        },
    );

    runtime.register_native_with_docs(
        "gen-offset",
        tick_doc("gen-offset").0,
        tick_doc("gen-offset").1,
        move |args, _ctx| {
            let timebase = parse_timebase_arg(&args, 0)?;
            let Some(EValue::Number(n)) = args.get(1) else {
                return Err("gen-offset expects (gen-offset :timebase n)".to_string());
            };
            Ok(EValue::Number(
                *n * timebase.step_beats(crate::generator::GENERATOR_RESOLUTION_REF_STEPS),
            ))
        },
    );

    runtime.register_native_with_docs(
        "beats",
        tick_doc("beats").0,
        tick_doc("beats").1,
        move |args, _ctx| {
            if let Some(EValue::Number(n)) = args.first() {
                return Ok(EValue::Number(n.max(0.0)));
            }
            let timebase = parse_timebase_arg(&args, 0)?;
            Ok(EValue::Number(timebase.step_beats(
                crate::generator::GENERATOR_RESOLUTION_REF_STEPS,
            )))
        },
    );

    let accumulators_for_register = Arc::clone(&accumulators);
    runtime.register_native_with_docs(
        "__register-accumulator",
        "(__register-accumulator name callback)",
        "Internal helper used by def-accumulator to register a named scheduler-side trigger mutation callback.",
        move |args, ctx| {
            let Some(name) = args.first() else {
                return Err("expected accumulator name".to_string());
            };
            let name = match name {
                EValue::String(name) => name.clone(),
                _ => return Err("expected accumulator name string".to_string()),
            };
            let Some(callback) = args.get(1) else {
                return Err("expected accumulator callback".to_string());
            };
            let callback = match callback {
                EValue::Closure(_, _) => RegisteredAccumulatorCallback::Closure(callback.clone()),
                EValue::String(source) => RegisteredAccumulatorCallback::Source(source.clone()),
                other => RegisteredAccumulatorCallback::Source(eseqlisp::vm::format_lisp_source(other)),
            };
            let mut registry = accumulators_for_register
                .lock()
                .map_err(|_| "failed to lock accumulator registry".to_string())?;
            if let Some(existing) = registry.iter_mut().find(|entry| entry.name == name) {
                existing.callback = callback.clone();
            } else {
                registry.push(RegisteredAccumulator {
                    name: name.clone(),
                    callback: callback.clone(),
                    params: Vec::new(),
                });
            }
            ctx.set_status(format!("registered accumulator '{name}'"));
            Ok(EValue::Bool(true))
        },
    );

    let midi_fx_for_register = Arc::clone(&midi_fx);
    let pending_params_for_register = Arc::clone(&pending_midi_fx_params);
    runtime.register_native_with_docs(
        "__register-midi-fx",
        "(__register-midi-fx name callback)",
        "Internal helper used by def-midi-fx to register a named scheduler-side MIDI FX callback.",
        move |args, ctx| {
            let Some(name) = args.first() else {
                return Err("expected MIDI FX name".to_string());
            };
            let name = match name {
                EValue::String(name) => name.clone(),
                _ => return Err("expected MIDI FX name string".to_string()),
            };
            let Some(callback) = args.get(1) else {
                return Err("expected MIDI FX callback".to_string());
            };
            let callback = match callback {
                EValue::Closure(_, _) => RegisteredAccumulatorCallback::Closure(callback.clone()),
                EValue::String(source) => RegisteredAccumulatorCallback::Source(source.clone()),
                other => {
                    RegisteredAccumulatorCallback::Source(eseqlisp::vm::format_lisp_source(other))
                }
            };
            let mut params = pending_params_for_register
                .lock()
                .map_err(|_| "failed to lock pending MIDI FX params".to_string())?
                .drain(..)
                .collect::<Vec<_>>();
            ensure_enabled_param(&mut params);
            let params = params
                .into_iter()
                .enumerate()
                .map(|(idx, mut param)| {
                    param.node_param_idx = idx as u32;
                    param
                })
                .collect::<Vec<_>>();
            let mut registry = midi_fx_for_register
                .lock()
                .map_err(|_| "failed to lock MIDI FX registry".to_string())?;
            if let Some(existing) = registry.iter_mut().find(|entry| entry.name == name) {
                existing.callback = callback.clone();
                existing.params = params.clone();
            } else {
                registry.push(RegisteredAccumulator {
                    name: name.clone(),
                    callback: callback.clone(),
                    params: params.clone(),
                });
            }
            ctx.set_status(format!("registered MIDI FX '{name}'"));
            Ok(EValue::Bool(true))
        },
    );

    let pending_params_for_param = Arc::clone(&pending_midi_fx_params);
    runtime.register_native_with_docs(
        "midi-fx-param",
        "(midi-fx-param \"name\" :default value :min value :max value :role symbol :enum \"a\" \"b\" ...)",
        "Declare a plockable parameter for the next def-midi-fx in a folder MIDI FX source.",
        move |args, _ctx| {
            let Some(name_value) = args.first() else {
                return Err("midi-fx-param expects a name".to_string());
            };
            let name = match name_value {
                EValue::String(name) | EValue::Keyword(name) | EValue::Symbol(name) => {
                    name.trim_start_matches('@').to_string()
                }
                _ => return Err("midi-fx-param name must be string/symbol/keyword".to_string()),
            };
            let param = parse_midi_fx_param_descriptor(&name, &args[1..])?;
            pending_params_for_param
                .lock()
                .map_err(|_| "failed to lock pending MIDI FX params".to_string())?
                .push(param);
            Ok(EValue::Bool(true))
        },
    );

    let state_for_reset_acc = Arc::clone(&state);
    let context_for_reset_acc = Arc::clone(&context);
    runtime.register_native_with_docs(
        "reset-acc",
        "(reset-acc) | (reset-acc track) | (reset-acc :all)",
        "Reset scheduler accumulator state for the current track, a specific 0-based track, or all tracks.",
        move |args, ctx| {
            if args.is_empty() {
                let track_idx = current_track(&context_for_reset_acc);
                state_for_reset_acc.request_accumulator_reset(track_idx);
                ctx.set_status(format!("reset accumulator for track {track_idx}"));
                return Ok(EValue::Bool(true));
            }
            match &args[0] {
                EValue::Keyword(name) if name == "all" => {
                    state_for_reset_acc.request_all_accumulator_resets();
                    ctx.set_status("reset accumulators for all tracks");
                    Ok(EValue::Bool(true))
                }
                EValue::Number(track) if *track >= 0.0 => {
                    let track_idx = *track as usize;
                    state_for_reset_acc.request_accumulator_reset(track_idx);
                    ctx.set_status(format!("reset accumulator for track {track_idx}"));
                    Ok(EValue::Bool(true))
                }
                _ => Err("reset-acc expects no args, a 0-based track index, or :all".to_string()),
            }
        },
    );

    let state_for_use_acc = Arc::clone(&state);
    let context_for_use_acc = Arc::clone(&context);
    let accumulators_for_use_acc = Arc::clone(&accumulators);
    runtime.register_native_with_docs(
        "seq-use-accumulator",
        "(seq-use-accumulator name) | (seq-use-accumulator track name)",
        "Assign a built-in or scratch accumulator to the current track, or to a specific 0-based track.",
        move |args, ctx| {
            let (track_idx, label) = match args.as_slice() {
                [EValue::String(label)] => (current_track(&context_for_use_acc), label.clone()),
                [EValue::Number(track), EValue::String(label)] if *track >= 0.0 => {
                    (*track as usize, label.clone())
                }
                _ => {
                    return Err(
                        "seq-use-accumulator expects a name string or track/name".to_string()
                    )
                }
            };
            if track_idx >= state_for_use_acc.active_track_count() {
                return Err("track out of range".to_string());
            }

            let mut names = crate::accumulator::ACCUMULATOR_REGISTRY
                .iter()
                .map(|def| def.name.to_string())
                .collect::<Vec<_>>();
            let builtin_count = names.len();
            names.extend(
                accumulators_for_use_acc
                    .lock()
                    .map_err(|_| "failed to lock accumulator registry".to_string())?
                    .iter()
                    .map(|entry| entry.name.clone()),
            );
            let Some(idx) = names
                .iter()
                .position(|name| name.eq_ignore_ascii_case(&label))
            else {
                return Err(format!("unknown accumulator '{label}'"));
            };

            let tp = &state_for_use_acc.pattern.track_params[track_idx];
            tp.set_accumulator_idx(idx);
            if idx < builtin_count {
                tp.set_script_accumulator_name(None);
                if let Some(def) = crate::accumulator::ACCUMULATOR_REGISTRY.get(idx) {
                    tp.set_accum_limit(def.default_limit);
                }
            } else {
                tp.set_script_accumulator_name(Some(names[idx].clone()));
            }
            state_for_use_acc.request_accumulator_reset(track_idx);
            state_for_use_acc.publish_scheduler_snapshot();
            ctx.set_status(format!("track {track_idx} accumulator {}", names[idx]));
            Ok(EValue::String(names[idx].clone()))
        },
    );

    let state_for_use_midi_fx = Arc::clone(&state);
    let context_for_use_midi_fx = Arc::clone(&context);
    let midi_fx_for_use = Arc::clone(&midi_fx);
    runtime.register_native_with_docs(
        "seq-use-midi-fx",
        "(seq-use-midi-fx name...) | (seq-use-midi-fx track name...)",
        "Assign a scratch MIDI FX chain to the current track, or to a specific 0-based track.",
        move |args, ctx| {
            if args.is_empty() {
                return Err("seq-use-midi-fx expects at least one MIDI FX name".to_string());
            }
            let (track_idx, labels_start) = match args.first() {
                Some(EValue::Number(track)) if *track >= 0.0 => (*track as usize, 1),
                _ => (current_track(&context_for_use_midi_fx), 0),
            };
            if track_idx >= state_for_use_midi_fx.active_track_count() {
                return Err("track out of range".to_string());
            }
            let mut chain = Vec::new();
            for arg in args.iter().skip(labels_start) {
                match arg {
                    EValue::String(label) => chain.push(label.clone()),
                    _ => return Err("seq-use-midi-fx expects string MIDI FX names".to_string()),
                }
            }
            if chain.is_empty() {
                return Err("seq-use-midi-fx expects at least one MIDI FX name".to_string());
            }
            let registry = midi_fx_for_use
                .lock()
                .map_err(|_| "failed to lock MIDI FX registry".to_string())?
                .clone();
            let names = registry
                .iter()
                .map(|entry| entry.name.clone())
                .collect::<Vec<_>>();
            for label in &chain {
                if !names.iter().any(|name| name.eq_ignore_ascii_case(label)) {
                    return Err(format!("unknown MIDI FX '{label}'"));
                }
            }
            state_for_use_midi_fx.pattern.track_params[track_idx].set_midi_fx_chain(chain.clone());
            for slot in &state_for_use_midi_fx.pattern.midi_fx_slots[track_idx] {
                slot.clear();
            }
            for (slot_idx, label) in chain.iter().enumerate() {
                if slot_idx >= state_for_use_midi_fx.pattern.midi_fx_slots[track_idx].len() {
                    break;
                }
                if let Some(entry) = registry
                    .iter()
                    .find(|entry| entry.name.eq_ignore_ascii_case(label))
                {
                    let desc = crate::effects::EffectDescriptor::new(crate::effects::EffectDescriptorData {
                        name: entry.name.clone(),
                        params: entry.params.clone(),
                        input_channels: 0,
                        output_channels: 0,
                        instrument_modulators: Vec::new(),
                        declared_latency_samples: None,
                        instrument_modulation_targets: Vec::new(),
                        tensor_params: Vec::new(),
                    });
                    state_for_use_midi_fx.pattern.midi_fx_slots[track_idx][slot_idx]
                        .sync_descriptor(&desc, 0);
                }
            }
            state_for_use_midi_fx.publish_scheduler_snapshot();
            ctx.set_status(format!("track {track_idx} MIDI FX {:?}", chain));
            Ok(lisp_list(chain.into_iter().map(EValue::String).collect()))
        },
    );

    let state_for_clear_midi_fx = Arc::clone(&state);
    let context_for_clear_midi_fx = Arc::clone(&context);
    runtime.register_native_with_docs(
        "seq-clear-midi-fx",
        "(seq-clear-midi-fx) | (seq-clear-midi-fx track)",
        "Clear the MIDI FX chain for the current track or a specific 0-based track.",
        move |args, ctx| {
            let track_idx = match args.first() {
                Some(EValue::Number(track)) if *track >= 0.0 => *track as usize,
                None => current_track(&context_for_clear_midi_fx),
                _ => return Err("seq-clear-midi-fx expects no args or a track index".to_string()),
            };
            if track_idx >= state_for_clear_midi_fx.active_track_count() {
                return Err("track out of range".to_string());
            }
            state_for_clear_midi_fx.pattern.track_params[track_idx].set_midi_fx_chain(Vec::new());
            for slot in &state_for_clear_midi_fx.pattern.midi_fx_slots[track_idx] {
                slot.clear();
            }
            state_for_clear_midi_fx.publish_scheduler_snapshot();
            ctx.set_status(format!("track {track_idx} MIDI FX cleared"));
            Ok(EValue::Bool(true))
        },
    );

    let state_for_midi_fx_chain = Arc::clone(&state);
    let context_for_midi_fx_chain = Arc::clone(&context);
    runtime.register_native_with_docs(
        "seq-midi-fx-chain",
        "(seq-midi-fx-chain) | (seq-midi-fx-chain track)",
        "Return the MIDI FX chain for the current track or a specific 0-based track.",
        move |args, _ctx| {
            let track_idx = match args.first() {
                Some(EValue::Number(track)) if *track >= 0.0 => *track as usize,
                None => current_track(&context_for_midi_fx_chain),
                _ => return Err("seq-midi-fx-chain expects no args or a track index".to_string()),
            };
            if track_idx >= state_for_midi_fx_chain.active_track_count() {
                return Err("track out of range".to_string());
            }
            Ok(lisp_list(
                state_for_midi_fx_chain.pattern.track_params[track_idx]
                    .midi_fx_chain()
                    .into_iter()
                    .map(EValue::String)
                    .collect(),
            ))
        },
    );

    register_neural_authoring_natives(runtime, Arc::clone(&state));

    let state_for_set_midi_fx_param = Arc::clone(&state);
    let context_for_set_midi_fx_param = Arc::clone(&context);
    let midi_fx_for_set_param = Arc::clone(&midi_fx);
    runtime.register_native_with_docs(
        "seq-set-midi-fx-param",
        "(seq-set-midi-fx-param slot param value) | (seq-set-midi-fx-param track slot param value)",
        "Set a MIDI FX slot default parameter on the current track or a specific track.",
        move |args, ctx| {
            let (track_idx, idx) = match args.first() {
                Some(EValue::Number(track)) if args.len() >= 4 && *track >= 0.0 => {
                    (*track as usize, 1)
                }
                _ => (current_track(&context_for_set_midi_fx_param), 0),
            };
            if track_idx >= state_for_set_midi_fx_param.active_track_count() {
                return Err("track out of range".to_string());
            }
            let Some(EValue::Number(slot)) = args.get(idx) else {
                return Err("seq-set-midi-fx-param expects numeric slot".to_string());
            };
            let slot_idx = *slot as usize;
            let Some(param_ref) = args.get(idx + 1) else {
                return Err("seq-set-midi-fx-param expects param".to_string());
            };
            let value = parse_value_arg(&args, idx + 2, "MIDI FX param")?;
            let registry = midi_fx_for_set_param
                .lock()
                .map_err(|_| "failed to lock MIDI FX registry".to_string())?
                .clone();
            let param_desc = midi_fx_param_descriptor_for_slot(
                &state_for_set_midi_fx_param,
                &registry,
                track_idx,
                slot_idx,
                param_ref,
            )?;
            let param_idx = param_desc.node_param_idx as usize;
            let slot = state_for_set_midi_fx_param
                .pattern
                .midi_fx_slots
                .get(track_idx)
                .and_then(|slots| slots.get(slot_idx))
                .ok_or_else(|| "MIDI FX slot out of range".to_string())?;
            slot.defaults.set(param_idx, param_desc.clamp(value));
            state_for_set_midi_fx_param.publish_scheduler_snapshot();
            ctx.set_status(format!(
                "track {track_idx} MIDI FX slot {slot_idx} param {param_idx}"
            ));
            Ok(EValue::Number(slot.defaults.get(param_idx) as f64))
        },
    );

    let state_for_plock_midi_fx = Arc::clone(&state);
    let context_for_plock_midi_fx = Arc::clone(&context);
    let midi_fx_for_plock = Arc::clone(&midi_fx);
    runtime.register_native_with_docs(
        "seq-plock-midi-fx",
        "(seq-plock-midi-fx step slot param value) | (seq-plock-midi-fx track step slot param value)",
        "Set a MIDI FX parameter p-lock on a step.",
        move |args, ctx| {
            let (track_idx, idx) = match args.first() {
                Some(EValue::Number(track)) if args.len() >= 5 && *track >= 0.0 => {
                    (*track as usize, 1)
                }
                _ => (current_track(&context_for_plock_midi_fx), 0),
            };
            if track_idx >= state_for_plock_midi_fx.active_track_count() {
                return Err("track out of range".to_string());
            }
            let Some(EValue::Number(step)) = args.get(idx) else {
                return Err("seq-plock-midi-fx expects numeric step".to_string());
            };
            let Some(EValue::Number(slot)) = args.get(idx + 1) else {
                return Err("seq-plock-midi-fx expects numeric slot".to_string());
            };
            let step_idx = (*step as usize).min(crate::sequencer::MAX_STEPS - 1);
            let slot_idx = *slot as usize;
            let Some(param_ref) = args.get(idx + 2) else {
                return Err("seq-plock-midi-fx expects param".to_string());
            };
            let value = parse_value_arg(&args, idx + 3, "MIDI FX p-lock")?;
            let registry = midi_fx_for_plock
                .lock()
                .map_err(|_| "failed to lock MIDI FX registry".to_string())?
                .clone();
            let param_desc = midi_fx_param_descriptor_for_slot(
                &state_for_plock_midi_fx,
                &registry,
                track_idx,
                slot_idx,
                param_ref,
            )?;
            let param_idx = param_desc.node_param_idx as usize;
            let slot = state_for_plock_midi_fx
                .pattern
                .midi_fx_slots
                .get(track_idx)
                .and_then(|slots| slots.get(slot_idx))
                .ok_or_else(|| "MIDI FX slot out of range".to_string())?;
            slot.set_plock(step_idx, param_idx, param_desc.clamp(value));
            state_for_plock_midi_fx.publish_scheduler_snapshot();
            ctx.set_status(format!(
                "track {track_idx} step {step_idx} MIDI FX slot {slot_idx} param {param_idx}"
            ));
            Ok(EValue::Bool(true))
        },
    );

    let state_for_midi_fx_position = Arc::clone(&state);
    let context_for_midi_fx_position = Arc::clone(&context);
    runtime.register_native_with_docs(
        "seq-set-midi-fx-position",
        "(seq-set-midi-fx-position :post-accumulator) | (seq-set-midi-fx-position track :post-accumulator)",
        "Set whether the track MIDI FX chain runs before or after the visible accumulator slot.",
        move |args, ctx| {
            if args.is_empty() {
                return Err("seq-set-midi-fx-position expects a position".to_string());
            }
            let (track_idx, pos_idx) = match args.first() {
                Some(EValue::Number(track)) if *track >= 0.0 => (*track as usize, 1),
                _ => (current_track(&context_for_midi_fx_position), 0),
            };
            if track_idx >= state_for_midi_fx_position.active_track_count() {
                return Err("track out of range".to_string());
            }
            let position = match args.get(pos_idx) {
                Some(EValue::Keyword(name)) | Some(EValue::String(name))
                    if name == "post-accumulator" || name == "post" =>
                {
                    crate::sequencer::MidiFxPosition::PostAccumulator
                }
                Some(EValue::Keyword(name)) | Some(EValue::String(name))
                    if name == "pre-accumulator" || name == "pre" =>
                {
                    return Err(
                        "pre-accumulator MIDI FX position is not implemented yet".to_string()
                    );
                }
                _ => {
                    return Err(
                        "seq-set-midi-fx-position expects :pre-accumulator or :post-accumulator"
                            .to_string(),
                    )
                }
            };
            state_for_midi_fx_position.pattern.track_params[track_idx]
                .set_midi_fx_position(position);
            state_for_midi_fx_position.publish_scheduler_snapshot();
            ctx.set_status(format!("track {track_idx} MIDI FX position {position:?}"));
            Ok(EValue::Bool(true))
        },
    );

    let acc_eval_for_suppress = Arc::clone(&accumulator_eval);
    runtime.register_native_with_docs(
        "acc-suppress",
        "(acc-suppress)",
        "Suppress the source trigger for the current accumulator evaluation.",
        move |_args, _ctx| {
            let mut guard = acc_eval_for_suppress
                .lock()
                .map_err(|_| "failed to lock accumulator eval context".to_string())?;
            let Some(eval) = guard.as_mut() else {
                return Err("accumulator context not active".to_string());
            };
            eval.suppressed = true;
            Ok(EValue::Bool(true))
        },
    );

    let acc_eval_for_chord = Arc::clone(&accumulator_eval);
    runtime.register_native_with_docs(
        "acc-chord",
        "(acc-chord)",
        "Return the current trigger chord as a list of transpose values.",
        move |_args, _ctx| {
            let guard = acc_eval_for_chord
                .lock()
                .map_err(|_| "failed to lock accumulator eval context".to_string())?;
            let Some(eval) = guard.as_ref() else {
                return Err("accumulator context not active".to_string());
            };
            Ok(lisp_list(
                eval.chord
                    .iter()
                    .map(|note| EValue::Number(*note as f64))
                    .collect(),
            ))
        },
    );

    let acc_eval_for_chord_durations = Arc::clone(&accumulator_eval);
    runtime.register_native_with_docs(
        "acc-chord-durations",
        "(acc-chord-durations)",
        "Return the current trigger chord note durations in source step units.",
        move |_args, _ctx| {
            let guard = acc_eval_for_chord_durations
                .lock()
                .map_err(|_| "failed to lock accumulator eval context".to_string())?;
            let Some(eval) = guard.as_ref() else {
                return Err("accumulator context not active".to_string());
            };
            let durations = accumulator_chord_notes(eval)
                .into_iter()
                .map(|note| EValue::Number(note.duration_steps as f64))
                .collect();
            Ok(lisp_list(durations))
        },
    );

    let acc_eval_for_arp_count = Arc::clone(&accumulator_eval);
    runtime.register_native_with_docs(
        "acc-arp-count",
        "(acc-arp-count :16)",
        "Return the number of arp ticks needed to cover the current chord durations at a timebase.",
        move |args, _ctx| {
            let guard = acc_eval_for_arp_count
                .lock()
                .map_err(|_| "failed to lock accumulator eval context".to_string())?;
            let Some(eval) = guard.as_ref() else {
                return Err("accumulator context not active".to_string());
            };
            let timebase = parse_timebase_arg(&args, 0)?;
            let rate_beats = timebase.step_beats(eval.num_steps).max(0.0) as f32;
            Ok(EValue::Number(
                accumulator_arp_count(eval, rate_beats) as f64
            ))
        },
    );

    let acc_eval_for_arp_note = Arc::clone(&accumulator_eval);
    runtime.register_native_with_docs(
        "acc-arp-note",
        "(acc-arp-note :16 tick)",
        "Return the chord note for an arp tick at a timebase, or nil once that note's duration has ended.",
        move |args, _ctx| {
            let guard = acc_eval_for_arp_note
                .lock()
                .map_err(|_| "failed to lock accumulator eval context".to_string())?;
            let Some(eval) = guard.as_ref() else {
                return Err("accumulator context not active".to_string());
            };
            let timebase = parse_timebase_arg(&args, 0)?;
            let Some(EValue::Number(tick)) = args.get(1) else {
                return Err("acc-arp-note expects numeric tick".to_string());
            };
            if *tick < 0.0 {
                return Ok(EValue::Nil);
            }
            let rate_beats = timebase.step_beats(eval.num_steps).max(0.0) as f32;
            Ok(accumulator_arp_note(eval, rate_beats, *tick as usize)
                .map(|note| EValue::Number(note as f64))
                .unwrap_or(EValue::Nil))
        },
    );

    let acc_eval_for_arp_emit = Arc::clone(&accumulator_eval);
    runtime.register_native_with_docs(
        "acc-arp-emit",
        "(acc-arp-emit :16 tick :vel 0.8 ...)",
        "Emit one duration-aware arpeggiated note for a tick. Returns false when that note lane has ended.",
        move |args, _ctx| {
            let mut guard = acc_eval_for_arp_emit
                .lock()
                .map_err(|_| "failed to lock accumulator eval context".to_string())?;
            let Some(eval) = guard.as_mut() else {
                return Err("accumulator context not active".to_string());
            };
            let timebase = parse_timebase_arg(&args, 0)?;
            let Some(EValue::Number(tick)) = args.get(1) else {
                return Err("acc-arp-emit expects numeric tick".to_string());
            };
            if *tick < 0.0 {
                return Ok(EValue::Bool(false));
            }
            let rate_beats = timebase.step_beats(eval.num_steps).max(0.0) as f32;
            let Some(note) = accumulator_arp_note(eval, rate_beats, *tick as usize) else {
                return Ok(EValue::Bool(false));
            };

            let mut resolved = eval.resolved;
            resolved.transpose = note;
            if eval.step_beats > 0.0 {
                resolved.duration = (rate_beats / eval.step_beats).max(0.0);
            }
            let mut chord = Vec::new();
            let mut chord_durations = Vec::new();
            let (target_track, origin_note) =
                apply_acc_emit_overrides(&args, 2, &mut resolved, &mut chord, &mut chord_durations)?;
            eval.emitted.push(EmittedAccumulatorEvent {
                origin_note,
                offset_beats: *tick as f32 * rate_beats,
                track: target_track,
                resolved,
                chord,
                chord_durations,
                chord_step_transpose: eval.chord_step_transpose,
                effect_params: eval.effect_params.clone(),
                instrument_params: eval.instrument_params.clone(),
                named_params: Vec::new(),
            });
            Ok(EValue::Bool(true))
        },
    );

    let acc_eval_for_emit = Arc::clone(&accumulator_eval);
    runtime.register_native_with_docs(
        "acc-emit",
        "(acc-emit offset :vel value :note transpose ...) | (acc-emit :16 value ...)",
        "Emit a derived trigger at a musical offset. Numeric offsets use the source step's timebase; an initial timebase keyword overrides that unit.",
        move |args, _ctx| {
            let mut guard = acc_eval_for_emit
                .lock()
                .map_err(|_| "failed to lock accumulator eval context".to_string())?;
            let Some(eval) = guard.as_mut() else {
                return Err("accumulator context not active".to_string());
            };
            let (offset_beats, idx) = parse_acc_emit_offset(&args, eval.step_beats, eval.num_steps)?;
            let mut resolved = eval.resolved;
            let mut chord = eval.chord.clone();
            let mut chord_durations = eval.chord_durations.clone();
            let chord_step_transpose = eval.chord_step_transpose;
            let (target_track, origin_note) =
                apply_acc_emit_overrides(&args, idx, &mut resolved, &mut chord, &mut chord_durations)?;
            eval.emitted.push(EmittedAccumulatorEvent {
                origin_note,
                offset_beats,
                track: target_track,
                resolved,
                chord,
                chord_durations,
                chord_step_transpose,
                effect_params: eval.effect_params.clone(),
                instrument_params: eval.instrument_params.clone(),
                named_params: Vec::new(),
            });
            Ok(EValue::Bool(true))
        },
    );

    let fx_eval_for_suppress = Arc::clone(&accumulator_eval);
    runtime.register_native_with_docs(
        "fx-suppress",
        "(fx-suppress)",
        "Suppress the input event for the current MIDI FX evaluation.",
        move |_args, _ctx| eval_suppress_current_event(&fx_eval_for_suppress, "MIDI FX"),
    );

    let fx_eval_for_emit = Arc::clone(&accumulator_eval);
    runtime.register_native_with_docs(
        "fx-emit",
        "(fx-emit offset :vel value :note transpose ...) | (fx-emit :16 value ...)",
        "Emit a derived MIDI FX event at a musical offset.",
        move |args, _ctx| eval_emit_current_event(&fx_eval_for_emit, &args, "MIDI FX"),
    );

    let fx_eval_for_arp_count = Arc::clone(&accumulator_eval);
    runtime.register_native_with_docs(
        "fx-arp-count",
        "(fx-arp-count :16)",
        "Return the number of arp ticks for the current MIDI FX note spans at a timebase.",
        move |args, _ctx| eval_arp_count_current_event(&fx_eval_for_arp_count, &args, "MIDI FX"),
    );

    let fx_eval_for_arp_note = Arc::clone(&accumulator_eval);
    runtime.register_native_with_docs(
        "fx-arp-note",
        "(fx-arp-note :16 tick)",
        "Return the note for an arp tick at a timebase, or nil once that note lane has ended.",
        move |args, _ctx| eval_arp_note_current_event(&fx_eval_for_arp_note, &args, "MIDI FX"),
    );

    let fx_eval_for_arp_emit = Arc::clone(&accumulator_eval);
    runtime.register_native_with_docs(
        "fx-arp-emit",
        "(fx-arp-emit :16 tick :vel 0.8 ...)",
        "Emit one duration-aware arpeggiated MIDI FX event for a tick.",
        move |args, _ctx| eval_arp_emit_current_event(&fx_eval_for_arp_emit, &args, "MIDI FX"),
    );

    let fx_eval_for_time = Arc::clone(&accumulator_eval);
    runtime.register_native_with_docs(
        "fx-time",
        "(fx-time :16) | (fx-time :8t units)",
        "Return a duration in beats for a MIDI FX timebase and optional unit count.",
        move |args, _ctx| eval_fx_time(&fx_eval_for_time, &args),
    );

    let fx_eval_for_source_time = Arc::clone(&accumulator_eval);
    runtime.register_native_with_docs(
        "fx-source-time",
        "(fx-source-time) | (fx-source-time units)",
        "Return a duration in beats for the current source step and optional unit count.",
        move |args, _ctx| eval_fx_source_time(&fx_eval_for_source_time, &args),
    );

    let fx_eval_for_phase_time = Arc::clone(&accumulator_eval);
    runtime.register_native_with_docs(
        "fx-phase-time",
        "(fx-phase-time)",
        "Return the current MIDI FX scheduling phase in beats. Live quantized triggers advance this across repeated invocations.",
        move |_args, _ctx| eval_fx_phase_time(&fx_eval_for_phase_time),
    );

    let fx_eval_for_phase_tick = Arc::clone(&accumulator_eval);
    runtime.register_native_with_docs(
        "fx-phase-tick",
        "(fx-phase-tick :16)",
        "Return the current MIDI FX scheduling phase as a tick index at the given timebase.",
        move |args, _ctx| eval_fx_phase_tick(&fx_eval_for_phase_tick, &args),
    );

    let fx_eval_for_param = Arc::clone(&accumulator_eval);
    runtime.register_native_with_docs(
        "fx-param",
        "(fx-param \"name\") | (fx-param index)",
        "Read the current MIDI FX slot parameter value, resolving the current step's p-lock over the slot default.",
        move |args, _ctx| eval_midi_fx_param(&fx_eval_for_param, &args),
    );

    let fx_eval_for_track = Arc::clone(&accumulator_eval);
    runtime.register_native_with_docs(
        "fx-track",
        "(fx-track)",
        "Return the zero-based source track for the current MIDI FX event.",
        move |_args, _ctx| eval_midi_fx_track(&fx_eval_for_track),
    );

    let fx_eval_for_velocity = Arc::clone(&accumulator_eval);
    runtime.register_native_with_docs(
        "fx-velocity",
        "(fx-velocity)",
        "Return the resolved velocity for the current MIDI FX event.",
        move |_args, _ctx| eval_midi_fx_velocity(&fx_eval_for_velocity),
    );

    let fx_eval_for_arp_emit_directed = Arc::clone(&accumulator_eval);
    runtime.register_native_with_docs(
        "fx-arp-emit-directed",
        "(fx-arp-emit-directed rate tick direction :vel 0.8 ...)",
        "Emit one arpeggiated MIDI FX note with direction 0=up, 1=down, 2=up-down, 3=random.",
        move |args, _ctx| {
            eval_arp_emit_directed_current_event(&fx_eval_for_arp_emit_directed, &args, "MIDI FX")
        },
    );

    let fx_eval_for_note_count = Arc::clone(&accumulator_eval);
    runtime.register_native_with_docs(
        "fx-note-count",
        "(fx-note-count)",
        "Return the number of notes available to the current MIDI FX event.",
        move |_args, _ctx| {
            let guard = fx_eval_for_note_count
                .lock()
                .map_err(|_| "failed to lock MIDI FX eval context".to_string())?;
            let Some(eval) = guard.as_ref() else {
                return Err("MIDI FX context not active".to_string());
            };
            let count = eval
                .note_spans
                .as_ref()
                .map(|spans| spans.len())
                .unwrap_or_else(|| accumulator_chord_notes(eval).len());
            Ok(EValue::Number(count as f64))
        },
    );

    let fx_eval_for_note = Arc::clone(&accumulator_eval);
    runtime.register_native_with_docs(
        "fx-note",
        "(fx-note index)",
        "Return the transpose value for a note in the current MIDI FX event.",
        move |args, _ctx| eval_note_span_field(&fx_eval_for_note, &args, FxNoteField::Transpose),
    );

    let fx_eval_for_note_start = Arc::clone(&accumulator_eval);
    runtime.register_native_with_docs(
        "fx-note-start",
        "(fx-note-start index)",
        "Return a note start time in beats relative to the current MIDI FX event.",
        move |args, _ctx| eval_note_span_field(&fx_eval_for_note_start, &args, FxNoteField::Start),
    );

    let fx_eval_for_note_end = Arc::clone(&accumulator_eval);
    runtime.register_native_with_docs(
        "fx-note-end",
        "(fx-note-end index)",
        "Return a note end time in beats relative to the current MIDI FX event.",
        move |args, _ctx| eval_note_span_field(&fx_eval_for_note_end, &args, FxNoteField::End),
    );

    let fx_eval_for_notes = Arc::clone(&accumulator_eval);
    runtime.register_native_with_docs(
        "fx-notes",
        "(fx-notes)",
        "Return notes as maps with :note, :start, :end, and :origin-note. Preserve :origin-note through transforms and pass it to fx-emit to retain live expression ownership.",
        move |_args, _ctx| eval_note_spans_as_list(&fx_eval_for_notes),
    );

    let fx_eval_for_state_get = Arc::clone(&accumulator_eval);
    let fx_state_for_get = Arc::clone(&midi_fx_state);
    runtime.register_native_with_docs(
        "fx-state-get",
        "(fx-state-get key) | (fx-state-get key default)",
        "Read persistent per-track/per-MIDI-FX state for the current MIDI FX callback.",
        move |args, _ctx| eval_midi_fx_state_get(&fx_eval_for_state_get, &fx_state_for_get, &args),
    );

    let fx_eval_for_state_set = Arc::clone(&accumulator_eval);
    let fx_state_for_set = Arc::clone(&midi_fx_state);
    runtime.register_native_with_docs(
        "fx-state-set",
        "(fx-state-set key value)",
        "Write persistent per-track/per-MIDI-FX state for the current MIDI FX callback.",
        move |args, _ctx| eval_midi_fx_state_set(&fx_eval_for_state_set, &fx_state_for_set, &args),
    );

    let acc_eval_for_set_step = Arc::clone(&accumulator_eval);
    runtime.register_native_with_docs(
        "acc-set-step-param",
        "(acc-set-step-param :param value)",
        "Set a resolved step parameter for the current accumulator trigger only.",
        move |args, _ctx| {
            let param = parse_step_param_arg(&args, 0)?;
            let value = parse_value_arg(&args, 1, "step param")?;
            let mut guard = acc_eval_for_set_step
                .lock()
                .map_err(|_| "failed to lock accumulator eval context".to_string())?;
            let Some(eval) = guard.as_mut() else {
                return Err("accumulator context not active".to_string());
            };
            apply_step_param_set(&mut eval.resolved, param, value);
            Ok(EValue::Bool(true))
        },
    );

    let acc_eval_for_add_step = Arc::clone(&accumulator_eval);
    runtime.register_native_with_docs(
        "acc-add-step-param",
        "(acc-add-step-param :param delta)",
        "Add a delta to a resolved step parameter for the current accumulator trigger only.",
        move |args, _ctx| {
            let param = parse_step_param_arg(&args, 0)?;
            let delta = parse_value_arg(&args, 1, "step param delta")?;
            let mut guard = acc_eval_for_add_step
                .lock()
                .map_err(|_| "failed to lock accumulator eval context".to_string())?;
            let Some(eval) = guard.as_mut() else {
                return Err("accumulator context not active".to_string());
            };
            apply_step_param_add(&mut eval.resolved, param, delta);
            Ok(EValue::Bool(true))
        },
    );

    let acc_eval_for_scale_step = Arc::clone(&accumulator_eval);
    runtime.register_native_with_docs(
        "acc-scale-step-param",
        "(acc-scale-step-param :param factor)",
        "Scale a resolved step parameter for the current accumulator trigger only.",
        move |args, _ctx| {
            let param = parse_step_param_arg(&args, 0)?;
            let factor = parse_value_arg(&args, 1, "step param factor")?;
            let mut guard = acc_eval_for_scale_step
                .lock()
                .map_err(|_| "failed to lock accumulator eval context".to_string())?;
            let Some(eval) = guard.as_mut() else {
                return Err("accumulator context not active".to_string());
            };
            apply_step_param_scale(&mut eval.resolved, param, factor);
            Ok(EValue::Bool(true))
        },
    );

    let acc_eval_for_effect = Arc::clone(&accumulator_eval);
    let metadata_for_acc_effect = Arc::clone(&metadata);
    let context_for_acc_effect = Arc::clone(&context);
    runtime.register_native_with_docs(
        "acc-set-effect-param",
        "(acc-set-effect-param ref normalized) | (acc-set-effect-param slot param-index normalized)",
        "Set an effect parameter for the current accumulator trigger using a normalized 0.0..1.0 value.",
        move |args, _ctx| {
            let (slot_idx, param_idx, value_idx) = parse_effect_param_target_arg(&args, 0)?;
            let normalized = parse_normalized_arg(&args, value_idx, "effect param")?;
            let mut guard = acc_eval_for_effect
                .lock()
                .map_err(|_| "failed to lock accumulator eval context".to_string())?;
            let Some(eval) = guard.as_mut() else {
                return Err("accumulator context not active".to_string());
            };
            let track_idx = current_track(&context_for_acc_effect);
            let param_desc = accumulator_effect_param_desc(
                &metadata_for_acc_effect,
                track_idx,
                slot_idx,
                param_idx,
            )?;
            set_effect_param_normalized(eval, slot_idx, param_idx, normalized, &param_desc)?;
            Ok(EValue::Bool(true))
        },
    );

    let acc_eval_for_add_effect = Arc::clone(&accumulator_eval);
    let metadata_for_add_acc_effect = Arc::clone(&metadata);
    let context_for_add_acc_effect = Arc::clone(&context);
    runtime.register_native_with_docs(
        "acc-add-effect-param",
        "(acc-add-effect-param ref normalized-delta) | (acc-add-effect-param slot param-index normalized-delta)",
        "Add a normalized delta to the current resolved effect parameter for this accumulator trigger.",
        move |args, _ctx| {
            let (slot_idx, param_idx, value_idx) = parse_effect_param_target_arg(&args, 0)?;
            let normalized_delta = parse_value_arg(&args, value_idx, "effect param delta")?;
            let mut guard = acc_eval_for_add_effect
                .lock()
                .map_err(|_| "failed to lock accumulator eval context".to_string())?;
            let Some(eval) = guard.as_mut() else {
                return Err("accumulator context not active".to_string());
            };
            let track_idx = current_track(&context_for_add_acc_effect);
            let param_desc = accumulator_effect_param_desc(
                &metadata_for_add_acc_effect,
                track_idx,
                slot_idx,
                param_idx,
            )?;
            add_effect_param_normalized(
                eval,
                slot_idx,
                param_idx,
                normalized_delta,
                &param_desc,
            )?;
            Ok(EValue::Bool(true))
        },
    );

    let acc_eval_for_effect_raw = Arc::clone(&accumulator_eval);
    let metadata_for_acc_effect_raw = Arc::clone(&metadata);
    let context_for_acc_effect_raw = Arc::clone(&context);
    runtime.register_native_with_docs(
        "acc-set-effect-param-raw",
        "(acc-set-effect-param-raw ref value) | (acc-set-effect-param-raw slot param-index value)",
        "Set an effect parameter for the current accumulator trigger using a raw stored value.",
        move |args, _ctx| {
            let (slot_idx, param_idx, value_idx) = parse_effect_param_target_arg(&args, 0)?;
            let value = parse_value_arg(&args, value_idx, "effect param")?;
            let mut guard = acc_eval_for_effect_raw
                .lock()
                .map_err(|_| "failed to lock accumulator eval context".to_string())?;
            let Some(eval) = guard.as_mut() else {
                return Err("accumulator context not active".to_string());
            };
            let track_idx = current_track(&context_for_acc_effect_raw);
            let param_desc = accumulator_effect_param_desc(
                &metadata_for_acc_effect_raw,
                track_idx,
                slot_idx,
                param_idx,
            )?;
            set_effect_param_raw(eval, slot_idx, param_idx, value, &param_desc)?;
            Ok(EValue::Bool(true))
        },
    );

    let acc_eval_for_add_effect_raw = Arc::clone(&accumulator_eval);
    let metadata_for_add_acc_effect_raw = Arc::clone(&metadata);
    let context_for_add_acc_effect_raw = Arc::clone(&context);
    runtime.register_native_with_docs(
        "acc-add-effect-param-raw",
        "(acc-add-effect-param-raw ref delta) | (acc-add-effect-param-raw slot param-index delta)",
        "Add a raw delta to the current resolved effect parameter for this accumulator trigger.",
        move |args, _ctx| {
            let (slot_idx, param_idx, value_idx) = parse_effect_param_target_arg(&args, 0)?;
            let delta = parse_value_arg(&args, value_idx, "effect param delta")?;
            let mut guard = acc_eval_for_add_effect_raw
                .lock()
                .map_err(|_| "failed to lock accumulator eval context".to_string())?;
            let Some(eval) = guard.as_mut() else {
                return Err("accumulator context not active".to_string());
            };
            let track_idx = current_track(&context_for_add_acc_effect_raw);
            let param_desc = accumulator_effect_param_desc(
                &metadata_for_add_acc_effect_raw,
                track_idx,
                slot_idx,
                param_idx,
            )?;
            add_effect_param_raw(eval, slot_idx, param_idx, delta, &param_desc)?;
            Ok(EValue::Bool(true))
        },
    );

    let acc_eval_for_effect_alias = Arc::clone(&accumulator_eval);
    let metadata_for_acc_effect_alias = Arc::clone(&metadata);
    let context_for_acc_effect_alias = Arc::clone(&context);
    runtime.register_native_with_docs(
        "acc-plock-effect",
        "(acc-plock-effect ref normalized) | (acc-plock-effect slot param-index normalized)",
        "Alias for acc-set-effect-param using normalized values.",
        move |args, _ctx| {
            let (slot_idx, param_idx, value_idx) = parse_effect_param_target_arg(&args, 0)?;
            let normalized = parse_normalized_arg(&args, value_idx, "effect param")?;
            let mut guard = acc_eval_for_effect_alias
                .lock()
                .map_err(|_| "failed to lock accumulator eval context".to_string())?;
            let Some(eval) = guard.as_mut() else {
                return Err("accumulator context not active".to_string());
            };
            let track_idx = current_track(&context_for_acc_effect_alias);
            let param_desc = accumulator_effect_param_desc(
                &metadata_for_acc_effect_alias,
                track_idx,
                slot_idx,
                param_idx,
            )?;
            set_effect_param_normalized(eval, slot_idx, param_idx, normalized, &param_desc)?;
            Ok(EValue::Bool(true))
        },
    );

    let acc_eval_for_effect_alias_raw = Arc::clone(&accumulator_eval);
    let metadata_for_acc_effect_alias_raw = Arc::clone(&metadata);
    let context_for_acc_effect_alias_raw = Arc::clone(&context);
    runtime.register_native_with_docs(
        "acc-plock-effect-raw",
        "(acc-plock-effect-raw ref value) | (acc-plock-effect-raw slot param-index value)",
        "Alias for acc-set-effect-param-raw.",
        move |args, _ctx| {
            let (slot_idx, param_idx, value_idx) = parse_effect_param_target_arg(&args, 0)?;
            let value = parse_value_arg(&args, value_idx, "effect param")?;
            let mut guard = acc_eval_for_effect_alias_raw
                .lock()
                .map_err(|_| "failed to lock accumulator eval context".to_string())?;
            let Some(eval) = guard.as_mut() else {
                return Err("accumulator context not active".to_string());
            };
            let track_idx = current_track(&context_for_acc_effect_alias_raw);
            let param_desc = accumulator_effect_param_desc(
                &metadata_for_acc_effect_alias_raw,
                track_idx,
                slot_idx,
                param_idx,
            )?;
            set_effect_param_raw(eval, slot_idx, param_idx, value, &param_desc)?;
            Ok(EValue::Bool(true))
        },
    );

    let acc_eval_for_instrument = Arc::clone(&accumulator_eval);
    let metadata_for_acc_instrument = Arc::clone(&metadata);
    let context_for_acc_instrument = Arc::clone(&context);
    runtime.register_native_with_docs(
        "acc-set-instrument-param",
        "(acc-set-instrument-param ref normalized) | (acc-set-instrument-param param-index normalized)",
        "Set an instrument parameter for the current accumulator trigger using a normalized 0.0..1.0 value.",
        move |args, _ctx| {
            let (param_idx, value_idx) = parse_instrument_param_target_arg(&args, 0)?;
            let normalized = parse_normalized_arg(&args, value_idx, "instrument param")?;
            let mut guard = acc_eval_for_instrument
                .lock()
                .map_err(|_| "failed to lock accumulator eval context".to_string())?;
            let Some(eval) = guard.as_mut() else {
                return Err("accumulator context not active".to_string());
            };
            let track_idx = current_track(&context_for_acc_instrument);
            let param_desc =
                accumulator_instrument_param_desc(&metadata_for_acc_instrument, track_idx, param_idx)?;
            set_instrument_param_normalized(eval, param_idx, normalized, &param_desc)?;
            Ok(EValue::Bool(true))
        },
    );

    let acc_eval_for_add_instrument = Arc::clone(&accumulator_eval);
    let metadata_for_add_acc_instrument = Arc::clone(&metadata);
    let context_for_add_acc_instrument = Arc::clone(&context);
    runtime.register_native_with_docs(
        "acc-add-instrument-param",
        "(acc-add-instrument-param ref normalized-delta) | (acc-add-instrument-param param-index normalized-delta)",
        "Add a normalized delta to the current resolved instrument parameter for this accumulator trigger.",
        move |args, _ctx| {
            let (param_idx, value_idx) = parse_instrument_param_target_arg(&args, 0)?;
            let normalized_delta = parse_value_arg(&args, value_idx, "instrument param delta")?;
            let mut guard = acc_eval_for_add_instrument
                .lock()
                .map_err(|_| "failed to lock accumulator eval context".to_string())?;
            let Some(eval) = guard.as_mut() else {
                return Err("accumulator context not active".to_string());
            };
            let track_idx = current_track(&context_for_add_acc_instrument);
            let param_desc = accumulator_instrument_param_desc(
                &metadata_for_add_acc_instrument,
                track_idx,
                param_idx,
            )?;
            add_instrument_param_normalized(eval, param_idx, normalized_delta, &param_desc)?;
            Ok(EValue::Bool(true))
        },
    );

    let acc_eval_for_instrument_raw = Arc::clone(&accumulator_eval);
    let metadata_for_acc_instrument_raw = Arc::clone(&metadata);
    let context_for_acc_instrument_raw = Arc::clone(&context);
    runtime.register_native_with_docs(
        "acc-set-instrument-param-raw",
        "(acc-set-instrument-param-raw ref value) | (acc-set-instrument-param-raw param-index value)",
        "Set an instrument parameter for the current accumulator trigger using a raw stored value.",
        move |args, _ctx| {
            let (param_idx, value_idx) = parse_instrument_param_target_arg(&args, 0)?;
            let value = parse_value_arg(&args, value_idx, "instrument param")?;
            let mut guard = acc_eval_for_instrument_raw
                .lock()
                .map_err(|_| "failed to lock accumulator eval context".to_string())?;
            let Some(eval) = guard.as_mut() else {
                return Err("accumulator context not active".to_string());
            };
            let track_idx = current_track(&context_for_acc_instrument_raw);
            let param_desc = accumulator_instrument_param_desc(
                &metadata_for_acc_instrument_raw,
                track_idx,
                param_idx,
            )?;
            set_instrument_param_raw(eval, param_idx, value, &param_desc)?;
            Ok(EValue::Bool(true))
        },
    );

    let acc_eval_for_add_instrument_raw = Arc::clone(&accumulator_eval);
    let metadata_for_add_acc_instrument_raw = Arc::clone(&metadata);
    let context_for_add_acc_instrument_raw = Arc::clone(&context);
    runtime.register_native_with_docs(
        "acc-add-instrument-param-raw",
        "(acc-add-instrument-param-raw ref delta) | (acc-add-instrument-param-raw param-index delta)",
        "Add a raw delta to the current resolved instrument parameter for this accumulator trigger.",
        move |args, _ctx| {
            let (param_idx, value_idx) = parse_instrument_param_target_arg(&args, 0)?;
            let delta = parse_value_arg(&args, value_idx, "instrument param delta")?;
            let mut guard = acc_eval_for_add_instrument_raw
                .lock()
                .map_err(|_| "failed to lock accumulator eval context".to_string())?;
            let Some(eval) = guard.as_mut() else {
                return Err("accumulator context not active".to_string());
            };
            let track_idx = current_track(&context_for_add_acc_instrument_raw);
            let param_desc = accumulator_instrument_param_desc(
                &metadata_for_add_acc_instrument_raw,
                track_idx,
                param_idx,
            )?;
            add_instrument_param_raw(eval, param_idx, delta, &param_desc)?;
            Ok(EValue::Bool(true))
        },
    );

    let context_for_track = Arc::clone(&context);
    runtime.register_native_with_docs(
        "seq-current-track",
        "(seq-current-track)",
        "Return the current 0-based track index for the scratch context.",
        move |_args, _ctx| Ok(EValue::Number(current_track(&context_for_track) as f64)),
    );

    let state_for_set_track = Arc::clone(&state);
    let context_for_set_track = Arc::clone(&context);
    runtime.register_native_with_docs(
        "seq-set-current-track",
        "(seq-set-current-track track)",
        "Set the current 0-based track index for subsequent scratch operations.",
        move |args, ctx| {
            let Some(EValue::Number(track)) = args.first() else {
                return Err("expected 0-based track index".to_string());
            };
            let track = *track as isize;
            if track < 0 {
                return Err("track indices must be >= 0".to_string());
            }
            let track_count = state_for_set_track.active_track_count() as isize;
            if track >= track_count {
                return Err(format!("track out of range (0..{})", track_count - 1));
            }
            let track_idx = track as usize;
            if let Ok(mut eval_ctx) = context_for_set_track.lock() {
                eval_ctx.track = track_idx;
            }
            ctx.set_status(format!("current track {}", track));
            Ok(EValue::Number(track as f64))
        },
    );

    let state_for_host_set_track = Arc::clone(&state);
    let context_for_host_set_track = Arc::clone(&context);
    runtime.register_native("__host-set-current-track", move |args, _ctx| {
        let Some(EValue::Number(track)) = args.first() else {
            return Err("expected 0-based track index".to_string());
        };
        let track = *track as isize;
        if track < 0 {
            return Err("track indices must be >= 0".to_string());
        }
        let track_count = state_for_host_set_track.active_track_count() as isize;
        if track >= track_count {
            return Err(format!("track out of range (0..{})", track_count - 1));
        }
        if let Ok(mut eval_ctx) = context_for_host_set_track.lock() {
            eval_ctx.track = track as usize;
        }
        Ok(EValue::Number(track as f64))
    });
    runtime.document_symbol(
        "__host-set-current-track",
        "(__host-set-current-track track)",
        "Internal host hook that updates the scratch evaluation context's current track.",
    );

    let context_for_step = Arc::clone(&context);
    runtime.register_native_with_docs(
        "seq-current-step",
        "(seq-current-step)",
        "Return the current 0-based step index for the scratch context.",
        move |_args, _ctx| Ok(EValue::Number(current_step(&context_for_step) as f64)),
    );

    let context_for_host_set_step = Arc::clone(&context);
    runtime.register_native("__host-set-current-step", move |args, _ctx| {
        let Some(EValue::Number(step)) = args.first() else {
            return Err("expected 0-based step index".to_string());
        };
        let step = *step as isize;
        if step < 0 {
            return Err("step indices must be >= 0".to_string());
        }
        if let Ok(mut eval_ctx) = context_for_host_set_step.lock() {
            eval_ctx.cursor_step = step as usize;
        }
        Ok(EValue::Number(step as f64))
    });
    runtime.document_symbol(
        "__host-set-current-step",
        "(__host-set-current-step step)",
        "Internal host hook that updates the scratch evaluation context's current step.",
    );

    let state_for_steps = Arc::clone(&state);
    let context_for_steps = Arc::clone(&context);
    runtime.register_native_with_docs(
        "seq-num-steps",
        "(seq-num-steps)",
        "Return the number of steps in the current track.",
        move |_args, _ctx| {
            let track = current_track(&context_for_steps);
            Ok(EValue::Number(
                state_for_steps.pattern.track_params[track].get_num_steps() as f64,
            ))
        },
    );

    let state_for_toggle = Arc::clone(&state);
    let context_for_toggle = Arc::clone(&context);
    runtime.register_native_with_docs(
        "seq-toggle-step",
        "(seq-toggle-step step)",
        "Toggle the active state of a 0-based step in the current track.",
        move |args, ctx| {
            let track_idx = current_track(&context_for_toggle);
            let step_idx = parse_step_arg(&args, 0)?;
            state_for_toggle.toggle_step_and_clear_plocks(track_idx, step_idx);
            let active = state_for_toggle.pattern.patterns[track_idx].is_active(step_idx);
            ctx.set_status(format!(
                "track {} step {} {}",
                track_idx,
                step_idx,
                if active { "on" } else { "off" }
            ));
            Ok(EValue::Bool(active))
        },
    );

    let state_for_step_on = Arc::clone(&state);
    let context_for_step_on = Arc::clone(&context);
    runtime.register_native_with_docs(
        "seq-step-on",
        "(seq-step-on step)",
        "Ensure a 0-based step is active in the current track.",
        move |args, ctx| {
            let track_idx = current_track(&context_for_step_on);
            let step_idx = parse_step_arg(&args, 0)?;
            state_for_step_on.pattern.patterns[track_idx].set_step_active(step_idx, true);
            ctx.set_status(format!("track {} step {} on", track_idx, step_idx));
            Ok(EValue::Bool(true))
        },
    );

    let state_for_step_off = Arc::clone(&state);
    let context_for_step_off = Arc::clone(&context);
    runtime.register_native_with_docs(
        "seq-step-off",
        "(seq-step-off step)",
        "Ensure a 0-based step is inactive in the current track.",
        move |args, ctx| {
            let track_idx = current_track(&context_for_step_off);
            let step_idx = parse_step_arg(&args, 0)?;
            state_for_step_off.clear_step_payload(track_idx, step_idx);
            ctx.set_status(format!("track {} step {} off", track_idx, step_idx));
            Ok(EValue::Bool(true))
        },
    );

    let state_for_clear_step = Arc::clone(&state);
    let context_for_clear_step = Arc::clone(&context);
    runtime.register_native_with_docs(
        "seq-clear-step",
        "(seq-clear-step step)",
        "Clear all payload data for a 0-based step in the current track.",
        move |args, ctx| {
            let track_idx = current_track(&context_for_clear_step);
            let step_idx = parse_step_arg(&args, 0)?;
            state_for_clear_step.clear_step_payload(track_idx, step_idx);
            ctx.set_status(format!("track {} step {} cleared", track_idx, step_idx));
            Ok(EValue::Bool(true))
        },
    );

    let state_for_clear_track = Arc::clone(&state);
    let context_for_clear_track = Arc::clone(&context);
    runtime.register_native_with_docs(
        "seq-clear-track",
        "(seq-clear-track)",
        "Clear all step payloads in the current track.",
        move |_args, ctx| {
            let track_idx = current_track(&context_for_clear_track);
            let num_steps = state_for_clear_track.pattern.track_params[track_idx].get_num_steps();
            for step in 0..num_steps {
                state_for_clear_track.clear_step_payload(track_idx, step);
            }
            ctx.set_status(format!("track {} cleared", track_idx));
            Ok(EValue::Bool(true))
        },
    );

    let state_for_velocity = Arc::clone(&state);
    let context_for_velocity = Arc::clone(&context);
    runtime.register_native_with_docs(
        "seq-set-velocity",
        "(seq-set-velocity step value)",
        "Set the velocity parameter for a 0-based step.",
        move |args, ctx| {
            let track_idx = current_track(&context_for_velocity);
            let step_idx = parse_step_arg(&args, 0)?;
            let Some(EValue::Number(value)) = args.get(1) else {
                return Err("expected velocity value".to_string());
            };
            state_for_velocity.set_step_param(
                track_idx,
                step_idx,
                StepParam::Velocity,
                *value as f32,
            );
            ctx.set_status(format!(
                "track {} step {} velocity {}",
                track_idx, step_idx, value
            ));
            Ok(EValue::Bool(true))
        },
    );

    let state_for_transpose = Arc::clone(&state);
    let context_for_transpose = Arc::clone(&context);
    runtime.register_native_with_docs(
        "seq-set-transpose",
        "(seq-set-transpose step value)",
        "Set the transpose parameter for a 0-based step.",
        move |args, ctx| {
            let track_idx = current_track(&context_for_transpose);
            let step_idx = parse_step_arg(&args, 0)?;
            let Some(EValue::Number(value)) = args.get(1) else {
                return Err("expected transpose value".to_string());
            };
            state_for_transpose.set_step_param(
                track_idx,
                step_idx,
                StepParam::Transpose,
                *value as f32,
            );
            ctx.set_status(format!(
                "track {} step {} transpose {}",
                track_idx, step_idx, value
            ));
            Ok(EValue::Bool(true))
        },
    );

    let state_for_adjust = Arc::clone(&state);
    let context_for_adjust = Arc::clone(&context);
    runtime.register_native_with_docs(
        "seq-adjust-transpose",
        "(seq-adjust-transpose step delta)",
        "Adjust the transpose parameter for a 0-based step by a delta.",
        move |args, ctx| {
            let track_idx = current_track(&context_for_adjust);
            let step_idx = parse_step_arg(&args, 0)?;
            let Some(EValue::Number(value)) = args.get(1) else {
                return Err("expected transpose delta".to_string());
            };
            state_for_adjust.adjust_step_param(
                track_idx,
                step_idx,
                StepParam::Transpose,
                *value as f32,
            );
            ctx.set_status(format!(
                "track {} step {} transpose adjusted by {}",
                track_idx, step_idx, value
            ));
            Ok(EValue::Bool(true))
        },
    );

    let state_for_step = Arc::clone(&state);
    let context_for_step_native = Arc::clone(&context);
    runtime.register_native_with_docs(
        "seq-step",
        "(seq-step step)",
        "Return a map snapshot for a 0-based step in the current track.",
        move |args, _ctx| {
            let track_idx = current_track(&context_for_step_native);
            let step_idx = parse_step_arg(&args, 0)?;
            Ok(step_snapshot_to_value(
                step_idx,
                state_for_step.capture_step_snapshot(track_idx, step_idx),
            ))
        },
    );

    let state_for_track_steps = Arc::clone(&state);
    let context_for_track_steps = Arc::clone(&context);
    runtime.register_native_with_docs(
        "seq-track-steps",
        "(seq-track-steps)",
        "Return a list of step snapshot maps for the current track.",
        move |_args, _ctx| {
            let track_idx = current_track(&context_for_track_steps);
            let num_steps = state_for_track_steps.pattern.track_params[track_idx].get_num_steps();
            let mut steps = Vec::with_capacity(num_steps);
            for step_idx in 0..num_steps {
                steps.push(step_snapshot_to_value(
                    step_idx,
                    state_for_track_steps.capture_step_snapshot(track_idx, step_idx),
                ));
            }
            Ok(lisp_list(steps))
        },
    );

    let state_for_rotate = Arc::clone(&state);
    let context_for_rotate = Arc::clone(&context);
    runtime.register_native_with_docs(
        "seq-rotate-track",
        "(seq-rotate-track amount)",
        "Rotate the current track by the given step amount.",
        move |args, ctx| {
            let track_idx = current_track(&context_for_rotate);
            let Some(EValue::Number(direction)) = args.first() else {
                return Err("expected rotation direction".to_string());
            };
            let num_steps = state_for_rotate.pattern.track_params[track_idx].get_num_steps();
            let steps: Vec<usize> = (0..num_steps).collect();
            state_for_rotate.rotate_steps(track_idx, &steps, *direction as isize);
            ctx.set_status(format!(
                "track {} rotated by {}",
                track_idx, *direction as isize
            ));
            Ok(EValue::Bool(true))
        },
    );

    let state_for_step_plock = Arc::clone(&state);
    let context_for_step_plock = Arc::clone(&context);
    runtime.register_native_with_docs(
        "seq-plock-step",
        "(seq-plock-step step :param value)",
        "Parameter-lock a step parameter using a keyword name.",
        move |args, ctx| {
            let track_idx = current_track(&context_for_step_plock);
            let step_idx = parse_step_arg(&args, 0)?;
            let param = parse_step_param_arg(&args, 1)?;
            let value = parse_value_arg(&args, 2, "step param")?;
            state_for_step_plock.set_step_param(track_idx, step_idx, param, value);
            ctx.set_status(format!(
                "track {} step {} {} {}",
                track_idx,
                step_idx,
                param.short_label(),
                value
            ));
            Ok(EValue::Bool(true))
        },
    );

    let state_for_timebase_plock = Arc::clone(&state);
    let context_for_timebase_plock = Arc::clone(&context);
    runtime.register_native_with_docs(
        "seq-plock-timebase",
        "(seq-plock-timebase step :timebase)",
        "Set a timebase override for a 0-based step.",
        move |args, ctx| {
            let track_idx = current_track(&context_for_timebase_plock);
            let step_idx = parse_step_arg(&args, 0)?;
            let timebase = parse_timebase_arg(&args, 1)?;
            state_for_timebase_plock.pattern.timebase_plocks[track_idx].set(step_idx, timebase);
            state_for_timebase_plock.publish_scheduler_snapshot();
            ctx.set_status(format!(
                "track {} step {} timebase {}",
                track_idx,
                step_idx,
                timebase.label()
            ));
            Ok(EValue::Bool(true))
        },
    );

    let state_for_effect_plock = Arc::clone(&state);
    let context_for_effect_plock = Arc::clone(&context);
    let metadata_for_effect_plock = Arc::clone(&metadata);
    let context_for_effect_param_name = Arc::clone(&context);
    let metadata_for_effect_name = Arc::clone(&metadata);
    runtime.register_native_with_docs("seq-effect-param-name", "(seq-effect-param-name slot param-index)", "Return the parameter name for a 0-based effect slot and 0-based parameter index on the current track.", move |args, _ctx| {
        let track_idx = current_track(&context_for_effect_param_name);
        let slot_idx = parse_slot_arg(&args, 0)?;
        let param_idx = parse_param_index_arg(&args, 1)?;
        let name = metadata_for_effect_name
            .lock()
            .ok()
            .and_then(|metadata| metadata.effect_descriptors.get(track_idx).cloned())
            .as_ref()
            .and_then(|slots| slots.get(slot_idx))
            .and_then(|desc| desc.params.get(param_idx))
            .map(|param| param.name.clone())
            .ok_or_else(|| "effect parameter out of range".to_string())?;
        Ok(EValue::String(name))
    });

    let context_for_effect_param_names = Arc::clone(&context);
    let metadata_for_effect_names = Arc::clone(&metadata);
    runtime.register_native_with_docs(
        "seq-effect-param-names",
        "(seq-effect-param-names slot)",
        "Return a list of parameter names for a 0-based effect slot on the current track.",
        move |args, _ctx| {
            let track_idx = current_track(&context_for_effect_param_names);
            let slot_idx = parse_slot_arg(&args, 0)?;
            let params = metadata_for_effect_names
                .lock()
                .ok()
                .and_then(|metadata| metadata.effect_descriptors.get(track_idx).cloned())
                .as_ref()
                .and_then(|slots| slots.get(slot_idx))
                .map(|desc| {
                    desc.params
                        .iter()
                        .map(|param| EValue::String(param.name.clone()))
                        .collect::<Vec<_>>()
                })
                .ok_or_else(|| "effect slot out of range".to_string())?;
            Ok(lisp_list(params))
        },
    );

    runtime.register_native_with_docs(
        "seq-plock-effect",
        "(seq-plock-effect step ref normalized) | (seq-plock-effect step slot param-index normalized)",
        "Set an effect parameter lock for a 0-based step using a normalized 0.0..1.0 value.",
        move |args, ctx| {
            let track_idx = current_track(&context_for_effect_plock);
            let step_idx = parse_step_arg(&args, 0)?;
            let (slot_idx, param_idx, value_idx) = parse_effect_param_target_arg(&args, 1)?;
            let normalized = parse_normalized_arg(&args, value_idx, "effect p-lock")?;
            let Some(slot) = state_for_effect_plock.pattern.effect_chains[track_idx].get(slot_idx)
            else {
                return Err("effect slot out of range".to_string());
            };
            let num_params = slot.num_params.load(Ordering::Relaxed) as usize;
            if param_idx >= num_params {
                return Err("effect param index out of range".to_string());
            }
            let param_desc = metadata_for_effect_plock
                .lock()
                .ok()
                .and_then(|metadata| metadata.effect_descriptors.get(track_idx).cloned())
                .as_ref()
                .and_then(|slots| slots.get(slot_idx))
                .and_then(|desc| desc.params.get(param_idx))
                .cloned()
                .ok_or_else(|| "effect descriptor missing for parameter".to_string())?;
            let value = param_desc.denormalize(normalized);
            slot.set_plock(step_idx, param_idx, value);
            state_for_effect_plock.publish_scheduler_snapshot();
            ctx.set_status(format!(
                "track {} step {} effect {} param {} {}",
                track_idx,
                step_idx,
                slot_idx,
                param_idx,
                value
            ));
            Ok(EValue::Bool(true))
        },
    );

    let state_for_effect_plock_raw = Arc::clone(&state);
    let context_for_effect_plock_raw = Arc::clone(&context);
    runtime.register_native_with_docs(
        "seq-plock-effect-raw",
        "(seq-plock-effect-raw step ref value) | (seq-plock-effect-raw step slot param-index value)",
        "Set an effect parameter lock for a 0-based step using the stored engine value.",
        move |args, ctx| {
            let track_idx = current_track(&context_for_effect_plock_raw);
            let step_idx = parse_step_arg(&args, 0)?;
            let (slot_idx, param_idx, value_idx) = parse_effect_param_target_arg(&args, 1)?;
            let value = parse_value_arg(&args, value_idx, "effect p-lock")?;
            let Some(slot) =
                state_for_effect_plock_raw.pattern.effect_chains[track_idx].get(slot_idx)
            else {
                return Err("effect slot out of range".to_string());
            };
            let num_params = slot.num_params.load(Ordering::Relaxed) as usize;
            if param_idx >= num_params {
                return Err("effect param index out of range".to_string());
            }
            slot.set_plock(step_idx, param_idx, value);
            state_for_effect_plock_raw.publish_scheduler_snapshot();
            ctx.set_status(format!(
                "track {} step {} effect {} param {} {}",
                track_idx,
                step_idx,
                slot_idx,
                param_idx,
                value
            ));
            Ok(EValue::Bool(true))
        },
    );

    let state_for_instrument_plock = Arc::clone(&state);
    let context_for_instrument_plock = Arc::clone(&context);
    let metadata_for_instrument_plock = Arc::clone(&metadata);
    let context_for_instrument_param_name = Arc::clone(&context);
    let metadata_for_instrument_name = Arc::clone(&metadata);
    runtime.register_native_with_docs(
        "seq-instrument-param-name",
        "(seq-instrument-param-name param-index)",
        "Return the parameter name for a 0-based instrument parameter index on the current track.",
        move |args, _ctx| {
            let track_idx = current_track(&context_for_instrument_param_name);
            let param_idx = parse_param_index_arg(&args, 0)?;
            let name = metadata_for_instrument_name
                .lock()
                .ok()
                .and_then(|metadata| metadata.instrument_descriptors.get(track_idx).cloned())
                .as_ref()
                .and_then(|desc| desc.params.get(param_idx))
                .map(|param| param.name.clone())
                .ok_or_else(|| "instrument parameter out of range".to_string())?;
            Ok(EValue::String(name))
        },
    );

    let context_for_instrument_param_names = Arc::clone(&context);
    let metadata_for_instrument_names = Arc::clone(&metadata);
    runtime.register_native_with_docs(
        "seq-instrument-param-names",
        "(seq-instrument-param-names)",
        "Return a list of parameter names for the current track's instrument.",
        move |_args, _ctx| {
            let track_idx = current_track(&context_for_instrument_param_names);
            let params = metadata_for_instrument_names
                .lock()
                .ok()
                .and_then(|metadata| metadata.instrument_descriptors.get(track_idx).cloned())
                .as_ref()
                .map(|desc| {
                    desc.params
                        .iter()
                        .filter(|param| !param.name.eq_ignore_ascii_case("enabled"))
                        .map(|param| EValue::String(param.name.clone()))
                        .collect::<Vec<_>>()
                })
                .ok_or_else(|| "instrument descriptor missing".to_string())?;
            Ok(lisp_list(params))
        },
    );

    runtime.register_native_with_docs(
        "seq-plock-instrument",
        "(seq-plock-instrument step ref normalized) | (seq-plock-instrument step param-index normalized)",
        "Set an instrument parameter lock for a 0-based step using a normalized 0.0..1.0 value.",
        move |args, ctx| {
            let track_idx = current_track(&context_for_instrument_plock);
            let step_idx = parse_step_arg(&args, 0)?;
            let (param_idx, value_idx) = parse_instrument_param_target_arg(&args, 1)?;
            let normalized = parse_normalized_arg(&args, value_idx, "instrument p-lock")?;
            let slot = &state_for_instrument_plock.pattern.instrument_slots[track_idx];
            let num_params = slot.num_params.load(Ordering::Relaxed) as usize;
            if param_idx >= num_params {
                return Err("instrument param index out of range".to_string());
            }
            let param_desc = metadata_for_instrument_plock
                .lock()
                .ok()
                .and_then(|metadata| metadata.instrument_descriptors.get(track_idx).cloned())
                .as_ref()
                .and_then(|desc| desc.params.get(param_idx))
                .cloned()
                .ok_or_else(|| "instrument descriptor missing for parameter".to_string())?;
            let value = param_desc.denormalize(normalized);
            slot.set_plock(step_idx, param_idx, value);
            state_for_instrument_plock.publish_scheduler_snapshot();
            ctx.set_status(format!(
                "track {} step {} instrument param {} {}",
                track_idx,
                step_idx,
                param_idx,
                value
            ));
            Ok(EValue::Bool(true))
        },
    );

    let state_for_instrument_plock_raw = Arc::clone(&state);
    let context_for_instrument_plock_raw = Arc::clone(&context);
    runtime.register_native_with_docs(
        "seq-plock-instrument-raw",
        "(seq-plock-instrument-raw step ref value) | (seq-plock-instrument-raw step param-index value)",
        "Set an instrument parameter lock for a 0-based step using the stored engine value.",
        move |args, ctx| {
            let track_idx = current_track(&context_for_instrument_plock_raw);
            let step_idx = parse_step_arg(&args, 0)?;
            let (param_idx, value_idx) = parse_instrument_param_target_arg(&args, 1)?;
            let value = parse_value_arg(&args, value_idx, "instrument p-lock")?;
            let slot = &state_for_instrument_plock_raw.pattern.instrument_slots[track_idx];
            let num_params = slot.num_params.load(Ordering::Relaxed) as usize;
            if param_idx >= num_params {
                return Err("instrument param index out of range".to_string());
            }
            slot.set_plock(step_idx, param_idx, value);
            state_for_instrument_plock_raw.publish_scheduler_snapshot();
            ctx.set_status(format!(
                "track {} step {} instrument param {} {}",
                track_idx,
                step_idx,
                param_idx,
                value
            ));
            Ok(EValue::Bool(true))
        },
    );
}


/// Parse a `def-sequencer` `:requires` value — an auto-quoted list of module
/// name symbols/strings — into validated module names for the scheduler VM to
/// import before it compiles the shipped tick.
fn parse_requires_arg(value: &EValue) -> Result<Vec<String>, String> {
    let EValue::List(items) = value else {
        return Err("def-sequencer :requires expects a list of module names".to_string());
    };
    let mut names = Vec::with_capacity(items.len());
    for item in items {
        let name = match &*item.borrow() {
            EValue::Symbol(s) | EValue::String(s) => s.clone(),
            other => {
                return Err(format!(
                    "def-sequencer :requires expects module name symbols, got {other:?}"
                ))
            }
        };
        if !eseqlisp::modules::is_valid_module_name(&name) {
            return Err(format!(
                "def-sequencer :requires: invalid module name '{name}'"
            ));
        }
        names.push(name);
    }
    Ok(names)
}

pub(in crate::lisp_host) fn register_sequencer_impl(
    args: &[EValue],
    sequencers: &SharedRegisteredSequencers,
) -> Result<EValue, String> {
    let name = match args.first() {
        Some(EValue::String(s) | EValue::Symbol(s) | EValue::Keyword(s)) => {
            s.trim_start_matches('@').to_string()
        }
        _ => return Err("def-sequencer expects a name".to_string()),
    };
    let mut resolution = Timebase::Sixteenth;
    let mut tick: Option<EValue> = None;
    let mut tick_source: Option<String> = None;
    let mut idx = 1;
    while idx < args.len() {
        let key = match &args[idx] {
            EValue::Keyword(k) | EValue::String(k) | EValue::Symbol(k) => {
                k.trim_start_matches(':').to_ascii_lowercase()
            }
            _ => return Err("def-sequencer expects keyword/value pairs".to_string()),
        };
        idx += 1;
        if args.get(idx).is_none() {
            return Err(format!("def-sequencer missing value for :{key}"));
        }
        match key.as_str() {
            "resolution" | "res" => resolution = parse_timebase_arg(args, idx)?,
            "tick" => tick = Some(args[idx].clone()),
            "tick-source" => match &args[idx] {
                EValue::String(source) => tick_source = Some(source.clone()),
                _ => return Err("def-sequencer :tick-source expects a string".to_string()),
            },
            "init" => { /* reserved for future one-time init */ }
            // Validated for parity with the published path, but not imported
            // here: this VM just evaluated the authoring source, so any module
            // the tick calls into is already loaded (or the tick itself was
            // unresolvable and never got this far).
            "requires" => drop(parse_requires_arg(&args[idx])?),
            // Scheduling order only; the published path carries it.
            "before-steps" => {}
            _ => return Err(format!("def-sequencer unknown key :{key}")),
        }
        idx += 1;
    }
    if tick.is_some() && tick_source.is_some() {
        return Err("def-sequencer accepts only one of :tick and :tick-source".to_string());
    }
    // `def-sequencer` auto-quotes :tick, so it arrives as list *data* — store it as
    // re-evaluable source (run once per boundary). The low-level `__register-sequencer`
    // also accepts already-built source for authoring surfaces that transform quoted data.
    let tick = if let Some(source) = tick_source {
        RegisteredAccumulatorCallback::Source(source)
    } else {
        match tick.ok_or_else(|| "def-sequencer requires :tick".to_string())? {
            value @ EValue::List(_) => RegisteredAccumulatorCallback::Source(
                eseqlisp::vm::format_lisp_source(&value),
            ),
            closure => RegisteredAccumulatorCallback::Closure(closure),
        }
    };
    let id = stable_sequencer_id(&name);
    let entry = RegisteredSequencer {
        id,
        name,
        resolution,
        tick,
    };
    let mut registry = sequencers
        .lock()
        .map_err(|_| "failed to lock sequencer registry".to_string())?;
    if let Some(existing) = registry.iter_mut().find(|e| e.id == entry.id) {
        *existing = entry;
    } else {
        registry.push(entry);
    }
    Ok(EValue::Number(id as f64))
}

/// Serialize an auto-quoted `:tick` body (list data) back to re-evaluable lisp
/// source, for shipping a UI-authored `def-sequencer` to the scheduler VM.
pub fn sequencer_tick_source(value: &EValue) -> String {
    eseqlisp::vm::format_lisp_source(value)
}

/// Parse a `def-sequencer` `:resolution` value (timebase keyword/number) to its
/// `Timebase` index, defaulting to sixteenth.
pub fn sequencer_resolution_index(value: &EValue) -> u8 {
    parse_timebase_arg(std::slice::from_ref(value), 0).unwrap_or(Timebase::Sixteenth) as u8
}

pub fn stable_sequencer_id(name: &str) -> u64 {
    // FNV-1a over the name; stable across processes so hot-reload matches by id.
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for byte in name.as_bytes() {
        hash ^= *byte as u64;
        hash = hash.wrapping_mul(0x0000_0100_0000_01B3);
    }
    // Ids travel through Lisp as f64 (`def-sequencer` returns the handle every
    // graph-* native accepts), so keep them inside f64's exact integer range.
    // Projects saved with full-width ids still resolve: override matching
    // falls back to the name within the same owner (`GraphManifest::matches_overrides`).
    let hash = hash & ((1u64 << 53) - 1);
    if hash == 0 {
        0x9E37_79B9_7F4A_7C15
    } else {
        hash
    }
}

/// A graph manifest takes its owner from the legacy rack scope in effect
/// (`with_graph_owner_rack`), else the project. Which module evaluated the
/// form no longer matters: kind instances carry their owner as data.
pub fn published_sequencer_from_def_args(args: &[EValue]) -> Result<PublishedSequencer, String> {
    let name = match args.first() {
        Some(EValue::String(s) | EValue::Symbol(s) | EValue::Keyword(s)) => {
            s.trim_start_matches('@').to_string()
        }
        _ => return Err("def-sequencer expects a name".to_string()),
    };
    if graph_mode_present(args) {
        let manifest = parse_graph_manifest(args)?;
        return Ok(PublishedSequencer {
            id: manifest.id,
            name,
            resolution: Timebase::Sixteenth as u8,
            tick_source: String::new(),
            requires: Vec::new(),
            graph: Some(manifest),
            owner_rack: None,
            trigger_source: None,
            before_steps: false,
        });
    }

    let mut resolution: u8 = Timebase::Sixteenth as u8;
    let mut tick: Option<String> = None;
    let mut prebuilt_tick_source: Option<String> = None;
    let mut requires: Vec<String> = Vec::new();
    let mut trigger: Option<String> = None;
    let mut before_steps = false;
    let mut idx = 1;
    while idx < args.len() {
        let key = match &args[idx] {
            EValue::Keyword(k) | EValue::String(k) | EValue::Symbol(k) => {
                k.trim_start_matches(':').to_ascii_lowercase()
            }
            _ => return Err("def-sequencer expects keyword/value pairs".to_string()),
        };
        idx += 1;
        let Some(value) = args.get(idx) else {
            return Err(format!("def-sequencer missing value for :{key}"));
        };
        match key.as_str() {
            "resolution" | "res" => resolution = sequencer_resolution_index(value),
            "tick" => tick = Some(sequencer_tick_source(value)),
            "tick-source" => match value {
                EValue::String(source) => prebuilt_tick_source = Some(source.clone()),
                _ => return Err("def-sequencer :tick-source expects a string".to_string()),
            },
            "init" => { /* reserved for future one-time init */ }
            "requires" => requires = parse_requires_arg(value)?,
            // Shipped like :tick: re-read each chunk (generator kinds).
            "trigger" => trigger = Some(sequencer_tick_source(value)),
            "before-steps" => before_steps = lisp_flag(value),
            _ => return Err(format!("def-sequencer unknown key :{key}")),
        }
        idx += 1;
    }
    if tick.is_some() && prebuilt_tick_source.is_some() {
        return Err("def-sequencer accepts only one of :tick and :tick-source".to_string());
    }
    let tick_source = tick
        .or(prebuilt_tick_source)
        .ok_or_else(|| "def-sequencer requires :tick".to_string())?;
    Ok(PublishedSequencer {
        id: stable_sequencer_id(&name),
        name,
        resolution,
        tick_source,
        requires,
        graph: None,
        owner_rack: None,
        trigger_source: trigger,
        before_steps,
    })
}

pub(in crate::lisp_host) fn gen_splitmix64(mut value: u64) -> u64 {
    value = (value ^ (value >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    value = (value ^ (value >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    value ^ (value >> 31)
}

/// Parse `seq-emit-control` args into an [`EmittedMixerControl`]. Shape-level
/// validation only: op and exactly one target are required here; target
/// *existence* is checked app-side at apply time so unknown targets fail with
/// a visible host error instead of silently erroring the whole tick
/// (docs/jaki-mixer-control-routes-spec.md §4).
pub(in crate::lisp_host) fn build_seq_emit_control(
    args: &[EValue],
) -> Result<crate::mixer_control::EmittedMixerControl, String> {
    use crate::mixer_control::{EmittedMixerControl, MixerControlOp, MixerControlTarget};
    let mut op: Option<MixerControlOp> = None;
    let mut target: Option<MixerControlTarget> = None;
    let mut offset_beats: f32 = 0.0;
    let mut duration_beats: Option<f32> = None;
    let mut idx = 0;
    while idx < args.len() {
        let key = match &args[idx] {
            EValue::Keyword(k) | EValue::String(k) | EValue::Symbol(k) => {
                k.trim_start_matches(':').to_ascii_lowercase()
            }
            _ => return Err("seq-emit-control expects keyword/value pairs".to_string()),
        };
        idx += 1;
        let Some(value) = args.get(idx) else {
            return Err(format!("seq-emit-control missing value for :{key}"));
        };
        match key.as_str() {
            "op" => {
                let name = match value {
                    EValue::Keyword(k) | EValue::String(k) | EValue::Symbol(k) => {
                        k.trim_start_matches(':').to_ascii_lowercase()
                    }
                    _ => {
                        return Err(
                            "seq-emit-control :op expects \"mute\" or \"solo\"".to_string()
                        )
                    }
                };
                op = Some(match name.as_str() {
                    "mute" => MixerControlOp::Mute,
                    "solo" => MixerControlOp::Solo,
                    other => {
                        return Err(format!(
                            "seq-emit-control :op expects \"mute\" or \"solo\", got \"{other}\""
                        ))
                    }
                });
            }
            "track" => {
                if target.is_some() {
                    return Err(
                        "seq-emit-control expects exactly one of :track or :group".to_string()
                    );
                }
                let track = acc_emit_number(value, "track")?;
                if track < 0.0 {
                    return Err("seq-emit-control :track must be >= 0".to_string());
                }
                target = Some(MixerControlTarget::Track(track as usize));
            }
            "group" => {
                if target.is_some() {
                    return Err(
                        "seq-emit-control expects exactly one of :track or :group".to_string()
                    );
                }
                let name = match value {
                    EValue::String(name) | EValue::Symbol(name) => name.clone(),
                    _ => {
                        return Err("seq-emit-control :group expects a group name".to_string())
                    }
                };
                target = Some(MixerControlTarget::Group(name));
            }
            "at" => {
                offset_beats = acc_emit_number(value, "at")?.max(0.0);
            }
            "dur" | "duration" => {
                duration_beats = Some(acc_emit_number(value, "dur")?);
            }
            other => return Err(format!("seq-emit-control unknown key :{other}")),
        }
        idx += 1;
    }
    let Some(op) = op else {
        return Err("seq-emit-control requires :op".to_string());
    };
    let Some(target) = target else {
        return Err("seq-emit-control requires :track or :group".to_string());
    };
    let Some(duration_beats) = duration_beats else {
        return Err("seq-emit-control requires :dur".to_string());
    };
    if duration_beats <= 0.0 {
        return Err("seq-emit-control :dur must be > 0".to_string());
    }
    Ok(EmittedMixerControl {
        op,
        target,
        offset_beats,
        duration_beats,
    })
}

/// Parse `seq-emit-slice` args into an [`EmittedSlice`]
/// (docs/audio-slice-events-spec.md). Shape-level validation only: whether
/// `:track` is an audio track holding `:clip` is checked when the scheduler
/// resolves the slice, where one it cannot play is dropped and reported once.
pub(in crate::lisp_host) fn build_seq_emit_slice(
    args: &[EValue],
) -> Result<crate::generator::EmittedSlice, String> {
    use crate::audio_track::slices::DEFAULT_SLICE_FADE_SECONDS;
    let mut track: Option<usize> = None;
    let mut clip: Option<u64> = None;
    let mut offset_beats = 0.0f32;
    let mut source_offset_frames = 0.0f64;
    let mut source_frames: Option<f64> = None;
    let mut duration_beats: Option<f32> = None;
    let mut rate = 1.0f64;
    let mut pitch = 0.0f64;
    let mut gain = 1.0f32;
    let mut fades = (DEFAULT_SLICE_FADE_SECONDS, DEFAULT_SLICE_FADE_SECONDS);
    let mut combo: Option<crate::generator::ComboRef> = None;
    let mut voice_key: Option<String> = None;
    let number = |value: &EValue, key: &str| match value {
        EValue::Number(value) if value.is_finite() => Ok(*value),
        _ => Err(format!("seq-emit-slice :{key} expects a number")),
    };
    let mut idx = 0;
    while idx < args.len() {
        let key = match &args[idx] {
            EValue::Keyword(k) | EValue::String(k) | EValue::Symbol(k) => {
                k.trim_start_matches(':').to_ascii_lowercase()
            }
            _ => return Err("seq-emit-slice expects keyword/value pairs".to_string()),
        };
        idx += 1;
        let Some(value) = args.get(idx) else {
            return Err(format!("seq-emit-slice missing value for :{key}"));
        };
        match key.as_str() {
            "track" => {
                let value = number(value, "track")?;
                if value < 0.0 {
                    return Err("seq-emit-slice :track must be >= 0".to_string());
                }
                track = Some(value as usize);
            }
            "clip" => {
                let value = number(value, "clip")?;
                if value < 1.0 {
                    return Err("seq-emit-slice :clip expects a clip id".to_string());
                }
                clip = Some(value as u64);
            }
            "at" => offset_beats = number(value, "at")?.max(0.0) as f32,
            "offset" => source_offset_frames = number(value, "offset")?.max(0.0),
            "len" => {
                let value = number(value, "len")?;
                if value <= 0.0 {
                    return Err("seq-emit-slice :len must be > 0".to_string());
                }
                source_frames = Some(value);
            }
            "dur" | "duration" => {
                let value = number(value, "dur")?;
                if value <= 0.0 {
                    return Err("seq-emit-slice :dur must be > 0".to_string());
                }
                duration_beats = Some(value as f32);
            }
            "rate" => {
                rate = number(value, "rate")?;
                if rate == 0.0 {
                    return Err("seq-emit-slice :rate must not be 0".to_string());
                }
            }
            "pitch" => pitch = number(value, "pitch")?,
            "gain" => gain = number(value, "gain")?.max(0.0) as f32,
            "fade" => {
                let seconds = |value: &EValue| number(value, "fade").map(|ms| (ms.max(0.0) / 1000.0) as f32);
                fades = match value {
                    EValue::List(items) if items.len() == 2 => {
                        (seconds(&items[0].borrow())?, seconds(&items[1].borrow())?)
                    }
                    EValue::List(_) => {
                        return Err("seq-emit-slice :fade expects milliseconds or a list (in out)".to_string())
                    }
                    value => {
                        let fade = seconds(value)?;
                        (fade, fade)
                    }
                };
            }
            // nil is "none" for both, so a caller can pass a chop's
            // optional combo straight through.
            "combo" | "voice" if matches!(value, EValue::Nil) => {}
            "combo" => combo = Some(combo_ref(value).map_err(|error| format!("seq-emit-slice :combo {error}"))?),
            "voice" => {
                voice_key = Some(voice_key_of(value).map_err(|error| format!("seq-emit-slice :voice {error}"))?)
            }
            other => return Err(format!("seq-emit-slice unknown key :{other}")),
        }
        idx += 1;
    }
    let Some(track) = track else {
        return Err("seq-emit-slice requires :track".to_string());
    };
    let Some(clip) = clip else {
        return Err("seq-emit-slice requires :clip".to_string());
    };
    let voice = match (combo, voice_key) {
        (Some(combo), key) => Some(crate::generator::SliceVoiceTarget {
            combo,
            // Each clip is a chop of its own unless the caller names them.
            key: key.unwrap_or_else(|| format!("clip-{clip}")),
        }),
        (None, Some(_)) => return Err("seq-emit-slice :voice needs a :combo".to_string()),
        (None, None) => None,
    };
    Ok(crate::generator::EmittedSlice {
        track,
        clip,
        offset_beats,
        source_offset_frames,
        source_frames,
        duration_beats,
        rate: (rate * 2f64.powf(pitch / 12.0)) as f32,
        gain,
        fade_in_seconds: fades.0,
        fade_out_seconds: fades.1,
        voice,
    })
}

/// A combo argument: its id, or its name.
pub(in crate::lisp_host) fn combo_ref(value: &EValue) -> Result<crate::generator::ComboRef, String> {
    match value {
        EValue::Number(id) if id.is_finite() && *id >= 1.0 && id.fract() == 0.0 => {
            Ok(crate::generator::ComboRef::Id(*id as u64))
        }
        EValue::String(name) | EValue::Keyword(name) | EValue::Symbol(name)
            if !name.trim_start_matches(':').is_empty() =>
        {
            Ok(crate::generator::ComboRef::Name(name.trim_start_matches(':').to_string()))
        }
        _ => Err("expects a combo id or name".to_string()),
    }
}

/// A voice key: a keyword, string or whole number, compared as text
/// (`:vocals`, "vocals" and 3 / "3" each name one chop).
pub(in crate::lisp_host) fn voice_key_of(value: &EValue) -> Result<String, String> {
    match value {
        EValue::Number(number) if number.is_finite() && number.fract() == 0.0 => Ok(format!("{}", *number as i64)),
        EValue::String(key) | EValue::Keyword(key) | EValue::Symbol(key) if !key.trim_start_matches(':').is_empty() => {
            Ok(key.trim_start_matches(':').to_string())
        }
        _ => Err("expects a keyword, string or whole number".to_string()),
    }
}

/// A boolean keyword value with eseqlisp's own truthiness (`if`): nil,
/// false, 0, "" and () are false.
fn lisp_flag(value: &EValue) -> bool {
    !eseqlisp::vm::is_falsey(value)
}

pub(in crate::lisp_host) fn build_seq_emit_event(
    args: &[EValue],
    ctx: &GeneratorTickContext,
) -> Result<(EmittedAccumulatorEvent, Option<bool>), String> {
    let mut resolved = crate::generator::default_resolved();
    // None = note trigger, Some(false) = :lock true (hit-window + sustain),
    // Some(true) = :lock :sustain (trigless sustain + optional future window).
    let mut lock_mode: Option<bool> = None;
    // A hit defaults to a one-beat note; a `:lock true` window must be stated.
    let mut dur_given = false;
    let mut chord: Vec<f32> = Vec::new();
    let mut offset_beats: f32 = 0.0;
    let mut target_track: Option<usize> = None;
    let mut quantize: Option<Timebase> = None;
    let mut named_params: Vec<(crate::process::ParamRef, f32)> = Vec::new();
    let mut idx = 0;
    while idx < args.len() {
        let key = match &args[idx] {
            EValue::Keyword(k) | EValue::String(k) | EValue::Symbol(k) => {
                k.trim_start_matches(':').to_ascii_lowercase()
            }
            _ => return Err("seq-emit expects keyword/value pairs".to_string()),
        };
        idx += 1;
        let Some(value) = args.get(idx) else {
            return Err(format!("seq-emit missing value for :{key}"));
        };
        match key.as_str() {
            "at" => {
                offset_beats = match value {
                    EValue::Keyword(k) | EValue::String(k) | EValue::Symbol(k)
                        if k.eq_ignore_ascii_case("now") =>
                    {
                        0.0
                    }
                    EValue::Number(n) => *n as f32,
                    _ => return Err("seq-emit :at expects :now or a beats number".to_string()),
                };
            }
            "vel" | "velocity" => {
                resolved.velocity = acc_emit_number(value, "velocity")?.clamp(0.0, 1.0)
            }
            "note" | "transpose" | "trn" => resolved.transpose = acc_emit_number(value, "note")?,
            "dur" | "duration" => {
                resolved.duration = acc_emit_number(value, "duration")?.max(0.0);
                dur_given = true;
            }
            "speed" | "spd" => resolved.speed = acc_emit_number(value, "speed")?.max(0.0),
            "pan" => resolved.pan = acc_emit_number(value, "pan")?.clamp(-1.0, 1.0),
            "chop" | "chp" => resolved.chop = acc_emit_number(value, "chop")?.max(1.0),
            "retrig" | "rtrg" => {
                resolved.retrig = acc_emit_number(value, "retrig")?
                    .clamp(StepParam::Retrig.min(), StepParam::Retrig.max())
            }
            "retrig-rate" | "rate" => {
                resolved.retrig_rate = acc_emit_number(value, "retrig-rate")?
                    .clamp(StepParam::RetrigRate.min(), StepParam::RetrigRate.max())
            }
            "track" => {
                let track = acc_emit_number(value, "track")?;
                if track < 0.0 {
                    return Err("seq-emit :track must be >= 0".to_string());
                }
                target_track = Some(track as usize);
            }
            "chord" => {
                chord.clear();
                let EValue::List(items) = value else {
                    return Err("seq-emit :chord expects a list of transposes".to_string());
                };
                for item in items {
                    if let EValue::Number(n) = &*item.borrow() {
                        chord.push(*n as f32);
                    }
                }
            }
            "quantize" | "q" => {
                quantize = match value {
                    EValue::Bool(false) | EValue::Nil => None,
                    EValue::Keyword(k) | EValue::String(k) if k.eq_ignore_ascii_case("off") => None,
                    _ => Some(parse_timebase_arg(args, idx)?),
                };
            }
            "params" => named_params = parse_seq_emit_named_params(value)?,
            "lock" => {
                lock_mode = match value {
                    EValue::Keyword(k) | EValue::String(k) | EValue::Symbol(k)
                        if k.trim_start_matches(':').eq_ignore_ascii_case("sustain") =>
                    {
                        Some(true)
                    }
                    _ if lisp_flag(value) => Some(false),
                    _ => None,
                };
            }
            _ => return Err(format!("seq-emit unknown key :{key}")),
        }
        idx += 1;
    }
    if let Some(grid) = quantize {
        let grid_beats = grid
            .step_beats(crate::generator::GENERATOR_RESOLUTION_REF_STEPS)
            .max(1e-9);
        let target = ctx.beat + offset_beats as f64;
        let position = target / grid_beats;
        let nearest = position.round();
        let snapped_units = if (position - nearest).abs() <= 1e-9 {
            nearest
        } else {
            position.ceil()
        };
        let snapped = (snapped_units * grid_beats).max(target);
        offset_beats = (snapped - ctx.beat) as f32;
    }
    if lock_mode == Some(false) && !(dur_given && resolved.duration > 0.0) {
        return Err("seq-emit :lock needs :dur > 0".to_string());
    }
    if lock_mode == Some(true) && !dur_given {
        resolved.duration = 0.0;
    }
    Ok((EmittedAccumulatorEvent {
        origin_note: None,
        offset_beats,
        track: target_track,
        resolved,
        chord,
        chord_durations: Vec::new(),
        chord_step_transpose: 0.0,
        effect_params: Vec::new(),
        instrument_params: Vec::new(),
        named_params,
    }, lock_mode))
}

/// `seq-emit :params`: a flat `label value …` list. Each label is parsed
/// once here (an unparseable one is a tick error); whether it exists on the
/// destination is decided at landing, where unknown names drop silently
/// (docs/jaki-plock-spec.md §3). `nil` is an empty list.
pub(in crate::lisp_host) fn parse_seq_emit_named_params(
    value: &EValue,
) -> Result<Vec<(crate::process::ParamRef, f32)>, String> {
    let items = match value {
        EValue::Nil => return Ok(Vec::new()),
        EValue::List(items) => items,
        _ => return Err("seq-emit :params expects a list of label/value pairs".to_string()),
    };
    if items.len() % 2 != 0 {
        return Err("seq-emit :params expects label/value pairs (odd-length list)".to_string());
    }
    let mut params = Vec::with_capacity(items.len() / 2);
    for pair in items.chunks(2) {
        let label = match &*pair[0].borrow() {
            EValue::String(label) | EValue::Symbol(label) | EValue::Keyword(label) => label.clone(),
            _ => return Err("seq-emit :params label must be a string".to_string()),
        };
        let param_ref = crate::process::ParamRef::parse(&label)
            .map_err(|error| format!("seq-emit :params {error}"))?;
        let number = match &*pair[1].borrow() {
            EValue::Number(n) if n.is_finite() => *n as f32,
            _ => return Err(format!("seq-emit :params value for \"{label}\" must be a number")),
        };
        params.push((param_ref, number));
    }
    Ok(params)
}

pub(in crate::lisp_host) fn parse_timebase_arg(args: &[EValue], idx: usize) -> Result<Timebase, String> {
    let Some(value) = args.get(idx) else {
        return Err("expected timebase".to_string());
    };
    match value {
        EValue::Number(n) if *n >= 0.0 => {
            let idx = *n as usize;
            Timebase::ALL
                .get(idx)
                .copied()
                .ok_or_else(|| "invalid timebase index".to_string())
        }
        EValue::Keyword(name) | EValue::String(name) => {
            let normalized = name.to_ascii_lowercase();
            match normalized.as_str() {
                "1" | "whole" => Ok(Timebase::Whole),
                "2" | "half" => Ok(Timebase::Half),
                "4" | "quarter" => Ok(Timebase::Quarter),
                "8" | "eighth" => Ok(Timebase::Eighth),
                "16" | "sixteenth" => Ok(Timebase::Sixteenth),
                "32" | "thirtysecond" | "thirty-second" => Ok(Timebase::ThirtySecond),
                "64" | "sixtyfourth" | "sixty-fourth" => Ok(Timebase::SixtyFourth),
                "2t" | "halftriplet" | "half-triplet" => Ok(Timebase::HalfTriplet),
                "4t" | "quartertriplet" | "quarter-triplet" => Ok(Timebase::QuarterTriplet),
                "8t" | "eighthtriplet" | "eighth-triplet" => Ok(Timebase::EighthTriplet),
                "16t" | "sixteenthtriplet" | "sixteenth-triplet" => Ok(Timebase::SixteenthTriplet),
                "32t" | "thirtysecondtriplet" | "thirty-second-triplet" => {
                    Ok(Timebase::ThirtySecondTriplet)
                }
                "64t" | "sixtyfourthtriplet" | "sixty-fourth-triplet" => {
                    Ok(Timebase::SixtyFourthTriplet)
                }
                "prh" | "polyrhythm" => Ok(Timebase::Polyrhythm),
                _ => Err("unknown timebase".to_string()),
            }
        }
        _ => Err("expected timebase keyword/string/index".to_string()),
    }
}

pub(in crate::lisp_host) fn midi_fx_attr_name(value: &EValue) -> Option<String> {
    match value {
        EValue::Keyword(name) => Some(
            name.trim_start_matches('@')
                .trim_start_matches(':')
                .to_ascii_lowercase(),
        ),
        EValue::Symbol(name) | EValue::String(name)
            if name.starts_with('@') || name.starts_with(':') =>
        {
            Some(
                name.trim_start_matches('@')
                    .trim_start_matches(':')
                    .to_ascii_lowercase(),
            )
        }
        _ => None,
    }
}

pub(in crate::lisp_host) fn midi_fx_known_param_attr_name(value: &EValue) -> Option<String> {
    let name = midi_fx_attr_name(value)?;
    matches!(
        name.as_str(),
        "default" | "min" | "max" | "unit" | "role" | "tags" | "enum"
    )
    .then_some(name)
}

pub(in crate::lisp_host) fn midi_fx_attr_number(args: &[EValue], idx: usize, attr: &str) -> Result<f32, String> {
    match args.get(idx) {
        Some(EValue::Number(value)) => Ok(*value as f32),
        _ => Err(format!("midi-fx-param :{attr} expects a number")),
    }
}

pub(in crate::lisp_host) fn parse_midi_fx_param_descriptor(
    name: &str,
    args: &[EValue],
) -> Result<crate::effects::ParamDescriptor, String> {
    let mut default = 0.0_f32;
    let mut min = 0.0_f32;
    let mut max = 1.0_f32;
    let mut unit = None;
    let mut role = None;
    let mut tags = Vec::new();
    let mut labels: Option<Vec<String>> = None;
    let mut idx = 0;
    while idx < args.len() {
        let Some(attr) = midi_fx_attr_name(&args[idx]) else {
            return Err("midi-fx-param expects keyword attributes".to_string());
        };
        idx += 1;
        match attr.as_str() {
            "default" => {
                default = midi_fx_attr_number(args, idx, "default")?;
                idx += 1;
            }
            "min" => {
                min = midi_fx_attr_number(args, idx, "min")?;
                idx += 1;
            }
            "max" => {
                max = midi_fx_attr_number(args, idx, "max")?;
                idx += 1;
            }
            "unit" => {
                unit = match args.get(idx) {
                    Some(EValue::String(value))
                    | Some(EValue::Keyword(value))
                    | Some(EValue::Symbol(value)) => Some(value.clone()),
                    _ => return Err("midi-fx-param :unit expects string/symbol".to_string()),
                };
                idx += 1;
            }
            "role" => {
                role = match args.get(idx) {
                    Some(EValue::String(value))
                    | Some(EValue::Keyword(value))
                    | Some(EValue::Symbol(value)) => Some(value.clone()),
                    _ => return Err("midi-fx-param :role expects string/symbol".to_string()),
                };
                idx += 1;
            }
            "tags" => {
                while idx < args.len() && midi_fx_known_param_attr_name(&args[idx]).is_none() {
                    match &args[idx] {
                        EValue::String(value) | EValue::Keyword(value) | EValue::Symbol(value) => {
                            tags.push(value.clone())
                        }
                        _ => return Err("midi-fx-param :tags values must be strings".to_string()),
                    }
                    idx += 1;
                }
            }
            "enum" => {
                let mut enum_labels = Vec::new();
                while idx < args.len() && midi_fx_known_param_attr_name(&args[idx]).is_none() {
                    match &args[idx] {
                        EValue::String(value) | EValue::Keyword(value) | EValue::Symbol(value) => {
                            enum_labels.push(value.clone())
                        }
                        _ => return Err("midi-fx-param :enum labels must be strings".to_string()),
                    }
                    idx += 1;
                }
                if enum_labels.is_empty() {
                    return Err("midi-fx-param :enum expects at least one label".to_string());
                }
                max = (enum_labels.len().saturating_sub(1)) as f32;
                labels = Some(enum_labels);
            }
            other => return Err(format!("midi-fx-param unknown attribute :{other}")),
        }
    }
    if max < min {
        std::mem::swap(&mut min, &mut max);
    }
    default = default.clamp(min, max);
    Ok(crate::effects::ParamDescriptor {
        name: name.to_string(),
        min,
        max,
        default,
        // A script-declared param has no ratio flag: the range rule.
        percent_ratio: crate::effects::ParamDescriptor::percent_ratio_by_range(
            unit.as_deref(),
            min,
            max,
        ),
        kind: labels
            .map(|labels| crate::effects::ParamKind::Enum { labels })
            .unwrap_or(crate::effects::ParamKind::Continuous { unit }),
        scaling: crate::effects::ParamScaling::Linear,
        node_param_idx: 0,
        node_param_span: 1,
        host_control: None,
        ui_metadata: crate::effects::ParamUiMetadata::with_tags(None, None, role, tags),
    })
}

pub(in crate::lisp_host) fn midi_fx_param_descriptor_for_slot(
    state: &crate::sequencer::SequencerState,
    registry: &[RegisteredAccumulator],
    track_idx: usize,
    slot_idx: usize,
    param_ref: &EValue,
) -> Result<crate::effects::ParamDescriptor, String> {
    let chain = state.pattern.track_params[track_idx].midi_fx_chain();
    let fx_name = chain
        .get(slot_idx)
        .ok_or_else(|| "MIDI FX slot out of range".to_string())?;
    let entry = registry
        .iter()
        .find(|entry| entry.name.eq_ignore_ascii_case(fx_name))
        .ok_or_else(|| format!("unknown MIDI FX '{fx_name}'"))?;
    match param_ref {
        EValue::Number(index) if *index >= 0.0 => entry
            .params
            .get(*index as usize)
            .cloned()
            .ok_or_else(|| "MIDI FX param index out of range".to_string()),
        EValue::String(name) | EValue::Keyword(name) | EValue::Symbol(name) => entry
            .params
            .iter()
            .find(|param| param.name.eq_ignore_ascii_case(name))
            .cloned()
            .ok_or_else(|| format!("unknown MIDI FX param '{name}'")),
        _ => Err("MIDI FX param must be name or index".to_string()),
    }
}

/// The harmony in force on `beat` in one track's ascending `(beat, harmony)`
/// timeline: the last change at or before it, or `None` before the track's
/// first change (a later chord in the same chunk never applies early).
fn harmony_at(
    timeline: &[(f64, crate::process::TrackHarmony)],
    beat: f64,
) -> Option<&crate::process::TrackHarmony> {
    timeline
        .iter()
        .rev()
        .find(|(at, _)| *at <= beat + 1e-9)
        .map(|(_, harmony)| harmony)
}

#[cfg(test)]
mod harmony_at_tests {
    use super::harmony_at;
    use crate::process::TrackHarmony;

    #[test]
    fn harmony_at_is_none_before_the_first_change() {
        let chord = TrackHarmony {
            chord: vec![0.0, 4.0, 7.0],
            key_mask: 0b1010_1011_0101,
        };
        let timeline = vec![(0.5, chord.clone())];
        assert_eq!(harmony_at(&timeline, 0.0), None);
        assert_eq!(harmony_at(&timeline, 0.5), Some(&chord));
        assert_eq!(harmony_at(&timeline, 0.75), Some(&chord));
    }
}
