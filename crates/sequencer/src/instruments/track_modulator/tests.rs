use super::engine::harness::Node;
use super::engine::*;
use super::*;

const SR: i32 = 48_000;

fn simple(rise: f32, fall: f32) -> Node {
    let mut node = Node::new(SR);
    node.set(STATE_RISE_MS, rise).set(STATE_FALL_MS, fall);
    node
}

#[test]
fn zero_rise_and_fall_generates_finite_pulse() {
    let mut node = simple(0.0, 0.0);
    node.set(PARAM_PULSE_SAMPLES as usize, 4.0)
        .set(PARAM_PULSE_LEVEL as usize, 0.5)
        .set(PARAM_TRIGGER as usize, 1.0);
    assert_eq!(node.render(8, &[]), [0.5, 0.5, 0.5, 0.5, 0.0, 0.0, 0.0, 0.0]);
}

#[test]
fn disabled_modulator_outputs_silence_and_resets_display_phase() {
    let mut node = simple(0.0, 0.0);
    node.set(PARAM_ENABLED as usize, 0.0)
        .set(PARAM_PULSE_SAMPLES as usize, 4.0)
        .set(PARAM_PULSE_LEVEL as usize, 1.0)
        .set(PARAM_TRIGGER as usize, 1.0);
    assert_eq!(node.render(8, &[]), [0.0; 8]);
    assert_eq!(node.state[STATE_VALUE], 0.0);
    assert_eq!(node.state[PARAM_TRIGGER as usize], 0.0);
    assert_eq!(node.state[STATE_DISPLAY_PHASE], 0.18);
}

#[test]
fn display_phase_advances_across_zero_slew_pulse_duration() {
    let mut node = simple(0.0, 0.0);
    node.set(PARAM_PULSE_SAMPLES as usize, 4.0)
        .set(PARAM_PULSE_LEVEL as usize, 1.0)
        .set(PARAM_TRIGGER as usize, 1.0);
    node.render(2, &[]);
    let phase = node.state[STATE_DISPLAY_PHASE];
    assert!(phase > 0.18 && phase < 0.82, "phase should advance through the gate plateau, got {phase}");
}

#[test]
fn scheduled_pulse_starts_at_local_frame() {
    let mut node = simple(0.0, 0.0);
    assert_eq!(node.render(8, &[(3, 2.0, 0.5, 0.0)]), [0.0, 0.0, 0.0, 0.5, 0.5, 0.0, 0.0, 0.0]);
}

#[test]
fn scheduled_pulse_level_updates_on_retrigger() {
    let mut node = simple(0.0, 0.0);
    let out = node.render(8, &[(0, 2.0, 1.0, 0.0), (4, 2.0, 0.25, 0.0)]);
    assert_eq!(out, [1.0, 1.0, 0.0, 0.0, 0.25, 0.25, 0.0, 0.0]);
    assert_eq!(node.state[PARAM_PULSE_LEVEL as usize], 0.25);
}

#[test]
fn simple_mode_spans_chunk_boundaries_without_a_seam() {
    // 1 ms rise at 48 kHz is a 48-sample ramp; a 300-frame block crosses two
    // internal chunk boundaries.
    let mut whole = simple(1.0, 1.0);
    let one_block = whole.render(300, &[(10, 200.0, 1.0, 0.0)]);
    let mut split = simple(1.0, 1.0);
    let mut pieces = split.render(100, &[(10, 200.0, 1.0, 0.0)]);
    pieces.extend(split.render(200, &[]));
    assert_eq!(one_block, pieces);
    assert!(one_block[9] == 0.0 && one_block[150] > 0.9 && one_block[299] < 0.2);
}

fn adsr(attack: f32, decay: f32, sustain: f32, release: f32) -> Node {
    let mut node = Node::new(SR);
    node.set(STATE_MODE, MODE_ADSR as f32)
        .set(STATE_ADSR_ATTACK_MS, attack)
        .set(STATE_ADSR_DECAY_MS, decay)
        .set(STATE_ADSR_SUSTAIN, sustain)
        .set(STATE_ADSR_RELEASE_MS, release);
    node
}

#[test]
fn adsr_runs_attack_decay_sustain_then_releases_at_note_end() {
    // 1 ms stages = 48 samples each; note held for 200 samples.
    let mut node = adsr(1.0, 1.0, 0.5, 1.0);
    let out = node.render(320, &[(0, 200.0, 1.0, 0.0)]);
    assert!((out[23] - 0.5).abs() < 0.03, "half way up the attack: {}", out[23]);
    assert!((out[47] - 1.0).abs() < 1e-3, "attack peak: {}", out[47]);
    assert!((out[71] - 0.75).abs() < 0.03, "half way down the decay: {}", out[71]);
    assert!((out[120] - 0.5).abs() < 1e-4, "sustain: {}", out[120]);
    assert!((out[199] - 0.5).abs() < 1e-4, "sustain holds to the note's end");
    assert!((out[223] - 0.25).abs() < 0.03, "half way through the release: {}", out[223]);
    assert_eq!(out[260], 0.0, "released");
    assert_eq!(node.state[STATE_DISPLAY_PHASE], DISPLAY_PHASE_NONE);
}

#[test]
fn adsr_scales_with_the_note_velocity() {
    let mut node = adsr(0.0, 0.0, 1.0, 0.0);
    let out = node.render(8, &[(1, 4.0, 0.5, 0.0)]);
    assert_eq!(out, [0.0, 0.5, 0.5, 0.5, 0.5, 0.0, 0.0, 0.0]);
}

#[test]
fn switching_mode_mid_output_starts_the_new_mode_from_rest() {
    // A free LFO is mid-cycle when the user picks ADSR: with no note the
    // envelope must be silent, not parked at the LFO's last level.
    let mut node = lfo(40.0);
    assert!(node.render(300, &[])[299] > 0.2);
    node.set(STATE_MODE, MODE_ADSR as f32);
    let out = node.render(64, &[]);
    assert!(out.iter().all(|value| *value == 0.0), "{:?}", &out[..4]);
    assert_eq!(node.state[STATE_DISPLAY_PHASE], DISPLAY_PHASE_NONE);
}

#[test]
fn a_disabled_modulator_keeps_counting_bars() {
    let mut node = lfo(1.0);
    node.set(PARAM_ENABLED as usize, 0.0)
        .mod_param(vm::PARAM_TRANSPORT_BAR_PHASE, 0.99)
        .mod_param(vm::PARAM_TRANSPORT_BAR_PHASE_INC, 0.001);
    // 100 frames from 0.99 at 0.001 per frame: one bar line passes.
    node.render(100, &[]);
    assert_eq!(node.state[STATE_KERNEL + vm::IDX_BAR_COUNT], 1.0);
}

/// A two-point ramp 0 -> 1, unsynced, `length_ms` long.
fn ramp_curve(length_ms: f32) -> Node {
    let mut node = Node::new(SR);
    node.set(STATE_MODE, MODE_CURVE as f32)
        .set(STATE_CURVE_SYNC, 0.0)
        .set(STATE_CURVE_MS, length_ms)
        .set(STATE_CURVE_RELEASE_MS, 0.0)
        .set(STATE_CURVE_COUNT, 2.0)
        .set(curve_point_cell(0, 0), 0.0)
        .set(curve_point_cell(0, 1), 0.0)
        .set(curve_point_cell(1, 0), 1.0)
        .set(curve_point_cell(1, 1), 1.0);
    node
}

#[test]
fn fixed_curve_plays_only_the_notes_share_then_cuts() {
    // 10 ms = 480 samples of curve; a 120-sample note reaches a quarter of it.
    let mut node = ramp_curve(10.0);
    let out = node.render(200, &[(0, 120.0, 1.0, 0.0)]);
    assert!((out[60] - 0.125).abs() < 0.01, "an eighth in: {}", out[60]);
    assert!((out[119] - 0.248).abs() < 0.01, "the note's end: {}", out[119]);
    assert_eq!(out[120], 0.0, "zero release cuts");
}

#[test]
fn stretched_curve_runs_whole_inside_the_note_whatever_its_length() {
    for note in [48.0f32, 480.0] {
        let mut node = ramp_curve(10.0);
        node.set(STATE_CURVE_TIME, CURVE_TIME_STRETCH as f32);
        let out = node.render(600, &[(0, note, 1.0, 0.0)]);
        let n = note as usize;
        assert!((out[n / 2] - 0.5).abs() < 0.03, "{note}: half way {}", out[n / 2]);
        assert!(out[n - 1] > 0.97, "{note}: the curve's end {}", out[n - 1]);
        assert_eq!(out[n], 0.0);
    }
}

#[test]
fn curve_release_glides_to_zero_from_where_the_note_ended() {
    let mut node = ramp_curve(10.0);
    node.set(STATE_CURVE_RELEASE_MS, 1.0);
    let out = node.render(400, &[(0, 240.0, 1.0, 0.0)]);
    let at_end = out[239];
    assert!((at_end - 0.5).abs() < 0.01);
    assert!((out[240 + 23] - at_end * 0.5).abs() < 0.02, "half the release: {}", out[263]);
    assert_eq!(out[240 + 48], 0.0);
}

#[test]
fn curve_holds_its_last_point_or_loops_when_the_note_outlasts_it() {
    let mut hold = ramp_curve(1.0);
    let out = hold.render(200, &[(0, 150.0, 1.0, 0.0)]);
    assert_eq!(out[100], 1.0, "held at the last point");

    let mut looped = ramp_curve(1.0);
    looped.set(STATE_CURVE_LOOP, 1.0);
    let out = looped.render(200, &[(0, 150.0, 1.0, 0.0)]);
    assert!((out[48 + 24] - 0.5).abs() < 0.03, "second pass half way: {}", out[72]);
}

#[test]
fn synced_curve_length_follows_the_tempo() {
    // A quarter note at 120 bpm is 24000 samples; at 240 bpm, 12000.
    for (bpm, half_way) in [(120.0f32, 12_000usize), (240.0, 6_000)] {
        let mut node = ramp_curve(10.0);
        node.set(STATE_CURVE_SYNC, 1.0)
            .set(STATE_CURVE_DIV, crate::effects::SyncDivision::Quarter as usize as f32)
            .mod_param(vm::PARAM_BPM, bpm);
        let mut out = Vec::new();
        out.extend(node.render(512, &[(0, 30_000.0, 1.0, 0.0)]));
        while out.len() <= half_way {
            out.extend(node.render(512, &[]));
        }
        assert!((out[half_way] - 0.5).abs() < 0.01, "{bpm} bpm: {}", out[half_way]);
    }
}

#[test]
fn curve_segments_bend() {
    assert_eq!(bend_progress(0.5, 0.0), 0.5);
    assert!(bend_progress(0.5, 1.0) < 0.1, "positive bend holds back");
    assert!(bend_progress(0.5, -1.0) > 0.9, "negative bend rushes out");
    assert_eq!(bend_progress(1.0, 0.7), 1.0);
    let mut node = ramp_curve(10.0);
    node.set(curve_point_cell(0, 2), 1.0);
    let out = node.render(480, &[(0, 480.0, 1.0, 0.0)]);
    assert!(out[240] < 0.1, "bent segment at half way: {}", out[240]);
}

/// A free-running LFO (gate off; a new Modulator starts with it on).
fn lfo(rate_hz: f32) -> Node {
    let mut node = Node::new(SR);
    node.set(STATE_MODE, MODE_LFO as f32)
        .set(STATE_LFO_RATE_HZ, rate_hz)
        .set(STATE_LFO_GATED, 0.0)
        .set(STATE_LFO_SHAPE, 3.0); // sawtooth: output is the phase
    node
}

#[test]
fn lfo_free_runs_without_any_note() {
    // 40 Hz at 48 kHz: a 1200-sample cycle.
    let mut node = lfo(40.0);
    let out = node.render(1200, &[]);
    assert!((out[299] - 0.25).abs() < 0.01, "{}", out[299]);
    assert!((out[899] - 0.75).abs() < 0.01, "{}", out[899]);
    assert!((node.state[STATE_DISPLAY_PHASE] - 0.0).abs() < 0.01 || node.state[STATE_DISPLAY_PHASE] > 0.99);
}

#[test]
fn lfo_retrig_restarts_the_cycle_at_each_note_and_gate_mutes_between_notes() {
    let mut node = lfo(40.0);
    node.set(STATE_LFO_RETRIG, 1.0);
    let out = node.render(1000, &[(500, 100.0, 1.0, 0.0)]);
    assert!(out[499] > 0.4, "free-running until the note: {}", out[499]);
    assert!(out[500] < 0.01, "restarted: {}", out[500]);

    // Gated is how a new Modulator starts.
    let mut gated = Node::new(SR);
    assert_eq!(gated.state[STATE_LFO_GATED], 1.0);
    gated.set(STATE_MODE, MODE_LFO as f32).set(STATE_LFO_RATE_HZ, 40.0).set(STATE_LFO_SHAPE, 3.0);
    let out = gated.render(1000, &[(500, 100.0, 1.0, 0.0)]);
    assert_eq!(out[499], 0.0);
    assert!(out[550] > 0.4, "audible inside the note: {}", out[550]);
    assert_eq!(out[600], 0.0);

    // A trig's velocity scales the swing, and stays until the next trig.
    let mut soft = lfo(40.0);
    let out = soft.render(1200, &[(0, 100.0, 0.5, 0.0)]);
    assert!((out[899] - 0.75 * 0.5).abs() < 0.01, "half velocity, half swing: {}", out[899]);
}

#[test]
fn lfo_amount_phase_and_extra_shapes() {
    let mut node = lfo(40.0);
    node.set(STATE_LFO_AMOUNT, 0.5).set(STATE_LFO_PHASE, 180.0);
    let out = node.render(600, &[]);
    assert!((out[299] - 0.5 * 0.75).abs() < 0.01, "quarter cycle + half offset, halved: {}", out[299]);

    let mut down = lfo(40.0);
    down.set(STATE_LFO_SHAPE, LFO_SHAPE_RAMP_DOWN as f32);
    let out = down.render(600, &[]);
    assert!((out[299] - 0.75).abs() < 0.01, "{}", out[299]);

    let mut steps = lfo(40.0);
    steps.set(STATE_LFO_SHAPE, LFO_SHAPE_RAND_STEP as f32);
    let out = steps.render(4800, &[]);
    assert_eq!(out[1300], out[2300], "held within a cycle");
    assert_ne!(out[1300], out[2500], "a new value each cycle");
    assert!(out.iter().all(|v| (0.0..=1.0).contains(v)));
}

#[test]
fn synced_lfo_locks_to_the_bar_phase() {
    let mut node = lfo(1.0);
    // One bar per cycle; the host says we are 30% into the bar, advancing.
    node.set(STATE_LFO_SYNC, 1.0)
        .set(STATE_LFO_DIV, crate::effects::SyncDivision::Whole as usize as f32)
        .mod_param(vm::PARAM_TRANSPORT_BAR_PHASE, 0.3)
        .mod_param(vm::PARAM_TRANSPORT_BAR_PHASE_INC, 0.0001);
    let out = node.render(100, &[]);
    assert!((out[0] - 0.3).abs() < 1e-3, "{}", out[0]);
    assert!((out[99] - (0.3 + 99.0 * 0.0001)).abs() < 1e-3, "{}", out[99]);
}

/// Slot 1 of the embedded modulator as an envelope that jumps to 1 for the
/// note (zero attack, full sustain).
fn with_env_slot(node: &mut Node) {
    node.mod_param(vm::slot_source_param_idx(0), vm::SOURCE_ENV as f32)
        .mod_param(vm::slot_param_idx(0, vm::PARAM_ENV_ATTACK_MS), 0.0)
        .mod_param(vm::slot_param_idx(0, vm::PARAM_ENV_DECAY_MS), 0.0)
        .mod_param(vm::slot_param_idx(0, vm::PARAM_ENV_SUSTAIN), 1.0)
        .mod_param(vm::slot_param_idx(0, vm::PARAM_ENV_RELEASE_MS), 0.0);
}

#[test]
fn embedded_slot_modulates_the_lfo_rate_in_octaves() {
    // Two octaves up while the note is held: 10 Hz -> 40 Hz.
    let mut node = lfo(10.0);
    with_env_slot(&mut node);
    let rate_dest = MOD_DESTS.iter().position(|dest| dest.name == "lfo rate").unwrap();
    node.set(depth_cell(rate_dest, 0), 2.0);
    let base = lfo(10.0).render(1024, &[(0, 2000.0, 1.0, 0.0)]);
    let modulated = node.render(1024, &[(0, 2000.0, 1.0, 0.0)]);
    let slope = |out: &[f32]| out[900] - out[800];
    assert!((slope(&base) - 100.0 * 10.0 / 48_000.0).abs() < 1e-3);
    assert!(
        (slope(&modulated) - 100.0 * 40.0 / 48_000.0).abs() < 2e-3,
        "four times the slope: {} vs {}",
        slope(&modulated),
        slope(&base)
    );
    assert!(node.state[STATE_KERNEL + vm::STATE_DISPLAY_SLOT_VALUE] > 0.99, "slot output is published");
}

#[test]
fn embedded_keytrack_slot_follows_the_notes_pitch() {
    let hz = |note: f32| 440.0 * 2f32.powf((note - 69.0) / 12.0);
    let amount_dest = MOD_DESTS.iter().position(|dest| dest.name == "lfo amount").unwrap();
    let level_for = |note: f32| {
        let mut node = lfo(40.0);
        // Pulse wave at full width reads as a constant 1 * amount.
        node.set(STATE_LFO_SHAPE, 2.0).set(STATE_LFO_WIDTH, 0.95).set(STATE_LFO_AMOUNT, 0.0);
        node.mod_param(vm::slot_source_param_idx(1), vm::SOURCE_KEYTRACK as f32);
        node.set(depth_cell(amount_dest, 1), 1.0);
        node.render(256, &[(0, 1000.0, 1.0, hz(note))])[200]
    };
    assert!((level_for(60.0) - 0.5).abs() < 0.01, "center note: {}", level_for(60.0));
    assert!((level_for(72.0) - 0.75).abs() < 0.01, "an octave up: {}", level_for(72.0));
    assert!((level_for(36.0) - 0.0).abs() < 0.01, "two octaves down: {}", level_for(36.0));
}

#[test]
fn slots_off_leave_every_destination_at_its_base() {
    let mut node = adsr(1.0, 1.0, 0.5, 1.0);
    let dest = MOD_DESTS.iter().position(|dest| dest.name == "sustain").unwrap();
    node.set(depth_cell(dest, 0), 0.5); // a depth with no source behind it
    let out = node.render(320, &[(0, 200.0, 1.0, 0.0)]);
    assert!((out[150] - 0.5).abs() < 1e-4);
}

#[test]
fn descriptor_keeps_the_original_params_first_and_every_cell_distinct() {
    let desc = descriptor();
    let names: Vec<&str> = desc.params.iter().map(|param| param.name.as_str()).collect();
    assert_eq!(&names[..4], &["enabled", "rise", "fall", "mode"]);
    assert_eq!(desc.params[1].node_param_idx, PARAM_RISE_MS as u32);
    assert_eq!(desc.params[2].node_param_idx, PARAM_FALL_MS as u32);
    assert_eq!(desc.params[3].default, MODE_SIMPLE as f32, "the simple mode stays the default");

    let mut cells = std::collections::BTreeSet::new();
    for param in &desc.params {
        assert!(cells.insert(param.node_param_idx), "{} shares cell {}", param.name, param.node_param_idx);
        let cell = param.node_param_idx;
        assert!(
            cell >= vm::MOD_PARAM_BASE || (cell as usize) < STATE_KERNEL,
            "{} must not land in runtime or kernel state",
            param.name
        );
        if cell >= vm::MOD_PARAM_BASE {
            assert!(((cell - vm::MOD_PARAM_BASE) as usize) < vm::KERNEL_STATE_SIZE);
        }
    }
    assert!(desc.params.len() <= crate::effects::MAX_SLOT_PARAMS);

    // One node hosts both the instrument's params and the embedded slots'
    // settings, so their p-lock identities must not collide.
    let mut ids = std::collections::BTreeSet::new();
    for param in &desc.params {
        let id = crate::neural::ParamNodeId::from_slot_param(7, 7, param.node_param_idx).expect("an identity");
        assert!(ids.insert((id.logical_id, id.node_param_idx)), "{} shares a p-lock identity", param.name);
    }

    // Every destination has one depth lane per slot, pointing back at it.
    assert_eq!(desc.instrument_modulation_targets.len(), MOD_DESTS.len() * vm::SLOT_COUNT);
    for (i, target) in desc.instrument_modulation_targets.iter().enumerate() {
        let dest = &MOD_DESTS[i / vm::SLOT_COUNT];
        assert_eq!(desc.params[target.base_param_idx].name, dest.name);
        assert_eq!(desc.params[target.base_param_idx].node_param_idx as usize, dest.cell);
        assert_eq!(
            desc.params[target.depth_param_idx].node_param_idx as usize,
            depth_cell(i / vm::SLOT_COUNT, i % vm::SLOT_COUNT)
        );
        assert_eq!(target.modulator_slot, i % vm::SLOT_COUNT + 1);
    }
    assert_eq!(desc.instrument_modulators.len(), vm::SLOT_COUNT);

    // Sources start off, and keytrack is on offer (the node knows its note).
    let source = desc.params.iter().find(|param| param.name == "mod1_source").unwrap();
    assert_eq!(source.default, vm::SOURCE_OFF as f32);
    assert_eq!(source.max, vm::SOURCE_KEYTRACK as f32);
}

#[test]
fn node_defaults_match_the_descriptor() {
    let node = Node::new(SR);
    for param in descriptor().params.iter() {
        let cell = if param.node_param_idx >= vm::MOD_PARAM_BASE {
            STATE_KERNEL + (param.node_param_idx - vm::MOD_PARAM_BASE) as usize
        } else {
            param.node_param_idx as usize
        };
        // The embedded slots keep the voice modulator's per-slot starting
        // settings; only what the node itself owns has to agree.
        if param.node_param_idx >= vm::MOD_PARAM_BASE && !param.name.ends_with("_source") {
            continue;
        }
        assert_eq!(node.state[cell], param.default, "{} (cell {cell})", param.name);
    }
}
