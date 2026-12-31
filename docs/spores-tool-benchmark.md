# Spores local analysis tools: benchmark, licences, recipe

Slice eseq-j4q6.5 (spike) and the contract eseq-j4q6.6 ships. Spec:
`docs/spores-spec.md` §1.8, §3.4, §4. Measured 2026-12-04 on an Apple M1 Max,
32 GB, macOS 26 (Darwin 25.5), Python 3.11 via uv. Other agents were
compiling Rust on the same machine throughout, so wall times are noisy upper
bounds; the uncontended end-to-end run is in §5.

## 1. What was tried

| Job | Tool (version) | Ran locally? |
| --- | --- | --- |
| Vocals | mlx-audio-separator 0.1.20: BS-RoFormer viperx ep317 (`model_bs_roformer_ep_317_sdr_12.9755.ckpt`), Mel-RoFormer Kim (`vocals_mel_band_roformer.ckpt`) | yes |
| 4/6 stems | mlx-audio-separator 0.1.20: BS-RoFormer SW (`BS-Roformer-SW.ckpt`, 6 stems); demucs-mlx 1.6.1 `htdemucs_ft` | yes |
| Structure | all-in-one-mlx (`allin1-mlx`) 1.0.14, Harmonix 8-fold ensemble, fed our stems via `stems_dir` | yes, first try; tactus/plain allin1 not needed |
| Transcription | basic-pitch 0.4.0, Core ML backend (bundled `nmp.mlpackage`, no TensorFlow on Python 3.11) | yes |
| Key | port of `chord-key.py` `determine_key`; S-KEY (deezer/skey @80d9590) | yes |
| Loudness | pyloudnorm 0.2.0 (BS.1770 integrated LUFS) | yes |

Install gotchas found on the way (all handled in `tools/stem-tools`):

- RoFormer `.ckpt` files need **torch once** to convert to MLX safetensors.
  The conversion is deterministic (same sha256 on two runs), so the fetch
  script converts at install time and the lock pins the output.
- htdemucs through mlx-audio-separator or demucs-mlx needs the `[convert]`
  extra (demucs + torch); demucs-mlx 1.6.1 instead downloads pre-converted
  weights from Hugging Face (`ssmall256/demucs-mlx`).
- all-in-one-mlx pins `demucs-mlx<1.5` and `mlx<0.33`; it coexists with
  mlx-audio-separator 0.1.20 (`mlx>=0.32.3,<0.33`) at mlx 0.32.5.
- basic-pitch 0.4.0 on Python > 3.11 pulls `tensorflow-macos`; on 3.11 it
  uses Core ML only. Its `resampy` dependency imports `pkg_resources`, which
  setuptools >= 81 removed: pin `setuptools<81`. Its Core ML path prints
  debug lines to stdout, so the tool moves fd 1 to stderr.
- mlx-audio-separator scales any stem peaking above `normalization_threshold`
  (max 1.0) down to it, per stem. eseq-stems separates the mix at -12 dB and
  scales the stems back up so stems keep their level relative to the mix.
- S-KEY upstream loads audio with torchaudio, which now requires torchcodec;
  the vendored copy loads with soundfile/soxr and inlines `AmplitudeToDB`, so
  no torchaudio is needed. It fails on very short audio (< ~1 s); the tool
  then falls back to the heuristic.

## 2. Separation

Wall time includes model load (safetensors already converted). Footprint is
macOS peak memory footprint (unified memory, includes GPU buffers).

| Song (length) | BS-RoFormer ep317 | Mel-RoFormer Kim | BS-RoFormer SW (6-stem) | SW on ep317 instrumental | htdemucs_ft (demucs-mlx) |
| --- | --- | --- | --- | --- | --- |
| Dido, Life for Rent (3:49) | 116 s | 82 s | 79 s | – | 34 s |
| BJ the Chicago Kid, Spend the Night (2:51) | 91 s | 106 s | 95 s | 49 s | 25 s |
| Skrillex & Diplo, Where Are Ü Now (4:01) | 136 s | 76 s | 88 s | – | 34 s |
| Ghost, Express (2:27) | 81 s | 42 s | 42 s | 43 s | 24 s |
| Peak footprint | ~4.8 GB | ~5.1 GB | ~7.3 GB | ~7.0 GB | 11–15 GB |

Roughly: each RoFormer pass is 1.5–3× faster than real time on an M1 Max;
htdemucs_ft is ~7× real time (the "114× on M4 Max" self-report is for a
newer chip and the non-ft model).

**Quality proxy.** The old Spores exports in `~/Downloads` include AudioShake
stems (`[vocals]`, `[rhythm]`, `[synths]`) next to the full mix; after a
264-sample alignment they sum back to the mix at 17–21 dB SI-SDR, so they are
usable as a reference ("agreement with the commercial separator production
used"). SI-SDR in dB against those (higher is better; `rhythm` = drums+bass,
`synths` = other+guitar+piano). Songs whose AudioShake vocal stem is
near-silent are left out of the vocal column.

| Song | Stem | ep317 | Kim | SW | SW on ep317 inst. | htdemucs_ft |
| --- | --- | --- | --- | --- | --- | --- |
| send me (freddie) | vocals | **11.55** | 10.51 | 10.71 | – | 10.04 |
| BJ the Chicago Kid | vocals | 2.84 | 2.52 | 2.59 | – | 3.23 |
| BJ the Chicago Kid | rhythm | – | – | **14.25** | 13.40 | 11.40 |
| send me (freddie) | rhythm | – | – | 14.83 | **14.92** | 11.74 |
| Ghost, Express | rhythm | – | – | 18.51 | **18.72** | 14.41 |
| BJ the Chicago Kid | synths | – | – | -3.02 | **-1.77** | -1.20 |
| send me (freddie) | synths | – | – | 0.69 | 0.97 | **1.41** |
| Ghost, Express | synths | – | – | -6.65 | **-5.66** | -6.20 |

Reading: BS-RoFormer ep317 is the best vocal model where the reference has a
real vocal (also the highest published vocal SDR of the three, 12.97 on
MVSEP multisong). BS-RoFormer SW beats htdemucs_ft on drums+bass by 3–4 dB.
Running SW on the ep317 instrumental instead of the mix improves `synths`
(where vocal bleed lands) by 0.3–1.3 dB at no cost to rhythm. The `synths`
reference itself is odd (low scores for every model), so treat that row as
relative only.

## 3. Structure, transcription, loudness

- **allin1-mlx** consumed our stems directly (`stems_dir`, 4 stems named
  `vocals/drums/bass/other.wav`), skipping its own Demucs. Output: BPM,
  beats, downbeats, `beat_positions`, labelled segments (intro/verse/chorus/
  bridge/inst/solo/outro/start/end). 8 segments on BJ the Chicago Kid, BPM 109
  (the old Spores file name says 111). Time: see §5.
- **basic-pitch** (Core ML): ~23 s per song for three stems (30 songs,
  average), a few hundred to several thousand notes per song.
- **pyloudnorm** integrated LUFS per segment per stem: ~1–7 s per song.
  Segments shorter than 0.4 s, and silence, report -70.0 (the BS.1770
  absolute gate) instead of -inf.

## 4. Key

The heuristic is ported exactly (`tools/stem-tools/src/eseq_stems/keyheur.py`):
pitch-class counts over all transcribed notes of other+vocals+bass in onset
order; per occurring root, score major and natural minor as the sum over the
8-note scale list (root counted twice); strict `>` keeps the first root on a
tie; major only if strictly greater than minor.

A/B against the keys in old Spores export file names (30 songs that have
AudioShake stems; basic-pitch run on those stems):

| Method | exact | relative maj/min | a fifth off | other |
| --- | --- | --- | --- | --- |
| heuristic, exact port | 5 | 3 | 9 | 13 |
| + amplitude > 0.4 | 6 | 2 | 6 | 16 |
| + note length > 0.2 s | 6 | 1 | 10 | 13 |
| + duration-weighted | 5 | 2 | 8 | 15 |
| + MIDI < 72 only | 6 | 3 | 6 | 15 |
| S-KEY on the mix (9 of them) | 2 | 2 | 2 | 3 |

This is **not** a ground-truth test: the file-name keys were computed on
session-retuned exports (the same track, Struction "Flip", appears as both
"106.1 F Minor" and "147.5 E Minor"), and by Jointist rather than
basic-pitch. No filter variant is clearly better, so the tool ships the exact
port. On the 9 songs with both, the heuristic and S-KEY share a scale set on
3 and are a fifth apart on 4 more: the residual disagreement is mostly
fifth/relative ambiguity, which the correction path (§3.5, user attribute
layer) covers. Both answers are recorded in `analysis.json` (`key.heuristic`,
`key.skey`, `key.agree`), and S-KEY decides when the stems yield fewer than
150 notes (drum-only beats). A proper A/B needs songs with known keys; no
export of the old Jointist table was found locally.

## 5. Chosen recipe and end-to-end run

**Update 2026-12-29:** the default is now `fission-small` (Stem Fission
v1-Small, fp16 through MPS, run on the mix), preferred by ear over `hq` on two
full Tim Maia songs. It separates a 3:38 song in 122 s (`hq`: 101 s) and a 4:16
song in 188 s (`hq`: 130 s). v1-Large is not offered: one 8 s chunk took 26 GiB.
`hq` stays selectable in the import dialog. The SI-SDR table in §2 scores
against stems and mixes from old Spores exports, so it is not ground truth.

Recipe `hq` (the default until then):

1. decode (mlx-audio-io: wav/flac/mp3/m4a/aiff) to 44.1 kHz stereo float;
2. BS-RoFormer viperx ep317 on the mix (at -12 dB) → `vocals` + instrumental;
3. BS-RoFormer SW on the instrumental → `drums`, `bass`, `other` (+ its
   guitar, piano and residual vocals folded into `other`); the four stems sum
   back to the mix at ~29 dB SNR;
4. allin1-mlx on those stems; 5. LUFS; 6. basic-pitch on other/vocals/bass;
7. heuristic key (S-KEY fallback); 8. write 24-bit FLAC stems,
   `analysis.json`, `notes.json`.

`htdemucs_ft` (demucs-mlx) is the obvious "fast" recipe (~5× faster
separation, 3–4 dB worse drums+bass) but is not wired up yet: it needs the
demucs-mlx weights pinned in the lock (follow-up bead).

End-to-end, `eseq-stems` on BJ the Chicago Kid (2:51, WAV), contended:
540 s total (separate 374, structure 82, loudness 7, transcribe 65, key 7,
write 5), peak footprint 13.8 GB. Uncontended runs (nothing else on the GPU):

| Song | Input | Length | Total | separate | structure | transcribe | other stages | Result |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| Where Are Ü Now | MP3 | 4:01 | 253 s | 202 s | 20 s | 20 s | 11 s | 140 BPM, 16 segments, key G (heuristic and S-KEY agree) |
| blurry vision (ninetyniiine) | WAV | 1:17 | 79 s | 63 s | 6 s | 6 s | 4 s | 122 BPM, 4 segments, key B (S-KEY: E) |

So about real time end to end, ~80 % of it the two RoFormer passes. Peak
footprint 15.8 GB (6.9 GB resident): fine on 32 GB, tight on a 16 GB Mac
with the app open. The second run used a cleared environment
(`env -i PATH HOME TMPDIR`), as the job host will.

Disk: models 1.36 GB (two RoFormer safetensors + 8 allin1 folds + S-KEY;
checkpoints are kept as zero-byte placeholders after conversion), environment
~1.4 GB with its Python (torch is the bulk: conversion + S-KEY). Per song, 24-bit FLAC
stems ≈ 80 MB for 3 minutes.

## 6. Licences

| Component | Code | Weights | Notes |
| --- | --- | --- | --- |
| mlx-audio-separator | MIT | – | fork of python-audio-separator (MIT) |
| BS-RoFormer viperx ep317 | MIT (ZFTurbo MSST) | **no stated licence** | community checkpoint (viperx), distributed via UVR model repo |
| BS-RoFormer SW | MIT | **no stated licence** | community checkpoint, distributed via python-audio-separator releases |
| Mel-RoFormer Kim (not chosen) | MIT | **no stated licence** | KimberleyJensen |
| demucs / htdemucs_ft | MIT | MIT | Meta; demucs-mlx port MIT |
| all-in-one / all-in-one-mlx | MIT | MIT repo (weights trained on Harmonix Set) | natten-mlx MIT |
| basic-pitch | Apache-2.0 | Apache-2.0 | Spotify |
| S-KEY | MIT | MIT (checkpoint in repo) | Deezer; vendored with LICENSE |
| pyloudnorm | MIT | – | |

Fine for personal use. Before shipping beyond that, the two RoFormer
checkpoints are the open question: they carry no licence of their own
(code is MIT, weights are community-trained, training data undisclosed).
The licence-clean fallback is htdemucs_ft (MIT code and weights). keysh stays
excluded (non-commercial weights).

## 7. Integration contract

**Install** (once per checkout; idempotent; needs `uv`, `curl`, network):

```bash
./scripts/fetch_stem_tools.sh        # prints the launcher path on its last line
# -> <repo>/crates/sequencer/tools/stem-tools/bin/eseq-stems
```

`ESEQ_STEM_TOOLS_ROOT=/abs/dir` moves the whole install (venv, python,
models, `bin/`); release builds should point it under Application Support.
Everything is pinned in `content/stem-tools.lock` (uv.lock sha256, each
weight's URL/size/sha256, each conversion's sha256).

**Invoke**: exec `<root>/bin/eseq-stems` with argv `--eseq-tool-protocol 1`
(optional; any other argv is rejected), no shell. The launcher sets the model
dir and offline flags itself, so a cleared environment with `PATH`, `HOME`,
`TMPDIR` works. Scratch goes to `$TMPDIR/eseq-stems-*` and is removed
(`ESEQ_STEMS_KEEP_WORK=1` keeps it). Runtime never touches the network.

**stdin**: one JSON object, then EOF:

```json
{"input": "/abs/song.mp3", "out_dir": "/abs/out", "recipe": "hq"}
```

`recipe` is optional (default `hq`). Both paths must be absolute.

**stdout**: NDJSON only. Progress lines (many; `fraction` is overall 0..1,
monotone per stage; stages `decode`, `separate`, `structure`, `loudness`,
`transcribe`, `key`, `write`):

```json
{"event":"progress","stage":"separate","stage_fraction":0.475,"fraction":0.305,"detail":"BS-Roformer-SW.ckpt","progress":{"stage":"separate","stage_fraction":0.475,"fraction":0.305,"detail":"BS-Roformer-SW.ckpt"}}
```

then exactly one terminal line, exit 0:

```json
{"event":"done","result":{"analysis":"/abs/out/analysis.json","notes":"/abs/out/notes.json","stems":{"vocals":"/abs/out/vocals.flac","drums":"/abs/out/drums.flac","bass":"/abs/out/bass.flac","other":"/abs/out/other.flac"},"recipe":"sep=mlx-audio-separator@0.1.20:bsrofo-viperx1297+bsrofo-sw;struct=allin1-mlx@1.0.14;notes=basic-pitch@0.4.0;key=keyheur@1+skey@80d9590","stem_recipe":"mlx-audio-separator@0.1.20:bsrofo-viperx1297+bsrofo-sw","bpm":109.0,"key":"Em","segments":8,"stem_gain":1.0,"timings_s":{"decode":0.3,"separate":374.4,"structure":82.0,"loudness":7.0,"transcribe":64.8,"key":7.2,"write":4.6,"total":540.3}}}
```

or, exit 1:

```json
{"event":"error","message":"FileNotFoundError: input /abs/x.wav does not exist","error":"FileNotFoundError: input /abs/x.wav does not exist"}
```

Each line carries both shapes: `event`-keyed fields, and the
package-native-tools §5.2 keys (`progress`, `result` via `done`, `error`).
stderr is library logging and tracebacks (keep the tail for error reports).

**Outputs in `out_dir`** (written atomically via `*.partial` + rename):

- `vocals.flac`, `drums.flac`, `bass.flac`, `other.flac`: 44.1 kHz stereo,
  24-bit FLAC, sample-aligned with the decoded mix (same frame count).
- `notes.json`: `{"schema":1,"tool":"basic-pitch@0.4.0","columns":["start_s","end_s","midi_pitch","amplitude"],"stems":{"other":[[...]],"vocals":[...],"bass":[...]}}`.
- `analysis.json`: §3.4 shape. The Rust side fills `song` (mix hash),
  `stems` (role → stem sample hash, from `stem_files`) and `notes_ref` (hash
  of notes.json), then writes it to `analysis/<song-hash>/<recipe>.json`.
  Extra fields beyond §3.4: `stem_recipe` (use this, not `recipe`, as the
  `sample_derivations.recipe` of the stems: re-running only structure/key
  must not create a new stem set), `stem_files`, `notes_file`, `stem_gain`
  (one linear factor applied to all four stems when any would exceed full
  scale, so they stay summable without clipping; stems ≈ mix × `stem_gain`;
  1.0 almost always, 0.996 on a loud master), and inside
  `key`: `source`, `heuristic`, `skey {value, probs}`, `agree`,
  `note_count`, `pitch_class_counts`.

Example (`BJ the Chicago Kid`, arrays truncated):

```jsonc
{
 "schema": 1,
 "song": null,
 "recipe": "sep=mlx-audio-separator@0.1.20:bsrofo-viperx1297+bsrofo-sw;struct=allin1-mlx@1.0.14;notes=basic-pitch@0.4.0;key=keyheur@1+skey@80d9590",
 "stem_recipe": "mlx-audio-separator@0.1.20:bsrofo-viperx1297+bsrofo-sw",
 "stems": null,
 "stem_files": {"vocals": "vocals.flac", "drums": "drums.flac", "bass": "bass.flac", "other": "other.flac"},
 "stem_gain": 1.0,
 "sample_rate": 44100,
 "duration_frames": 7527119,
 "bpm": 109.0,
 "beats": [0.01, 0.53, 1.08, 1.6, …],
 "downbeats": [0.01, 2.15, 4.32, 6.48, …],
 "beat_positions": [1, 2, 3, 4, 1, …],
 "segments": [{"start": 0.0, "end": 12.96, "label": "chorus"}, {"start": 12.96, "end": 41.07, "label": "chorus"}, {"start": 41.07, "end": 67.04, "label": "verse"}, …],
 "loudness": {"vocals": [-18.1, -17.4, …], "drums": [-12.1, …], "bass": [-13.5, …], "other": [-19.0, …], "mix": [-8.8, …]},
 "key": {"value": "Em", "source": "keyheur@1",
         "scores": {"C": 1313, "Cm": 525, …, "Em": 1600, "G": 1416, …},
         "note_count": 1313, "pitch_class_counts": {"C": 116, "C#": 13, …},
         "heuristic": "Em", "skey": {"value": "Em", "probs": {"A": 0.007, …, "Em": …}}, "agree": true},
 "notes_ref": null,
 "notes_file": "notes.json"
}
```

Key spelling is sharps only, `"C#m"` / `"F#"`. `loudness[role][i]` is LUFS of
`segments[i]`; `-70.0` means silent or shorter than 0.4 s. `key.value` can be
`null` if neither method produced one.
