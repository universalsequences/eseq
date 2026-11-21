//! The Modulator track instrument end to end: a param set from the app
//! reaches the node that plays it, and routes into a Modulator cannot loop.

use super::*;
use crate::audio::engine;
use crate::instruments::track_modulator as tm;
use crate::instruments::voice_modulator as vm;
use crate::sequencer::ModDestination;

struct GraphGuard(engine::HeadlessEngine);
impl Drop for GraphGuard {
    fn drop(&mut self) {
        unsafe { self.0.destroy(); }
    }
}

fn app_for(engine: &engine::HeadlessEngine) -> App {
    let (tx, _rx) = std::sync::mpsc::channel();
    App::new(
        engine.state.clone(), engine.lg_ptr, engine.sample_rate,
        engine.buses.clone(), engine.master_recorder.clone(), tx,
    )
}

fn set_param(app: &mut App, track: usize, name: &str, value: f32) {
    let param_idx = app.graph.instrument_descriptors[track]
        .params
        .iter()
        .position(|param| param.name == name)
        .unwrap_or_else(|| panic!("the Modulator has no param {name}"));
    crate::app::try_apply_command(app, crate::app::AppCommand::SetInstrumentParam { track, param_idx, value })
        .unwrap_or_else(|error| panic!("set {name}: {error:?}"));
}

fn node_state(engine: &engine::HeadlessEngine, node_id: i32) -> Vec<f32> {
    let mut state = vec![0.0f32; tm::MODULATOR_ENVELOPE_STATE_SIZE];
    let mut size = 0usize;
    let copied = unsafe {
        crate::audiograph::get_node_state_into(
            engine.lg_ptr.0,
            node_id,
            state.as_mut_ptr().cast(),
            state.len() * std::mem::size_of::<f32>(),
            &mut size,
        )
    };
    assert!(copied, "the modulator node is on the watchlist");
    state
}

fn process(engine: &engine::HeadlessEngine, blocks: usize) {
    let mut output = [0.0_f32; 1024];
    for _ in 0..blocks {
        unsafe { engine.lg_ptr.process_next_block(output.as_mut_ptr(), 512) };
    }
}

#[test]
fn a_mode_and_its_settings_reach_the_node_without_a_trigger() {
    let guard = GraphGuard(engine::init_headless_engine(48_000, 2).unwrap());
    let engine = &guard.0;
    let mut app = app_for(engine);
    let track = app.graph_controller().add_modulator_track().unwrap();
    let node = app.graph.track_node_ids[track].mod_env_id;

    process(engine, 4);
    assert_eq!(node_state(engine, node)[tm::STATE_VALUE], 0.0, "the simple mode is silent with no note");

    // A free-running sawtooth LFO: output without any note, straight away.
    set_param(&mut app, track, "lfo shape", 3.0);
    set_param(&mut app, track, "lfo rate", 5.0);
    set_param(&mut app, track, "lfo gate", 0.0);
    set_param(&mut app, track, "mode", tm::MODE_LFO as f32);
    process(engine, 8);
    let state = node_state(engine, node);
    let first = state[tm::STATE_VALUE];
    assert!(first > 0.0 && first < 1.0, "the LFO is running: {first}");
    assert!((0.0..=1.0).contains(&state[tm::STATE_DISPLAY_PHASE]), "and shows its phase");
    process(engine, 4);
    assert_ne!(node_state(engine, node)[tm::STATE_VALUE], first, "and moving");

    // The embedded slots' settings land in the node's kernel block.
    set_param(&mut app, track, "mod2_source", vm::SOURCE_KEYTRACK as f32);
    set_param(&mut app, track, "mod lfo rate slot 2 amt", 1.5);
    process(engine, 2);
    let state = node_state(engine, node);
    assert_eq!(state[tm::STATE_KERNEL + vm::slot_source_param_idx(1)], vm::SOURCE_KEYTRACK as f32);
    let rate_dest = tm::MOD_DESTS.iter().position(|dest| dest.name == "lfo rate").unwrap();
    assert_eq!(state[tm::depth_cell(rate_dest, 1)], 1.5);
    // Tempo arrived when the track was built.
    assert_eq!(state[tm::STATE_KERNEL + vm::PARAM_BPM], app.state.transport.bpm.load(std::sync::atomic::Ordering::Relaxed) as f32);
}

#[test]
fn routes_into_modulators_never_close_a_loop() {
    let guard = GraphGuard(engine::init_headless_engine(48_000, 2).unwrap());
    let engine = &guard.0;
    let mut app = app_for(engine);
    let a = app.graph_controller().add_modulator_track().unwrap();
    let b = app.graph_controller().add_modulator_track().unwrap();
    let c = app.graph_controller().add_modulator_track().unwrap();

    // A modulates B's slots (ext1), B modulates C's: a chain, all live.
    app.graph_controller().set_mod_route_to_destination(a, 0, ModDestination::Track(b), 0).unwrap();
    app.graph_controller().set_mod_route_to_destination(b, 0, ModDestination::Track(c), 0).unwrap();
    assert_eq!(app.graph.applied_mod_routes.len(), 2);

    // C back into A would feed A its own output: kept in the scene, not wired.
    app.graph_controller().set_mod_route_to_destination(c, 0, ModDestination::Track(a), 0).unwrap();
    assert_eq!(app.state.current_mod_connections().len(), 3);
    assert_eq!(app.graph.applied_mod_routes.len(), 2, "the closing route carries nothing");
    let a_out = app.graph.track_node_ids[a].mod_out_ids[0];
    let c_out = app.graph.track_node_ids[c].mod_out_ids[0];
    assert!(app.graph.applied_mod_routes.iter().any(|(source, _)| *source == a_out));
    assert!(app.graph.applied_mod_routes.iter().all(|(source, _)| *source != c_out));

    // Breaking the chain lets it through.
    app.graph_controller().delete_mod_route_to_destination(a, 0, ModDestination::Track(b), 0).unwrap();
    assert!(app.graph.applied_mod_routes.iter().any(|(source, _)| *source == c_out));
}
