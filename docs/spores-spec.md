# Spores — a local stem-remix instrument, rebuilt as eseq packages

Rev 1, 2026-12-04. Status: design. Nothing here is built except what §2.3
lists as existing.

Spores was a stem-remix app (spores.vision, shut down 2025). This document
reconstructs what it actually did from the three places its code survives,
then specifies how to rebuild it inside eseq: fully local, no cloud, with
songs and their stems as first-class citizens of the sample library and the
remix UI as a package.

Raw research notes (gitignored, may contain paths to private repos):
`.local/spores-research/` — `spores-next-report.md` (host app),
`zp-shield-report.md` (exported project graph), `zequencer-engine-report.md`
(engine), `zen-halftime-extract.md` (the halftime DSP, full SSA listing and
per-sample pseudocode), plus the scripts that regenerate them.

---

## 1. What Spores was

### 1.1 Three pieces

| Piece | Where it survives | What it did |
| --- | --- | --- |
| Host | `~/code/spores-next` (Next.js) | Library, upload, cards dock, overlays, key routing; talked to the engine only by `postMessage` |
| Engine | `~/code/zp-shield` (an exported zequencer project, `window.projectId` = `QmRpHt…` which is the project JSON in the same folder) | Audio graph, orb shader, warp, FX macros, recorder; 2,712 nodes in 121 subpatches |
| Backend | `~/code/spores/beat-processor-code/process.py`, `~/code/spores/chords/chord-key.py`, `~/code/Jointist` | Stem split, structure analysis, loudness, key |

zequencer itself (`~/code/visual-sampler/sequencer/src`, nodes in `zobject/`)
is the runtime the export ran on.

### 1.2 The session model

- A session has a **base track** (the song clicked first) and up to three
  other tracks. The base sets master BPM and key.
- Three **cards**: Rhythm (drums + bass, summed server-side into
  `rhythm.mp3`), Vocals, Synths (Demucs `other`).
- Each card offers **four options**: the base track's stem of that type plus
  pool stems of the same type, deduplicated, first four by slot. A stem quieter
  than −40 LUFS is replaced by another track's stem so no option is silent
  ("conflict resolution"; it is about silence, not key).
- In the engine each card is **two sampler tracks**: base slot and alt slot.
  An option goes into one of them. A **crossfade** per card blends them
  (linear: base `1−c`, alt `≈1.02c`, 1.08c for rhythm, 10 ms ramp).
- An alt stem from another song is **loudness-matched** to the base:
  `gain = clamp(10^((baseLUFS − segLUFS)/19.5), 0.2, 2)`, ×0.9 for vocals.
- Secondary tracks are **tempo-normalized**: double/halve their BPM until it
  sits in `[base/1.5, base×1.75]`, then halve if > 180 or double if < 65.
- **Key match**: root difference folded to ±6, ±3 semitones for a major/minor
  mismatch (relative key), folded again (`getTransposeDiff`,
  `engine/json/lazyLoading.js:367`).
- **Sections** come from allin1: segments < 4 s dropped, each must contain a
  downbeat; valid sections for a card are those above −40 LUFS in that stem,
  capped at 10; a swap lands on the loudest one. Swaps execute only on bar
  boundaries (`step % 32 <= 1`); when a section ends the stem advances to the
  next. Clicking a section twice (or double-pressing a card within 300 ms)
  loops it: start snaps to the bar, default length 4 bars, drag-editable in
  1/32 notes (start snaps to 16, length to multiples of 32, min 8).

### 1.3 Time and pitch

- **Warp is a tempo-grid retrigger, not a stretcher.** Every 16th note the
  sample retriggers at the position a tempo-mapped playhead should have
  reached; each grain plays at native rate × transpose ratio, fade-in
  8 ms × smoothness, 2 ms release, at most 3 overlapping voices
  (`effects/midi/WarpEffect.js:298-592`). This is the Spores *sound*, and it is
  what eseq's sampler Beats mode with a 1/16 grid already does (§5.2).
- Warp factor is inverse: `2` = 1x, `4` = ÷2, `1` = ×2. Loop lengths scale by
  `warp/2`.
- **Quantize** re-snaps the computed position to the nearest analysed beat
  every N steps (downbeat when N > 8) and stores the error as a nudge
  (`spores/quantize.ts`). The +0.058 s constant was MP3 decoder latency and does
  not carry over.
- **Transpose** is varispeed per grain (`2^(st/12)`), so tempo stays fixed.
- **Tape speed** (play-speed slider and play/stop): `bpm' = bpm/3 +
  (2/3)·bpm·(1−s)`, detune `−2000·s` cents on every sampler, ramped 300 ms on
  stop and 400 ms on start. With Shift, only detune moves.

### 1.4 The orb

`zorb-moved [x, y]` → ×3.24 → one active quadrant, amount `|x|·|y|`, each with
its own power curve. Shift locks quadrants so two effects stack.

| Quadrant | Curve | What it does |
| --- | --- | --- |
| Q1 top-right — **throw** | pow 2 | Vocal/drum sends from −70/−90 dB up to ≈ −17/−10 dB; tape delay wet 0 → 0.566, feedback 0.1 → 0.68; halftime engine into granular-delay mode |
| Q2 bottom-right — **filter / reverse** | pow 0.125 | Instrumental LP 20 kHz → ≈ 300 Hz; vocals cut (bus comp out → 0); vocal HP 49 → 826 Hz; delay rate → triplet; reverse-halftime on, its "flanger" control = q2^0.125 |
| Q3 bottom-left — **halftime** | pow 0.5 | Halftime wet = √q3 (4 grain voices at half speed, −12 st), EQ tilt (431 Hz −3.2 dB, 80 Hz −2.4 dB, 1883 Hz +5 dB) |
| Q4 top-left — **gate / stutter** | pow 0.08 | Trance gate (envelope sustain, instrumental static gain → 0, pan sweep); stutter cycle 64 / 24 / 16 32nds at the 0.2 / 0.6 thresholds; roll 8 above 0.85 |
| Q1 × Q3 (Shift-lock only) | `(q1·q3)^0.2` | Instrumental bus sent into the rhythm bus |
| Near the x axis | — | Vocal bus pan = x/0.3 |

The host only *displayed* these (`quadrants [reverb, filter, halftime, gate]`
overlay: gate reads 1/4 < 0.7, 1/8t < 0.95, else 1/16, "Stutter 1/8th" > 0.98;
"hold shift to lock effect" when exactly one is active).

### 1.5 Keys and gestures

| Input | Effect |
| --- | --- |
| hold **z / x / c** (rhythm / vocals / synths) + move orb | Quadrant picks option NW, NE, SW, SE = 0..3 once past 0.08 from centre; swaps **on entry**, so sweeping auditions stems live. Swaps ignored for 250 ms after the key is released |
| hold **v** + stem key, move horizontally | Card crossfade, relative: `clamp((x+0.3)/0.6)·2−1 + start`; active slot flips below 0.48 / above 0.52; empty alt slot auto-loads the first pool stem |
| hold **1 / 2 / 3**, move vertically | Card warp `2·2^round(−y·5)`, overlay ladder ¼x … 4x |
| **q / w / e** | Press a card; while pressed, digits 1–0 load sections 1–10, arrows step sections while looping, **u** expands |
| **a / s / d** | Shuffle: next stem of that card, trying to keep the section label |
| **r** | Reverse halftime |
| **Shift** | Lock the active FX quadrant(s) |
| play-speed slider | Pitch ladder overlay (0, ±5, ±12, ±17 st) with tape-speed coupling |
| drag card label vertically | Card transpose, 30 px per octave step (±4); with Cmd, 20 px per semitone |

### 1.6 Buses and FX chain

- **Vocals bus**: panner, HP 49 Hz, tape delay (saturator → EQ8 → feedback
  delay, 8th note; wet 0, fb 0.1 at rest), gain, send into instrumental bus,
  compressor.
- **Instrumental bus**: panner (envelope-modulated), gain, send into rhythm
  bus, **halftime engine** (zen DSP, §7), EQ8, LP 20 kHz, gate gain,
  compressor 19.7:1.
- **Rhythm bus**: compressor 17.6:1, gain; Roll (beat repeat) on the rhythm
  tracks, Tidal stutter on a utility track.
- **Master**: compressor −3.6 dB, 5.3:1.

### 1.7 Visuals

The orb shader existed only as `gl.*` node graphs. Its audio input was
message-rate: master meter polled every 20 ms, `((dB+80)/86)^2`, then
`pow 2 → avg 4 → sqrt → pow 4.5 → ×4 ×1.42` into `metergl`, and a 20-frame
`meterlong`. Plus per-stem stereo oscilloscope textures, orb position /
press point / shift-lock, and a five-colour palette. `alez.spore` already ports
the shader (eseq-ls0p).

### 1.8 Analysis, as it ran in production

| Job | What production used |
| --- | --- |
| Stems | AudioShake (hosted), earlier Demucs `htdemucs` |
| BPM, beats, downbeats, labelled sections | allin1 (needed CUDA + NATTEN; ran on a rented EC2 GPU) |
| Per-section loudness | librosa RMS + pyloudnorm LUFS per stem |
| Key | **Jointist** multi-instrument transcription → `chord-key.py` heuristic (Essentia was tried and rejected) |

The key heuristic (`~/code/spores/chords/chord-key.py`): count transcribed
notes per pitch class (no octave, no duration weighting); for each root score
the major and minor scale as the sum of counts over the scale list, which
contains the root twice (so the root breaks relative-key ties); highest score
wins. Transcription-then-scale-membership is the part that made it good.

---

## 2. Shape of the rebuild

### 2.1 Core vs packages

Everything that is useful beyond Spores goes in core; the remix instrument is
packages. That is the modularity claim: core gains *songs with stems and
analysis* as a general library capability, and a package composes it.

| Layer | Owns |
| --- | --- |
| **Core: library** | Songs ↔ stems in the sample data model (§3), the analysis document, attributes, import option, background jobs |
| **Core: tools** | Pinned local analysis toolchain (§4) |
| **Core: engine** | Quantized sampler retarget, grid anchoring, per-frame kind tick, package-owned tracks (§5.5) |
| **Effects** | `Spore Halftime` dgenlisp effect (+ standalone reverb), synced gate (§7) |
| **`alez.spore`** (exists) | The orb as a generic joystick controller with quadrant macros |
| **`alez.spores`** (new) | The remix instrument: session, cards, rig, keymap, library view; depends on `alez.spore` |

### 2.2 Why not one package

A package cannot ship Rust natives, cannot extend the sample schema, and the
import modal is core. And dragging "the vocals of this song" onto any eseq
track is worth having without Spores.

### 2.3 What eseq already has

- Orb shader, four owned quadrant macros, Shift pin, panel docking
  (`content/packages/alez.spore`, eseq-ls0p, eseq-1m34, eseq-3lw2).
- Sampler Beats warp with grid down to 1/32 and tail fill
  (`instruments/beats_warp.rs`, `warp_grid.rs`); `speed`, `sample_bpm`; audio
  tracks with `warp_scale` 0.5/2.0.
- Quantized launch for scenes and patterns (`quantized_launch.rs`).
- Macros with ranges and curves (`macro-ensure`, `macro-map-param`,
  `macro-set-curve`); groups, buses, sends.
- Effects: reverbs, Space Echo / Str8 Delay, Filter, EQ8, compressors,
  **Slowdown** (varispeed/stretch, halftime candidate), **DJ Mixer** (synced
  loop buffer, beat-repeat candidate), Roar (crush).
- aubio BPM + onsets (`analysis.rs`, in-memory cache only); waveform overviews.
- Pointer events with modifiers; keymap modes (`define-mode`).
- Content-addressed sample store + SQLite index + provenance model
  (`docs/sample-provenance-spec.md`): sources, captures, **derivations**,
  attributes (designed, eseq-25g0.11 open), crates (eseq-25g0.13 open).
- Durable background job host pattern (`learn_job.rs`) and the
  fetch-and-pin tool pattern (`scripts/fetch_dgenlisp.sh` + `.lock`).

---

## 3. Songs and stems in the library

### 3.1 Principles

1. **A song is a sample.** The full mix is imported like any file: same hash
   (of the source bytes), same store, same provenance. Nothing about it is
   special until it is split.
2. **A stem is a sample derived from a song.** It is a real, content-addressed
   sample, usable on any track, referenced by hash from projects. It is *not*
   a cache: projects depend on its exact bytes.
3. **Song-level analysis is a document on the song**, not a pile of
   attributes. Beats, sections and per-stem loudness are structured and
   time-aligned. Scalars that you sort or filter on (BPM, key, duration) are
   *projected* from it into attributes.
4. **Everything recomputable is keyed by recipe.** Re-splitting with a better
   model is a new stem set, not an overwrite.
5. **The user's corrections are journal facts** and win over detection, per
   the existing layering (§3.4 of the provenance spec).

### 3.2 Where it lands in the provenance model

```
record source (artist / album)
      ▲  effective source resolves through the parent (provenance §3.2)
song sample ──── analysis doc  analysis/<song-hash>/<recipe>.json
      ▲               └─ projected attrs: bpm, key, duration (detect:* layers)
      │ derivation method = 'stem', role, recipe
 ┌────┼──────────┬──────────┐
vocals  drums    bass      other        (stem samples)
  ▲
  │ derivation method = 'region'  (a chop the user made from a stem)
chop
```

A chop of a stem resolves its record source through stem → song → record with
no new code: that is exactly the recursive resolution provenance §3.2 already
specifies.

### 3.3 Schema

`sample_derivations` already has one parent per sample, which is right for
stems. It gains two nullable columns:

```sql
ALTER TABLE sample_derivations ADD COLUMN role   TEXT;  -- 'vocals' | 'drums' | 'bass' | 'other' | 'piano' | 'guitar' | …
ALTER TABLE sample_derivations ADD COLUMN recipe TEXT;  -- 'demucs-mlx:htdemucs_ft@<ver>' — what produced it
CREATE INDEX idx_sample_derivations_stems
    ON sample_derivations(parent_hash, method, recipe);
```

`method` gains `'stem'`. Roles are an open string with a canonical set, like
source kinds. The journal's existing derivation fact gains `role` and
`recipe`; an older build ignores the unknown fields.

A song's **stem set** is the query `parent_hash = ? AND method = 'stem' AND
recipe = ?`. No table: a set has no facts of its own beyond its members. If
one turns out to need them (a user-chosen "preferred" set), add
`stem_set_prefs(parent_hash PRIMARY KEY, recipe)`.

Which recipe is "current" when a song has several: user preference, else the
newest recipe in the tool lock's preference order.

### 3.4 The analysis document

`<library>/analysis/<song-hash>/<recipe>.json`, written atomically by the
analysis job, versioned by a `schema` field:

```jsonc
{
  "schema": 1,
  "song": "<hash>", "recipe": "allin1-mlx@…+basic-pitch@…+keyheur@1",
  "stems": { "vocals": "<hash>", "drums": "<hash>", "bass": "<hash>", "other": "<hash>" },
  "sample_rate": 44100, "duration_frames": 13230000,
  "bpm": 143.0,
  "beats": [0.412, 0.832, …],              // seconds
  "downbeats": [0.412, 2.091, …],
  "beat_positions": [1, 2, 3, 4, 1, …],
  "segments": [ { "start": 0.41, "end": 18.2, "label": "intro" }, … ],
  "loudness": {                             // per segment, per role (LUFS)
    "vocals": [-38.2, -14.1, …], "drums": […], "bass": […], "other": […],
    "mix": […]
  },
  "key": { "value": "Am", "scores": { "Am": 412, "C": 398, … } },
  "notes_ref": "<hash of notes.mid or notes.json>"   // the transcription, kept
}
```

It is durable (minutes of compute per song) but recomputable, so it lives
beside the store, not in the journal, and rebuilding the index re-reads it.
The transcription is kept: it is the input to key, and later to chord display
(the old engine's dead `current-chord` message) and pitch-aware search
(`pc_set`, provenance §3.5).

Projection into attributes (needs eseq-25g0.11): on the song, under origin
`detect:<recipe-part>`:

| attribute | from |
| --- | --- |
| `bpm` | `bpm` |
| `key` | `key.value` |
| `duration_ms` | file |
| `stems` (new, text) | comma list of roles present, so the browser can filter "has stems" |

**Inheritance.** Provenance §3.5 says attributes do not inherit through
derivations, because a region has its own key and tempo. A stem is the
opposite case: it is sample-aligned with its parent, so its tempo and grid
*are* the parent's. Use the escape hatch the spec left: an attribute
definition may opt into inheritance **for `method = 'stem'` only**. `bpm` and
`key` opt in; nothing inherits through `region`.

### 3.5 Corrections

| Correction | Stored as |
| --- | --- |
| BPM, key | `user` attribute layer on the song (existing mechanism); stems inherit it |
| Grid offset (first downbeat), half/double | journal fact `analysis_patch {song, recipe, downbeat_offset_s, bpm_scale}` |
| Section label or boundary edits | journal fact `analysis_patch {song, recipe, segments: […]}` replacing the list |

The reader applies patches over the document. Re-analysis with a new recipe
starts clean (patches are per recipe) except the attribute layers, which are
recipe-independent and keep winning.

### 3.6 Storage cost

The store holds `<hash>.wav`. A 5-minute stereo 44.1 kHz song is ≈ 53 MB as
16-bit WAV; with four stems ≈ 265 MB per song, ≈ 3 GB per album. "Throw every
album in" needs:

- **FLAC in the store** for samples over a length threshold and for all stems
  (lossless, ≈ 50–60 %). The store's lookup and availability scan
  (`sample_db/mod.rs` ~1688–1720) learn a second extension; identity is still
  the source-bytes hash.
- Stems written as 24-bit FLAC (the separator outputs float).
- No stored `rhythm` sum: Spores puts drums and bass on two tracks that switch
  together (§5.1), which also lets you drop the bass alone.

Memory at play time is the other half: a decoded 5-minute stem is ≈ 106 MB as
f32 stereo. Spores keeps four options per card ready for instant swaps, which
can mean 16+ decoded buffers. Budget: decode lazily on first audition, LRU
cap, and consider an i16 resident format for long samples (§10, open).

### 3.7 Library UI

- The flat sample list hides `method = 'stem'` rows by default (filter chip
  "stems" shows them). A song with stems shows a stems badge and expands to its
  roles. Each stem drags anywhere like a sample.
- Albums are `record` sources (provenance slice 5, the source grid). The
  old Spores folders ("alez beats", "dark ass old samples") are **crates**
  (eseq-25g0.13).
- Context menu on any long sample: **Split stems & analyse**; on a song:
  **Re-analyse**, **Choose stem set**, **Delete song and stems**. Deleting only
  the mix leaves stems with a dangling `parent_hash` and `parent_title`, which
  the derivation table already allows.

### 3.8 Import

The import modal (`content/ui/sample-import.lisp`) gets one checkbox:
**Split stems & analyse (local)**, remembered across sessions. Commit imports
the mixes immediately as today, then enqueues one job per new hash. The browser
shows per-song progress. Idempotent by `(hash, recipe)`: importing an album you
already split costs nothing.

---

## 4. Local analysis toolchain

### 4.1 Pipeline per song

1. **Separate**: quality over speed (decided 2026-12-04). Default to the
   RoFormer family via mlx-audio-separator: a Mel/BS-RoFormer vocal model for
   `vocals`, and a multi-stem RoFormer for drums/bass/other if one benchmarks
   cleaner than `htdemucs_ft`, else htdemucs_ft for the instrumental stems
   (a mixed recipe). demucs-mlx (≈ 114× real-time on an M4 Max,
   self-reported) stays available as a fast recipe. Benchmark here before
   pinning.
2. **Structure**: all-in-one-mlx (`allin1-mlx`): BPM, beats, downbeats,
   labelled sections. It consumes the demixed stems, so it reuses step 1.
   Alternative: tactus (Swift + MLX, allin1-compatible JSON).
3. **Loudness**: integrated LUFS per section per stem (pyloudnorm, or
   EBU R128 in Rust; trivial either way).
4. **Transcribe**: basic-pitch (Spotify; ships a Core ML model) on `other`,
   `vocals` and `bass`.
5. **Key**: port `determine_key` exactly (§1.8), including the double-counted
   root. Fallback for sparse transcriptions (drums-only beats): S-KEY
   (Deezer, MIT, ONNX export exists). Record both in `key.scores` provenance.
6. **Write**: stems into the store (FLAC), derivation facts, the analysis
   document, attribute projection.

Before step 4–5 ships, A/B the heuristic on basic-pitch against a handful of
songs whose Jointist key the old database recorded, if any export of that
table survives locally.

### 4.2 Packaging the tools

Phase 1: a pinned Python environment managed by `uv`, following the dgenlisp
pattern:

- `content/stem-tools.lock`: Python version, `uv.lock` hash, model weight URLs
  and sha256s, per target (arm64-apple-macos only at first).
- `scripts/fetch_stem_tools.sh`: idempotent, sha256-verified; installs under
  `crates/sequencer/tools/stem-tools/` for development and under Application
  Support for release builds.
- One entry point, `eseq-stems`, speaking the package-native-tools protocol
  (`docs/package-native-tools-spec.md`): JSON request on stdin, NDJSON
  progress/result on stdout. Building that spec's host side (`tool-start`,
  `:on-progress`, `:on-done`, `tool-cancel`) is the natural place for the job
  runner, even though this first tool is core-owned.
- The job host follows `learn_job.rs`: snapshot inputs, `events.jsonl`,
  survives restart, resumes a half-done batch.
- Nothing runs or downloads without consent: the import checkbox is the
  consent, and the first use offers the download with its size.

Phase 2 (later, optional): replace the Python environment with a single native
binary (Swift + MLX, as tactus shows is feasible) so release builds ship no
Python.

Licences to check before shipping beyond personal use: Demucs code and
weights (MIT), MLX ports, allin1 weights, basic-pitch (Apache-2.0), S-KEY
(MIT). keysh is excluded (weights are non-commercial).

---

## 5. Engine

### 5.1 The rig

Per Spores session (created by the `alez.spores` kind, ids stored in its
`:document`):

| Card | Tracks | Bus |
| --- | --- | --- |
| Rhythm | base: drums + bass, alt: drums + bass (4 audio tracks, switched in pairs) | Rhythm bus |
| Vocals | base, alt (2) | Vocals bus |
| Synths | base, alt (2) | Instrumental bus |

Plus a master chain (compressor −3.6 dB 5.3:1), buses as §1.6 with eseq
effects (§7.3), and the four quadrant macros mapped as §7.3.

*As built (2026-12-05, eseq-asc.6):* the rig's tracks are **audio tracks**
(`instance-add-owned-track :type "audio"`), each with a Utility insert, and
every stem is a session audio clip on its track
(docs/audio-session-clips-spec.md). Spores has no private audio engine.

### 5.2 Warp

*As built (2026-12-17):* every Spores segment clip uses **Complex** warp
(`:warp :complex`, polyphonic phase-vocoder time-stretch with ahead-of-time
priming), driven by per-downbeat warp markers and the segment's unrounded
`sample_bpm`. 1x/÷2/×2 and the ¼x…4x ladder rescale `sample_bpm` and the
clip's warp markers proportionally. Transpose is independent of tempo via
`audio-track-pitch!`.

### 5.3 Swaps, sections and loops

*As built (2026-12-17):* swaps, sections and loops are **per-segment
session audio clips** in explicit mixer clip slots, with no launch-time
timing overrides:

- When a song is loaded onto a slot's rig track(s) (Base song on A tracks,
  Alt song on B tracks), every playable segment is eagerly created as its
  own looping audio clip (`audio-clip-create ... :scene <next-free-slot>`)
  with its bar-aligned start, loop bounds, anchor, unrounded segment BPM
  and **per-downbeat warp markers** (`:warp-marker-frames`) stored directly
  on the clip.
- Beat `0` (`1.1.1`) of each clip sits at the segment's downbeat, and every
  subsequent downbeat in the segment is pinned to its cumulative beat
  (counting analysed `beats` per bar so 2-beat turnarounds, 3/4 bars, and
  skipped downbeats never double/half-stretch, and scaled by the tempo fold
  ratio). When a segment ends off a 4/4 bar boundary, the loop end snaps to
  the last whole-bar marker so looping never wraps half a bar out of phase.
- Launching a segment calls `(audio-clip-launch track clip :quantize :bar
  :in-phase ... :from-beat <shared>)` with zero `:start`/`:loop`/`:anchor`
  overrides — so the mixer, Clip View, scenes and arrangement all see and
  edit the exact same clips, and multi-stem launches share one `:from-beat`
  so they never straddle a bar boundary.
- `÷2` / `×2` / warp ladder write `:sample-bpm` on the song's segment clips;
  changing `:sample-bpm` on a clip with warp markers rescales its markers
  proportionally around beat `0` in the host, keeping every downbeat locked
  at the new speed.
- The `Loop` toggle narrows the active segment clip to a bar-aligned 4-bar
  loop directly on the clip (or restores its full bar-aligned segment loop).
- Play starts every current clip from the top on its own, so the play edge
  only refreshes gains and pitch; Stop ramps every clip out. Pitch is
  `audio-track-pitch!` (the card transpose + key match + tape detune,
  independent of tempo); playheads read `audio-clip-status :position`.

`sampler-retarget` stays as a general tool for sampler tracks (it is
documented and tested, and retargeting a sampler voice is still useful to
instruments that play samples through the sampler's envelopes and
modulation); Spores no longer uses it.

*Original plan (superseded):* the Beats timeline is integrated from note-on, so starting a stem at a section
is a retrigger with a start offset. Needed:

```
(sampler-retarget track :sample <hash> :start <frames> :loop (<start> <len>)
                        :quantize :bar)
```

executed on the audio thread at the next boundary (reusing
`quantized_launch.rs` boundary detection), with the buffer already resident.
It replaces sample, start and loop region atomically and retriggers; the old
voice fades through the existing Beats fade voices. Section advance (when a
section ends, go to the next) is Lisp scheduling the next retarget.

### 5.4 Grid anchoring

Phase 1: uniform BPM with the first downbeat as anchor (start offsets computed
from `downbeats`). Phase 2: optional re-anchor every N steps to the nearest
analysed beat (the old quantize), for live-played material that drifts.

### 5.5 Other core gaps

| Gap | Note |
| --- | --- |
| Per-frame tick for kinds/widgets | Orb spring + jiggle release (eseq-ls0p.4), smoothed overlays |
| Package-owned tracks | Kinds can only own `:sequencer`. Either add `:tracks`/`:buses` ownership (cleanup on delete) or do manual cleanup in Lisp; Spores is the "real second user" the kinds spec waits for |
| Crossfade + gain trim | Macro on two track volumes (linear, as the original) plus a per-slot trim for the LUFS match; no new engine work |
| Tape speed | Project tempo + global detune ramp (§1.3), or Slowdown on master; decide by ear |
| Transport input for dgenlisp effects | The halftime port needs BPM and a beat phase; no existing dgenlisp effect reads tempo (Beads taps it). Verify what the dgen host ABI exposes; add if missing |

---

## 6. The orb in Spores

`alez.spore` stays a generic controller; `alez.spores` configures it:

- **Amount law** option: `|pos|/reach` (today) or Spores' `|x|·|y|·k`; per
  quadrant power curves via `macro-set-curve` (2, 0.125, 0.5, 0.08).
- **Card mode**: while z/x/c is held, quadrants select options (dead zone
  0.08, swap on entry, 250 ms release guard) instead of driving FX.
- **v** crossfade, **1/2/3** warp ladder, **q/w/e** card press + digit
  sections, **a/s/d** shuffle, **r** reverse, Shift lock (exists as pin).
- Keys live in a `define-mode` keymap active while the Spores panel is
  focused, so single letters do not fight the global keymap.
- Overlays: quadrant FX readout, warp ladder, pitch ladder, the option
  thumbnails at the four quadrants.
- Shader uniforms: master meter → `metergl`/`meterlong` with the exact chain
  in §1.7.

---

## 7. Effects

### 7.1 `Spore Halftime` (dgenlisp port of the zen graph)

The single most characteristic sound in Spores. Full pseudocode and every node
are in `.local/spores-research/zen-halftime-extract.md` §4 and Appendix A.
Summary of the algorithm:

- **Clock**: beat phasor at BPM/60 with 8-, 4- and 16-beat ramp dividers,
  phase-locked to the transport.
- **Record**: the buffer records **reverb(input + feedback)** with L/R
  swapped. Buffer length is one bar, `floor(4·SR·60/bpm)`.
- **Read**: an 8-beat ramp wrapped to the first half of the buffer = half
  speed; reverse reads `1 − 4-beat ramp` over the whole buffer. A collision
  guard reads a quarter-buffer behind when read meets write.
- **Grains**: 4 voices, 1/8 beat (1/4 in granular mode), offset by a quarter
  period; rate 0.5 (−12 st) in halftime, 1 otherwise, ±1.2 % jitter scaled by
  gd²; triangle → trapezoid → raised-cosine window; per-voice gain
  1.8/1.6/1.4/0.96, pan spray 0.8·gd⁴.
- **Post**: highpasses at 130.9 Hz (Q 2) / 114.2 Hz (Q 1), two diffusers per
  side (152 and 235 × 0.696 samples, g 0.669) blended by gd, dc-blocked
  feedback 1.25·gd back into the record path.
- **Reverb** (one per channel, *before* the buffer): HP 407.65 Hz, ≈ 198-sample
  predelay, four combs with **negative** damped feedback (1687/.990,
  2251/.998, 2053/.974, 1601/.998; delays ×0.886 L, ×0.859 R), three series
  allpasses (1051, 336.8, 105) whose size grows with `flanger`.
- **Out**: `mix(in, grains + 0.4·reverb(other channel), wet)`,
  `wet = max(gd, ht, rvw)`; the 0.4 reverb return is on only when halftime is
  off.

Parameters, matching the original control channels so the quadrant macros
map 1:1: `halftime` (ht), `granular` (gd, 0..0.7), `reverse` (0/1),
`reverse-wet`, `flanger`, `delay-div` (8th / triplet).

Port rules:

- Scale every sample-count constant by `SR/44100`; the original hard-coded
  44100 in three places and the sound was tuned there.
- Drop buffer B and the tempo-change crossfade for v1 (only matters during a
  BPM change); keep the quarter-buffer collision read.
- Keep: reverb before the buffer, L/R swap, negative comb feedback,
  per-grain latched rate, 4× overlap, window shape, per-voice gains.
- The +12 st voice-3 branch is unreachable in the original (needs gd > 0.75,
  max 0.7); omit.

**Golden reference**: zen compiles to JavaScript (`~/code/zen/src`, the copy in
`visual-sampler/sequencer/src/zen`). Compile the extracted graph to JS, render
a fixed test signal offline in Node at fixed BPM and settings, and compare the
dgenlisp port against it with the C-harness method
(`dgenlisp-c-harness-method`). This gives a numeric parity check instead of
"sounds about right".

Also ship the pre-buffer reverb alone as **`Spore Verb`**: it is the "0.4
return" the user heard whenever halftime was off, and it is useful anywhere.
That gives the two effects asked for.

### 7.2 Gate and stutter

- **Synced trance gate** (new, small dgenlisp effect): rate 1/4, 1/8T, 1/16 by
  thresholds, depth, smoothing; Q4 drives it.
- **Stutter / roll**: DJ Mixer's synced loop buffer (div, gate) driven by Q4
  thresholds (cycle 64 → 24 → 16 32nds, roll 8 above 0.85). If DJ Mixer cannot
  be driven that way, a Roll effect is a small Rust or dgenlisp addition.

### 7.3 Quadrant → eseq mapping

| Quadrant | eseq targets |
| --- | --- |
| Q1 throw | Vocals and rhythm send levels to a shared delay/verb return; Space Echo or Str8 Delay wet 0→0.566, feedback 0.1→0.68; `Spore Halftime.granular` 0→0.7 |
| Q2 filter | Instrumental Filter cutoff 20 kHz → 300 Hz; Vocals bus volume → 0; Vocals HP 49 → 826 Hz; delay division → triplet; `Spore Halftime.reverse` on, `flanger` |
| Q3 halftime | `Spore Halftime.halftime`; EQ8 tilt bands |
| Q4 gate | Gate depth / rate; DJ Mixer roll thresholds; instrumental gain |
| Q1×Q3 | Instrumental → rhythm bus send (only with Shift-lock) |

---

## 8. The `alez.spores` package

- **Kind** `spores` (`:document`): base song, per-card options (4 hashes +
  recipe), active slot, crossfade, section/loop per slot, warp and transpose
  per card, rig ids. `:on-create` builds the rig (§5.1) and maps macros.
- **Panel**: orb (from `alez.spore`) with the three cards below: waveform with
  section bands and bar grid, section label, 1x/÷2/×2, Quantize, BPM,
  transpose readout (drag), four option buttons, fader (cubic taper, max gain
  4); expanded card view with loop drag.
- **Library view**: songs with stems, grouped by record source and crate,
  search, drag a song onto a slot, a card, or a quadrant.
- **Session logic** in Lisp: option selection with the silence rule, tempo
  normalization, key match, LUFS trim, section choice and advance, shuffle.
- **Export**: bounce the mix and the three card buses; import the bounce as a
  new song whose stems are the card bounces (derivation `method = 'remix'`,
  parents recorded in the journal), so a saved remix is itself remixable, as
  "saves" were.

---

## 9. Slices

Ordered by dependency; each is a bead under one epic.

**A. Library (core)**
1. FLAC in the sample store (long samples, stems).
2. Stems in the data model: `method='stem'`, `role`, `recipe`; journal fields;
   query natives (`song-stems`, `song-analysis`, `songs-query`).
   Depends on provenance attributes (eseq-25g0.11) for the projection only.
3. Analysis document reader/writer, attribute projection, stem-only
   inheritance, `analysis_patch` corrections.
4. Browser: hide/nest stems, stems badge, context actions; crates (eseq-25g0.13)
   for folders.

**B. Toolchain (core)**
5. Benchmark + licence check on this Mac: demucs-mlx vs RoFormer, allin1-mlx vs
   tactus, basic-pitch + heuristic vs S-KEY. Pick recipes.
6. `stem-tools.lock` + `fetch_stem_tools.sh` + `eseq-stems` entry point.
7. Job host (package-native-tools host side or a `learn_job` sibling), progress
   in the browser, import checkbox, context action.

**C. Engine (core)**
8. `sampler-retarget` quantized swap.
9. Per-frame kind tick (closes eseq-ls0p.4's blocker).
10. Package-owned tracks/buses (or documented manual cleanup).
11. Transport (BPM + beat phase) input for dgenlisp effects, if missing.

**D. Effects**
12. Zen golden-reference renderer (Node) for the halftime graph.
13. `Spore Halftime` dgenlisp port + parity test.
14. `Spore Verb` standalone.
15. Synced gate; stutter via DJ Mixer or a Roll effect.

**E. `alez.spores`**
16. Kind, rig creation, macro mapping (no stem logic yet: hand-loaded stems).
17. Cards UI + session logic (options, silence rule, tempo/key/LUFS, sections).
18. Orb card mode + keymap + overlays.
19. Library view.
20. Tape speed, export/remix-as-song.

A playable milestone needs 2, 5–8, 13, 16–18: split locally, load three cards,
swap by quadrant on the bar, halftime under Q3.

---

## 10. Open questions

1. **Resident audio format.** f32 decoded stems cost ≈ 106 MB per 5 minutes.
   i16 residency for long samples, or LRU over the 4×3 options?
2. ~~Recipe choice for vocals.~~ Decided 2026-12-04: cleaner wins; RoFormer
   for vocals at least (§4.1). Open only: which exact checkpoints, settled by
   slice 5.
3. **Keep the mix after splitting?** It is needed for preview and re-analysis;
   dropping it would save ≈ 20 % of the per-song footprint.
4. **Rhythm as two tracks** (drums + bass pair) vs a stored sum. This spec picks
   two tracks; it costs two extra tracks and a little more Lisp.
5. **Where the library lives** (provenance open question 1) also decides where
   `analysis/` and the tool install go in release builds.
6. **Spores as a separate document type?** A Spores session could be a normal
   eseq project with the kind docked in Main (eseq-3lw2), which is this spec's
   assumption, or a dedicated mode with its own window chrome.

### 8.1 UI decisions (2026-12-04)

- The rig is ordinary tracks, visible and editable on the Main tab, grouped
  like the zequencer buses (Rhythm, Vocals, Instrumental). Each track carries
  a **Utility** insert (new builtin): `gain` is the crossfade macro's target,
  `trim` holds the LUFS match, so the track fader stays the user's.
- Spores gets its own tab as a kind instance, **singleton** per project
  (`def-kind … :singleton true`).
- `def-kind` gains **`:sidebar`**, a function of the instance like `:view`.
  The host makes a per-instance sidebar buffer and the instance's view
  carries it, so the rail column shows it in place of the browser while the
  tab is up — the same mechanism the patch tab already uses via
  `add-view :sidebar`, now open to package kinds. A rail toggle returns to
  the normal browser.
- Spores `:view`: orb centred, three cards below, expanded card editor along
  the bottom, overlays over the orb. `:sidebar`: songs library (album/crate
  groups, search, analysis progress, drag to slot/card/quadrant), session
  readouts (base song, BPM, key), live FX meters.
