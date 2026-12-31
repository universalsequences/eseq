//! The slice voice pool from the UI VM (docs/voice-pool-spec.md §3): the
//! host commands that build it, the natives that read and drive it, and
//! the track lists that leave its hidden tracks out.

use super::views::distro;
use super::*;

#[test]
fn lisp_builds_a_pool_and_a_combo_and_the_track_lists_leave_the_voices_out() {
    let mut h = distro();
    let shown_before = num(h.eval("(len (eseq.track-collapse/visible-track-indices))"));
    let rows_before = num(h.eval("(len (eseq.drum-rack-v2/render-items false))"));
    let tracks_before = h.app.tracks.len();

    h.eval(r#"(host-command "voice-pool-ensure" (dict :size 3 :steal "quietest"))"#);
    h.eval(r#"(host-command "combo-ensure" (dict :name "verse"))"#);
    h.drain();
    h.sync();
    h.show_all();
    assert_eq!(h.app.tracks.len(), tracks_before + 3);
    assert_eq!(h.app.pool_voice_tracks().len(), 3);

    // The voices are ordinary tracks that say what they are, and the grid,
    // the mixer and the arrangement skip them.
    let first = h.app.pool_voice_tracks()[0].0;
    assert_eq!(h.eval(&format!("(let ((t (eseq.kinds/track {first}))) t.pool-voice)")), Value::Bool(true));
    assert_eq!(h.eval("(let ((t (eseq.kinds/track 0))) t.pool-voice)"), Value::Bool(false));
    assert_eq!(num(h.eval("(len (eseq.track-collapse/visible-track-indices))")), shown_before);
    assert_eq!(num(h.eval("(len (eseq.drum-rack-v2/render-items false))")), rows_before);

    // The pool and its combo, read back.
    assert_eq!(num(h.eval("(len (get (voice-pool) :voices))")), 3.0);
    assert_eq!(h.eval("(get (voice-pool) :steal)"), Value::String("quietest".into()));
    let combo = num(h.eval(r#"(combo-id "verse")"#));
    assert_eq!(h.eval(r#"(get (first (combos)) :name)"#), Value::String("verse".into()));
    let bus = num(h.eval("(get (first (combos)) :bus)")) as u64;
    assert!(h.app.buses.iter().any(|channel| channel.id.0 == bus), "the combo's bus is a mixer bus");

    // A held chop has a voice, and its strip is set by name: the vocals of
    // this combo muted, the drums faded.
    h.eval(r#"(combo-hold "verse" :vocals :drums)"#);
    h.eval(r#"(combo-voice-set! "verse" :vocals :mute true)"#);
    h.eval(&format!("(combo-voice-set! {combo} :drums :level 0.25)"));
    let rendered = h.app.state.audio_rendered_sample();
    h.app.sync_voice_pool(rendered);
    assert_eq!(h.eval(r#"(get (combo-voice "verse" :vocals) :mute)"#), Value::Bool(true));
    assert_eq!(h.eval(r#"(get (combo-voice "verse" :vocals) :held)"#), Value::Bool(true));
    let vocals = num(h.eval(r#"(get (combo-voice "verse" :vocals) :track)"#)) as usize;
    let drums = num(h.eval(r#"(get (combo-voice "verse" :drums) :track)"#)) as usize;
    assert_ne!(vocals, drums);
    let params = &h.app.state.pattern.track_params;
    assert!(params[vocals].is_muted() && !params[drums].is_muted());
    assert!((params[drums].get_volume() - 0.25).abs() < 1e-6);
    for track in [vocals, drums] {
        assert_eq!(
            params[track].output(),
            sequencer::sequencer::TrackOutput::Bus(sequencer::sequencer::BusId(bus)),
            "a combo's voices feed its bus"
        );
    }
    assert_eq!(num(h.eval(r#"(combo-release "verse")"#)), 2.0);
    // Unknown combo ids and names both fail cleanly (returning false + status error).
    assert_eq!(h.eval("(combo-voice 999 :vocals)"), Value::Bool(false));
    assert_eq!(h.eval(r#"(combo-voice "missing" :vocals)"#), Value::Bool(false));
    assert_eq!(h.eval("(combo-release 999)"), Value::Bool(false));
    assert_eq!(h.eval(r#"(combo-release "missing")"#), Value::Bool(false));

    // Asking again changes nothing; removing the combo takes its bus.
    h.eval(r#"(host-command "voice-pool-ensure" (dict :size 2))"#);
    h.eval(r#"(host-command "combo-ensure" (dict :name "verse"))"#);
    h.eval(r#"(host-command "combo-remove" (dict :name "verse"))"#);
    h.drain();
    assert_eq!(h.app.pool_voice_tracks().len(), 3, "the pool only grows");
    assert!(!h.app.buses.iter().any(|channel| channel.id.0 == bus));
    assert_eq!(num(h.eval("(len (combos))")), 0.0);
}
