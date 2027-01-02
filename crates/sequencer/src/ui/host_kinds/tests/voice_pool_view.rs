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

/// A 16-bit mono WAV of `frames` frames at 48 kHz.
fn write_wav(dir: &std::path::Path, name: &str, frames: usize) -> String {
    let path = dir.join(name);
    let spec = hound::WavSpec { channels: 1, sample_rate: 48_000, bits_per_sample: 16, sample_format: hound::SampleFormat::Int };
    let mut writer = hound::WavWriter::create(&path, spec).unwrap();
    for n in 0..frames {
        writer.write_sample(((n % 480) as i16 - 240) * 50).unwrap();
    }
    writer.finalize().unwrap();
    path.display().to_string()
}

/// docs/combo-values-spec.md §3 from the UI VM: chops and combos saved as
/// values by host commands and read back by name or hash, a combo that
/// refers to its value and knows when its strips left it, a strip set by
/// hand that undoes, and "save what's playing".
#[test]
fn lisp_saves_combos_as_values_recalls_them_and_undoes_a_strip_set_by_hand() {
    let mut h = distro();
    let dir = tempfile::tempdir().unwrap();
    let wav = write_wav(dir.path(), "stem.wav", 48_000);
    let t = h.app.add_audio_track().unwrap();
    h.sync();
    h.eval(r#"(host-command "voice-pool-ensure" (dict :size 2))"#);
    h.eval(r#"(host-command "combo-ensure" (dict :name "A"))"#);
    h.drain();
    h.sync();
    let id = num(h.eval(&format!(r#"(audio-clip-ensure {t} "{wav}")"#))) as u64;
    h.eval(&format!("(audio-clip-set! {t} {id} :start 1000 :loop (list 1000 9000))"));
    h.drain();
    h.app.sync_audio_track_playback();
    let pass = |h: &mut Harness| {
        h.drain();
        h.app.sync_audio_track_playback();
        let rendered = h.app.state.audio_rendered_sample();
        h.app.sync_voice_pool(rendered);
    };
    let text = |value: Value| match value {
        Value::String(text) => text,
        other => panic!("not a string: {other:?}"),
    };

    // A named chop, and a combo of it and a span saved on the way.
    h.eval(&format!(
        r#"(import eseq.chop)
           (let ((whole (eseq.chop/clip-chop {t} {id})))
             (do
               (host-command "chop-save" (dict :chop (eseq.chop/chop-sub whole 0 2000) :name "kick"))
               (host-command "combo-save"
                 (dict :combo "A" :name "verse"
                       :chops (list (dict :voice :drums :chop "kick")
                                    (dict :voice :vocals :mute true :level 0.5
                                          :chop (eseq.chop/chop-sub whole 4000 4000)))))))"#
    ));
    pass(&mut h);
    assert_eq!(
        h.eval(r#"(let ((c (chop-value "kick"))) (str (list c.track c.clip c.offset c.len c.rate)))"#),
        Value::String(format!("({t} {id} 0 2000 1)"))
    );
    assert_eq!(h.eval(r#"(chop-value "snare")"#), Value::Nil);
    assert_eq!(num(h.eval("(len (chop-values))")), 2.0);
    let verse = text(h.eval(r#"(get (combo-value "verse") :hash)"#));
    assert_eq!(verse.len(), 16);
    assert_eq!(
        h.eval(
            r#"(str (map (lambda (e) (list e.voice e.mute (get e.chop :offset) (get e.chop :voice)))
                         (get (combo-value "verse") :chops)))"#
        ),
        Value::String(r#"(("drums" false 0 "drums") ("vocals" true 4000 "vocals"))"#.into()),
        "sorted by voice; each chop carries its voice"
    );
    assert_eq!(num(h.eval(r#"(get (nth (get (combo-value "verse") :chops) 1) :level)"#)), 0.5);
    // By hash it is the same value, and the name is listed on it.
    assert_eq!(
        h.eval(&format!(r##"(str (get (combo-value "#{verse}") :names))"##)),
        Value::String(r#"("verse")"#.into())
    );
    assert_eq!(h.eval(r#"(str (map (lambda (v) v.voices) (combo-values)))"#), Value::String(r#"(("drums" "vocals"))"#.into()));

    // The combo refers to the value and stands at it: the vocals muted.
    assert_eq!(h.eval("(get (first (combos)) :value)"), Value::String("verse".into()));
    assert_eq!(h.eval("(get (first (combos)) :hash)"), Value::String(verse.clone()));
    assert_eq!(h.eval("(get (first (combos)) :dirty)"), Value::Bool(false));
    assert_eq!(h.eval(r#"(get (combo-voice "A" :vocals) :mute)"#), Value::Bool(true));
    assert_eq!(h.eval(r#"(get (combo-saved "A") :hash)"#), Value::String(verse.clone()));

    // Unmute by hand: heard at once, saved with the project, one undo step.
    let entries = h.app.history.undo_len();
    h.eval(r#"(combo-voice-set! "A" :vocals :mute false)"#);
    pass(&mut h);
    assert_eq!(h.app.history.undo_len(), entries + 1);
    assert_eq!(h.eval("(get (first (combos)) :dirty)"), Value::Bool(true));
    h.undo();
    pass(&mut h);
    assert_eq!(h.eval(r#"(get (combo-voice "A" :vocals) :mute)"#), Value::Bool(true));
    assert_eq!(h.eval("(get (first (combos)) :dirty)"), Value::Bool(false));
    // :save false is playback state: nothing to undo.
    h.eval(r#"(combo-voice-set! "A" :drums :level 0.2 :save false)"#);
    pass(&mut h);
    assert_eq!(h.app.history.undo_len(), entries);
    h.eval(r#"(combo-voice-set! "A" :drums :level 0.8 :save false)"#);

    // Something else plays in the combo (the scheduler notes each slice it
    // claims a voice for); save what's playing under the same name.
    let combo = num(h.eval(r#"(combo-id "A")"#)) as u64;
    {
        let slots = h.app.state.audio_player_slots();
        slots.pool.claim(combo, "bass", 0, None, 0, |track| slots.slice_activity(track)).unwrap();
        let (source, start) = slots.board.with_clip(t, id, |clip| (clip.source.clone(), clip.start_frame as f64)).unwrap();
        let chop = sequencer::audio_track::voice_pool::PlayedChop {
            track: t,
            clip: id,
            source,
            start_frame: start + 6000.0,
            frames: 1000.0,
            rate: 1.0,
            gain: 1.0,
        };
        slots.pool.note_played(combo, "bass", 0, 0, chop);
    }
    h.eval(r#"(host-command "combo-save" (dict :combo "A" :name "verse"))"#);
    pass(&mut h);
    let bass = text(h.eval(r#"(get (combo-value "verse") :hash)"#));
    assert_ne!(bass, verse, "the name moved to the new value");
    assert_eq!(
        h.eval(r#"(str (map (lambda (e) (list e.voice (get e.chop :offset) (get e.chop :len))) (get (combo-value "verse") :chops)))"#),
        Value::String(r#"(("bass" 6000 1000))"#.into())
    );
    assert_eq!(
        num(h.eval(&format!(r##"(len (get (combo-value "#{}") :chops))"##, &verse[..8]))),
        2.0,
        "the hash still means the first"
    );
    assert_eq!(h.eval(r#"(get (combo-voice "A" :vocals) :mute)"#), Value::Bool(false), "not in what was saved");

    // Recall the first by hash; forget, name and prune.
    h.eval(&format!(r##"(host-command "combo-recall" (dict :combo "A" :value "#{verse}"))"##));
    pass(&mut h);
    assert_eq!(h.eval(r#"(get (combo-voice "A" :vocals) :mute)"#), Value::Bool(true));
    assert_eq!(h.eval("(get (first (combos)) :value)"), Value::String(format!("#{verse}")));
    h.eval(r#"(host-command "combo-forget" (dict :value "verse"))"#);
    h.eval(r#"(host-command "combo-values-prune" (dict))"#);
    pass(&mut h);
    assert_eq!(h.eval(r#"(combo-value "verse")"#), Value::Nil);
    assert_eq!(num(h.eval("(len (combo-values))")), 1.0, "the recalled value is kept by the combo that refers to it");
    h.eval(&format!(r##"(host-command "combo-name" (dict :value "#{verse}" :name "intro"))"##));
    pass(&mut h);
    assert_eq!(h.eval(r#"(get (combo-value "intro") :hash)"#), Value::String(verse));

    // The clip is deleted: the chop has no audio in the project, and says so.
    h.eval(&format!("(audio-clip-delete! {t} {id})"));
    pass(&mut h);
    assert_eq!(h.eval(r#"(chop-value "kick")"#), Value::Nil);
    assert_eq!(h.eval(r#"(str (map (lambda (c) c.playable) (chop-values)))"#), Value::String("(false false)".into()));
    assert_eq!(h.eval(r#"(get (first (get (combo-value "intro") :chops)) :chop)"#), Value::Nil);
}
