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

/// docs/combo-recording-spec.md from the UI VM: `combo-launch` recalls a
/// saved combo and fires its chops, `(combo-lane)` reads what the
/// arrangement recorded, the lane commands edit it, and a prune keeps the
/// values it refers to.
#[test]
fn lisp_launches_a_saved_combo_and_reads_and_edits_the_recorded_lane() {
    use sequencer::sequencer::{ComboEvent, ComboEventKind, ComboLaneTarget, ComboRegion, ProjectArrangement};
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
    h.drain();
    h.app.sync_audio_track_playback();
    let pass = |h: &mut Harness| {
        h.drain();
        h.app.sync_audio_track_playback();
        let rendered = h.app.state.audio_rendered_sample();
        h.app.sync_voice_pool(rendered);
        h.app.sync_combo_lane();
    };
    let text = |value: Value| match value {
        Value::String(text) => text,
        other => panic!("not a string: {other:?}"),
    };
    h.eval(&format!(
        r#"(host-command "combo-save"
             (dict :name "verse"
                   :chops (list (dict :voice :drums :chop (dict :track {t} :clip {id} :offset 0 :len 2000))
                                (dict :voice :vocals :mute true :chop (dict :track {t} :clip {id} :offset 4000 :len 4000)))))"#
    ));
    pass(&mut h);
    let verse = text(h.eval(r#"(get (combo-value "verse") :hash)"#));
    let combo = num(h.eval(r#"(combo-id "A")"#)) as u64;

    // Launch: the combo is recalled (its strips, its reference) and its
    // chops claim their voices, transport stopped or not. One undo step.
    let entries = h.app.history.undo_len();
    h.eval(r#"(host-command "combo-launch" (dict :combo "A" :value "verse" :dur 0.5 :fade (list 0 5)))"#);
    pass(&mut h);
    assert_eq!(h.app.history.undo_len(), entries + 1);
    assert_eq!(h.eval("(get (first (combos)) :value)"), Value::String("verse".into()));
    assert_eq!(h.eval(r#"(get (combo-voice "A" :vocals) :mute)"#), Value::Bool(true));
    assert!(num(h.eval(r#"(get (combo-voice "A" :drums) :track)"#)) >= 0.0, "the drums have a voice");
    // Nothing records while no arrangement pass is open.
    assert_eq!(num(h.eval("(len (combo-lane))")), 0.0);

    // A recorded region, as a pass would have left it.
    let chop = h.app.instances.voice_pool.values.chops().next().map(|(hash, _)| hash.to_string()).unwrap();
    let mut arrangement =
        h.app.state.committed_arrangement().unwrap_or_else(|| ProjectArrangement::new(h.app.tracks.len(), 8.0));
    arrangement.end_beat = arrangement.end_beat.max(8.0);
    let region = arrangement
        .insert_combo_region(ComboRegion {
            id: sequencer::sequencer::ClipId(0),
            target: ComboLaneTarget::Combo(combo),
            start_beat: 1.0,
            end_beat: 7.0,
            events: vec![
                ComboEvent { beat: 0.0, kind: ComboEventKind::Launch { value: verse.clone(), dur: Some(0.5), fade_in: 0.0, fade_out: 0.0 } },
                ComboEvent { beat: 2.0, kind: ComboEventKind::Slice { voice: Some("drums".into()), chop: chop.clone(), dur: None, fade_in: 0.0, fade_out: 0.0 } },
                ComboEvent { beat: 4.0, kind: ComboEventKind::Recall { value: verse.clone() } },
            ],
        })
        .unwrap();
    h.app.state.set_committed_arrangement(Some(arrangement)).unwrap();
    pass(&mut h);
    assert_eq!(
        h.eval("(str (map (lambda (r) (list r.id r.combo r.track r.start r.end)) (combo-lane)))"),
        Value::String(format!("(({} {combo} nil 1 7))", region.0))
    );
    assert_eq!(
        h.eval("(str (map (lambda (e) (list e.beat e.kind (get e :voice) (get e :dur))) (get (first (combo-lane)) :events)))"),
        Value::String(r#"((1 :launch nil 0.5) (3 :slice "drums" nil) (5 :recall nil nil))"#.into()),
        "events at their song beats"
    );
    assert_eq!(h.eval("(get (first (get (first (combo-lane)) :events)) :value)"), Value::String(verse.clone()));
    assert_eq!(h.eval("(get (nth (get (first (combo-lane)) :events) 1) :chop)"), Value::String(chop.clone()));

    // The lane keeps its values through a prune, whatever the combo refers to.
    h.eval(r#"(host-command "combo-forget" (dict :value "verse"))"#);
    h.eval(r#"(host-command "combo-values-prune" (dict))"#);
    pass(&mut h);
    assert!(h.app.instances.voice_pool.values.chop_by_hash(&chop).is_some());
    assert_eq!(num(h.eval("(len (combo-values))")), 1.0);

    // Clear the middle: the region is cut in two around it; one undo step.
    h.eval(r#"(host-command "combo-lane-clear" (dict :combo "A" :start 2 :end 4))"#);
    pass(&mut h);
    assert_eq!(
        h.eval("(str (map (lambda (r) (list r.start r.end (len r.events))) (combo-lane)))"),
        Value::String("((1 2 1) (4 7 1))".into())
    );
    h.undo();
    pass(&mut h);
    assert_eq!(num(h.eval("(len (combo-lane))")), 1.0);
    // Delete the region.
    h.eval(&format!(r#"(host-command "combo-lane-delete" (dict :ids (list {})))"#, region.0));
    pass(&mut h);
    assert_eq!(num(h.eval("(len (combo-lane))")), 0.0);
}
