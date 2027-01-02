# Combos and chops as saved values — spec

Status: rev 1 (2026-12-31). Step 3 of the Spores redesign ("Spores: from
mashups to plunderphonics"). Builds on docs/voice-pool-spec.md (combos, pool
voices, strips) and docs/audio-slice-events-spec.md (`seq-emit-slice`,
`eseq.chop`).

## 1. Summary

Step 2 made a combo a place to play: a submix bus and the pool voices its
chops claim. What played there was gone when it stopped, and a chop's mute
and level were playback state.

This step makes what a combo plays a **value** the project keeps:

- a **chop value** is a span of an audio source and how it plays;
- a **combo value** is a set of chops that play together, each with its
  voice key and its strip (mute, level);
- each is stored under the **hash of its content**, and a **name** is a
  pointer to a hash that can be moved;
- **save what's playing** captures a combo as a combo value;
- **recall** gives a combo a saved value's strips, and the combo keeps a
  **reference** to the value, not a copy of it;
- a strip set by hand (`combo-voice-set!` from the UI) is saved with the
  project and is an undo step.

Nothing new plays audio. A saved chop plays through `chop-hit` like any
chop; a saved combo plays through `combo-hit`, which is `chop-hit` for each
of its chops.

## 2. Model

| Thing | What it is | Where it lives |
|---|---|---|
| Chop value | `{source, start, len, rate, pitch, gain}`: a span of an audio source in source frames. | `ProjectVoicePool::values` (`combo_values::ComboLibrary`), saved |
| Combo value | `{chops: [{voice, chop: hash, mute, level}]}`, sorted by voice. | The same library, saved |
| Hash | 16 hex digits (64 bits of the SHA-256 of the value's content). | The value's key |
| Name | A pointer from a string to a hash. Chops and combos have separate names. | The same library, saved |
| Reference | A name (`"verse"`), or `"#hash"` (at least 4 digits that match one value). | Wherever a value is used |
| Combo's reference | The value a combo was last recalled from or saved as. | `ProjectCombo::value`, saved |
| Saved strips | The strips set by hand on a combo's chops. | `ProjectCombo::strips`, saved |

### Name versus hash

A value is immutable: "editing" one is saving another. Its hash is computed
from its content, so the same content is stored once and a hash always
means the same thing.

A name is how a person finds a value, and it moves: saving under a name
that exists points the name at the new value and leaves the old one where
it was, under its hash. So the two kinds of reference mean different
things, and the caller chooses:

- a **name** follows the name: a combo recalled as `"verse"` refers to
  whatever "verse" is after the next save;
- a **`#hash`** is fixed: it is that content for as long as it is stored.

Values are saved by an explicit act (a save command), never by a nudge: a
combo's strips are its working state, and moving a fader changes the
combo, not the value it refers to. `(combos)` reports `:dirty` when a
combo's strips have left the value it refers to.

Nothing is dropped behind the caller's back. A value with no name stays
under its hash until `combo-forget` removes it or `combo-values-prune`
drops everything unreachable (no name, no combo referring to it, and for a
chop no stored combo using it).

### What a chop value is

A chop in `eseq.chop` is a span of one clip on one track:
`{:track :clip :offset :len}`. That names a place in this project, and the
place does not last: Spores deletes a stem's clips when the stem leaves its
card and makes new ones when it comes back.

A chop value names the audio instead: the clip's source (`samples/<sha256>.wav`
for a stored sample) and the span in source frames (`start` is the clip's
start plus the chop's offset). Its hash covers the source's identity, the
span and the rate, pitch and gain. The identity of a stored sample is its
content hash, whatever path reached it, so the same chop hashes alike in
another project or on another machine.

Stored values are rounded so that noise does not make new ones: positions
to a thousandth of a frame, rate and gain to six places, pitch and level to
four.

To play, a chop value is **resolved** to a clip the project holds now
(`audio_track::voice_pool::resolve_chop`): a clip of that source which
starts at or before the chop and has not ended by its start. The clip it
was saved from comes first (kept beside the value as a hint, outside the
hash), then a clip that holds the whole span, then any. With no such clip
the chop is unplayable and reads as nil.

A chop value carries no clip settings. The clip that plays it applies its
own transpose, gain and edit stack, as it does for any slice.

## 3. Lisp API

### Saving and recalling (host commands, each one undo step)

`:combo` is a combo's id or name; a `ref` is a value's name or `"#hash"`.

```lisp
;; Save what combo A is playing, as "verse".
(host-command "combo-save" (dict :combo "A" :name "verse"))

;; Save a combo value from data. A :chop is a chop (eseq.chop) or the ref
;; of a saved one. With :combo, that combo then refers to the value.
(host-command "combo-save"
  (dict :name "intro" :combo "A"
        :chops (list (dict :voice :drums  :chop "kick")
                     (dict :voice :vocals :chop c :mute true :level 0.5))))

;; Give combo A the strips of "verse"; it now refers to "verse".
(host-command "combo-recall" (dict :combo "A" :value "verse"))

(host-command "combo-name"   (dict :value "#9f2a41c0" :name "verse dry"))
(host-command "combo-forget" (dict :value "verse"))        ; un-point the name
(host-command "combo-forget" (dict :value "#9f2a41c0"))    ; remove the value
(host-command "chop-save"    (dict :chop c :name "kick"))
(host-command "chop-forget"  (dict :value "kick"))
(host-command "combo-values-prune" (dict))
```

- `combo-save` without `:name` stores the value under its hash only; the
  status line gives the hash.
- A save that stores nothing new and moves nothing leaves no undo entry.
- `combo-forget` / `chop-forget` on a name only un-points the name. On a
  `#hash` they remove the value and every name of it; a chop a stored combo
  uses is refused.
- All apply on the next frame, like any host command.

### Reading (UI and `:tick`)

| Native | Result |
|---|---|
| `(combo-value ref)` | `{:hash :names (…) :chops ({:voice :mute :level :hash :chop} …)}`, or nil. `:chop` is the saved chop resolved to a clip (below), carrying its `:voice`; nil when no clip holds its audio. |
| `(combo-saved combo)` | The value combo `combo` refers to, in the same shape, or nil. |
| `(combo-values)` | `({:hash :names (…) :voices (key …)} …)`: every stored combo. |
| `(chop-value ref)` | `{:track :clip :offset :len :rate :pitch :gain :hash}`: a chop for `chop-hit`, on whichever clip holds its audio now. nil when `ref` names none or the audio is not in the project. |
| `(chop-values)` | `({:hash :names (…) :source :start :len :rate :pitch :gain :playable} …)`: every stored chop. |
| `(combos)` | Each combo now also has `:value` (its reference), `:hash` (what that names now) and `:dirty` (its strips have left the value). |

### Playing a saved combo (`:tick`)

```lisp
(import eseq.chop)
(def-sequencer "verse"
  :resolution :1
  :requires (eseq.chop)
  ;; Whatever combo A refers to, every bar, each chop on its own voice.
  :tick (eseq.chop/combo-hit (combo-saved "A") :combo "A" :dur 4))
```

`(combo-hit value :combo c …)` fires every chop of a value into combo `c`
with `chop-hit`'s keys (`:at :dur :rate :pitch :gain :fade`) and returns how
many fired. A nil value and an unplayable chop fire nothing.

This is the reference at work: the sequencer holds no chops. It names the
combo, the combo names a value, and a recall or a save under the same name
changes what the next tick plays. `(combo-value "verse")` or
`(combo-value "#9f2a41c0")` pins it instead.

The value's mutes and levels are strips, not part of a hit: `combo-recall`
sets them on the combo.

### Strips (`combo-voice-set!`)

```lisp
(combo-voice-set! "A" :vocals :mute true)              ; saved, one undo step
(combo-voice-set! "A" :drums :level 0.4)               ; saved; a drag is one step
(combo-voice-set! "A" :drums :level 0 :fade 2000 :save false)   ; playback only
```

Called from the UI, the change is heard at once (as before) and saved with
the project on the next control pass, as an undo step. Level changes of one
strip less than 700 ms apart are one drag and one step. `:save false` keeps
a UI call playback state, for a performance gesture that should not be in
the project.

Called from a generator `:tick` it is always playback state: a tick runs
on every boundary, and its strips are re-made by playing, not by loading.

## 4. Save what's playing

The scheduler notes every slice it claims a pool voice for
(`VoicePool::note_played`, from `scheduler::lookahead::resolve_slice`): the
clip, its source, the source frame the slice starts on, its length, and the
slice's own rate and gain (before the clip's transpose and gain). The table
keeps the last two per `(combo, voice key)`, because the scheduler runs
ahead of the audio: what a chop plays "now" is the last slice that has
started, not the last one scheduled.

`App::combo_save_recorded` (the `combo-save` command with a `:combo` and no
`:chops`) then:

1. takes the chops of the combo that have a voice now (held or sounding);
   when none does (the transport is stopped), every chop that has played;
2. makes a chop value of each one's last slice: its span as emitted
   (`:offset` and `:len`, to the clip's end when the slice gave no `:len`),
   not cut at its `:dur`, which is how the sequencer played it and not what
   the chop is;
3. reads each chop's strip as it stands in the table, so a mute a `:tick`
   set is captured too;
4. stores the chops and the combo value, points the name, makes the combo
   refer to the value and sets the combo's saved strips to the ones
   captured, in one undo step.

`:pitch` and `:rate` reach the scheduler as one signed rate, so a captured
chop has that rate and a pitch of 0.

It fails, changing nothing, when nothing has played in the combo, or when a
chop's length is not known yet (a slice with no `:len` on a clip with no
loop end whose source is still decoding).

## 5. Engine

```
UI  combo-voice-set!        VoicePool::set_strip        heard now
                            VoicePool::queue_strip_edit
App control pass            save_pending_strip_edits    ProjectCombo::strips, undo step
                            publish_combo_values        library + strips -> table
scheduler  resolve_slice    VoicePool::note_played      what each chop plays
natives    combo-value …    VoicePool::library          + resolve_chop (clip board)
```

- **Project state.** The library, each combo's saved strips and its
  reference are in `ProjectInstances::voice_pool`. Every edit goes through
  the instances' recorded mutation, so each is one undo entry
  (`EditPatch::InstanceStructure`) and saves with the project.
- **The table follows the project.** `App::sync_voice_pool` runs on every
  control pass. When the instances changed (an edit, an undo, a load) it
  hands the table the library and, per combo, the difference between the
  saved strips it last published and the ones the project has now: changed
  strips are set at once (no fade), strips the project no longer lists go
  back to the default. A strip only a `:tick` set is not in either list and
  is left alone. A level that did not change keeps its fade, so
  `(combo-voice-set! c :drums :level 0 :fade 2000)` from the UI is saved as
  level 0 and still fades.
- **Saved strips are canonical.** A strip that says nothing (unmuted at
  the default level) is not stored, and strips are kept by voice, so two
  combos that stand alike compare alike.
- **Recall.** `combo-recall` replaces the combo's saved strips with the
  value's: a chop the value does not list goes back to the default strip.
  It does not hold, release or start anything; what plays is the
  sequencer's business.
- **Export.** The export worker loads the project and runs the same
  control pass before its first block, so saved strips and the library are
  in place for a bounce.
- **Projects.** Opening a project resets the table; the next pass
  publishes that project's library and strips.

## 6. Not in this step

- Spores does not use combos yet. Its cards still launch and loop session
  clips on the rig's tracks, and Hit mode still fires on them; neither
  plays through the pool, so there is nothing of Spores for "save what's
  playing" to capture. Moving the cards onto combos is the next step, and
  Hit mode's per-card sequencer and chopping are left as they are.
- No UI for the library: no list of saved combos, no save or recall
  button. The commands and natives above are the surface.
- A combo value holds chops and strips, not timing: when and how often its
  chops fire is the sequencer's (`combo-hit`'s `:dur`, the generator's
  resolution).
- Per-voice pan, sends and inserts are not part of a strip, so not part of
  a combo value.
- A combo recall was not recorded into the arrangement in this step. It
  is now, with slices and launches: docs/combo-recording-spec.md.
- Values are per project. There is no export of a library to another
  project; the hashes are stable across projects so that one can follow.
- A chop value resolves by source and span only. A clip that plays it with
  a different transpose, gain or edit stack than the one it was saved from
  sounds different.
- `combo-voice-set!` from a `:tick` is not saved (§3), so a strip a tick
  drives and a strip the project saved for the same chop are two writers;
  the last one to act is heard.
