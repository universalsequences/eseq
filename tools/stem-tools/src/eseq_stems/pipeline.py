"""separate -> structure -> loudness -> transcribe -> key -> write (spores-spec §4.1)."""

from __future__ import annotations

import json
import os
import re
import shutil
import tempfile
import time
from dataclasses import dataclass
from importlib import metadata
from pathlib import Path

import numpy as np

from . import audio, keyheur
from .progress import TqdmHook, progress

ROLES = ("vocals", "drums", "bass", "other")
# Headroom the mix is separated at (and the stems scaled back by), so no stem
# hits the separator's peak normalisation: a stem can peak above its mix.
SEPARATION_HEADROOM = 0.25
# Stems basic-pitch transcribes; drums carry no pitch information for key.
TRANSCRIBE_ROLES = ("other", "vocals", "bass")
# Below this many transcribed notes the heuristic is not trusted and S-KEY decides.
MIN_HEURISTIC_NOTES = 150
SKEY_REV = "80d9590"
LUFS_FLOOR = -70.0  # EBU R128 absolute gate; reported for silent/too-short spans


@dataclass(frozen=True)
class Recipe:
    name: str
    tag: str  # short checkpoint tag used in the recipe string
    vocal_model: str = ""  # 2-stem vocal model run on the mix
    split_model: str = ""  # multi-stem model run on the vocal model's instrumental
    fission_model: str = ""  # Stem Fission model run on the mix, instead of the two above


RECIPES = {
    # The default until 2026-12-29. See docs/spores-tool-benchmark.md for the
    # comparison that picked these models.
    "hq": Recipe(
        name="hq",
        vocal_model="model_bs_roformer_ep_317_sdr_12.9755.ckpt",
        split_model="BS-Roformer-SW.ckpt",
        tag="bsrofo-viperx1297+bsrofo-sw",
    ),
    # Default: preferred by ear over `hq` on full songs (2026-12-29).
    # Stem Fission's on-device model, at its default quality. v1-Large is not
    # offered: one 8 s chunk takes 26 GiB of GPU memory through MPS.
    "fission-small": Recipe(name="fission-small", tag="v1-Small-medium-fp16", fission_model="v1-Small"),
}
DEFAULT_RECIPE = "fission-small"


def _version(dist: str) -> str:
    try:
        return metadata.version(dist)
    except metadata.PackageNotFoundError:
        return "unknown"


def stem_recipe(recipe: Recipe) -> str:
    if recipe.fission_model:
        return f"stem-fission@{_version('stem-fission')}:{recipe.tag}"
    return f"mlx-audio-separator@{_version('mlx-audio-separator')}:{recipe.tag}"


def full_recipe(recipe: Recipe) -> str:
    return (
        f"sep={stem_recipe(recipe)};"
        f"struct=allin1-mlx@{_version('all-in-one-mlx')};"
        f"notes=basic-pitch@{_version('basic-pitch')};"
        f"key={keyheur.RECIPE}+skey@{SKEY_REV}"
    )


def models_dir() -> Path:
    raw = os.environ.get("ESEQ_STEM_MODELS")
    if not raw:
        raise RuntimeError("ESEQ_STEM_MODELS is not set; run eseq-stems through the launcher installed by scripts/fetch_stem_tools.sh")
    path = Path(raw)
    if not path.is_dir():
        raise RuntimeError(f"model directory {path} does not exist; run scripts/fetch_stem_tools.sh")
    return path


# ---------------------------------------------------------------- separate


def _run_separator(model: str, input_wav: Path, out_dir: Path, on_fraction) -> dict[str, Path]:
    import logging

    from mlx_audio_separator import Separator
    from mlx_audio_separator.separator.architectures import mdxc_separator

    out_dir.mkdir(parents=True, exist_ok=True)
    sep = Separator(
        log_level=logging.WARNING,
        model_file_dir=str(models_dir() / "separator"),
        output_dir=str(out_dir),
        output_format="WAV",
        # The separator scales any stem peaking above this down to it. `separate`
        # feeds it the mix at -12 dB, so this never fires and stems keep their
        # level relative to the mix.
        normalization_threshold=1.0,
        amplification_threshold=0.0,
        sample_rate=audio.SAMPLE_RATE,
    )
    sep.load_model(model_filename=model)
    with TqdmHook(on_fraction, modules=(mdxc_separator,)):
        files = sep.separate(str(input_wav))
    failed = list(sep.failed_files)
    del sep
    _release()
    if failed:
        raise RuntimeError(f"separation with {model} failed: {failed[0][1]}")
    out: dict[str, Path] = {}
    for f in files:
        p = Path(f)
        if not p.is_absolute():
            p = out_dir / p
        # "<input stem>_(Role)_<model>.wav": the role is the last parenthesised part.
        roles = re.findall(r"\(([^()]*)\)", p.name.lower())
        if roles:
            out[roles[-1]] = p
    return out


def _release() -> None:
    """Collect dropped model objects and empty MLX's buffer cache (peak memory)."""
    import gc

    import mlx.core as mx

    gc.collect()
    mx.clear_cache()


def separate(recipe: Recipe, mix: np.ndarray, work: Path) -> dict[str, np.ndarray]:
    if recipe.fission_model:
        return _separate_fission(recipe, mix)
    return _separate_roformer(recipe, mix, work)


def _separate_fission(recipe: Recipe, mix: np.ndarray) -> dict[str, np.ndarray]:
    """All four stems from one Stem Fission model run on the mix."""
    import torch
    from stem_fission.models import MODELS
    from stem_fission.pipeline import CHUNK_LENGTH, StemSeparator

    model = recipe.fission_model
    weights = models_dir() / "stem-fission"
    # The package downloads weights it does not find; nothing may download here.
    for name in (MODELS[model].encoder_weights, *MODELS[model].separator_weights.values()):
        if not (weights / name).is_file():
            raise RuntimeError(f"{name} is not installed; run scripts/fetch_stem_tools.sh")
    progress("separate", 0.0, model)
    device = "mps" if torch.backends.mps.is_available() else "cpu"
    dtype = torch.float16 if device == "mps" else torch.float32
    separator = StemSeparator.from_pretrained(model, device=device, dtype=dtype, weights_dir=weights)

    separate_chunk = separator._separate_chunk
    chunks = max(1, mix.shape[0] * separator.overlap // CHUNK_LENGTH + 1)
    finished = 0

    def counted(chunk):
        nonlocal finished
        out = separate_chunk(chunk)
        finished += 1
        progress("separate", min(1.0, finished / chunks), model)
        return out

    separator._separate_chunk = counted
    waveform = torch.from_numpy(np.ascontiguousarray(mix.T, dtype=np.float32))
    stems = {role: x.numpy().T.copy() for role, x in separator.separate(waveform, audio.SAMPLE_RATE).items()}
    if not all(np.isfinite(x).all() for x in stems.values()):
        raise RuntimeError(f"{model} produced non-finite audio")
    del separator, separate_chunk, counted
    _release()
    if device == "mps":
        torch.mps.empty_cache()  # the structure stage needs the memory next
    progress("separate", 1.0)
    return stems


def _separate_roformer(recipe: Recipe, mix: np.ndarray, work: Path) -> dict[str, np.ndarray]:
    """Vocals from the vocal model; drums/bass/other from the split model run on its instrumental.

    Running the multi-stem model on the instrumental (not the mix) keeps the
    vocal model's cleaner vocal out of `other`, and the four stems still sum
    to the mix up to the models' residuals. Anything the split model still
    calls vocals/guitar/piano on the instrumental is folded into `other`.
    """
    mix_wav = work / "mix_headroom.wav"
    audio.write_float_wav(mix_wav, mix * SEPARATION_HEADROOM)
    progress("separate", 0.0, recipe.vocal_model)
    first = _run_separator(
        recipe.vocal_model, mix_wav, work / "sep_vocal", lambda f: progress("separate", 0.45 * f, recipe.vocal_model)
    )
    vocals_path = first.get("vocals")
    inst_path = first.get("instrumental") or first.get("other")
    if vocals_path is None or inst_path is None:
        raise RuntimeError(f"{recipe.vocal_model} produced {sorted(first)}, expected vocals + instrumental")
    progress("separate", 0.45, recipe.split_model)
    second = _run_separator(
        recipe.split_model,
        inst_path,
        work / "sep_split",
        lambda f: progress("separate", 0.45 + 0.55 * f, recipe.split_model),
    )
    for role in ("drums", "bass", "other"):
        if role not in second:
            raise RuntimeError(f"{recipe.split_model} produced {sorted(second)}, missing {role}")

    frames = mix.shape[0]
    gain = 1.0 / SEPARATION_HEADROOM

    def load(path: Path) -> np.ndarray:
        return audio.fit_length(audio.read(path)[0], frames) * gain

    stems = {"vocals": load(vocals_path)}
    for role in ("drums", "bass", "other"):
        stems[role] = load(second[role])
    for extra in ("vocals", "guitar", "piano"):
        if extra in second:
            stems["other"] = stems["other"] + load(second[extra])
    progress("separate", 1.0)
    return stems


# ---------------------------------------------------------------- structure


def structure(mix_wav: Path, stems_dir: Path, work: Path):
    from allin1_mlx import analyze

    progress("structure", 0.0)
    with TqdmHook(lambda f: progress("structure", f)):
        result = analyze(
            paths=[mix_wav],
            out_dir=work / "struct",
            stems_dir=stems_dir,
            demix_dir=work / "demix",
            spec_dir=work / "spec",
            mlx_weights_dir=models_dir() / "allin1",
            multiprocess=False,
            keep_byproducts=False,
        )
    if isinstance(result, list):
        result = result[0]
    _release()
    progress("structure", 1.0)
    return result


# ---------------------------------------------------------------- loudness


def loudness(segments, signals: dict[str, np.ndarray]) -> dict[str, list[float]]:
    import pyloudnorm

    meter = pyloudnorm.Meter(audio.SAMPLE_RATE)
    out: dict[str, list[float]] = {}
    for i, (role, x) in enumerate(signals.items()):
        values = []
        for seg in segments:
            a = int(round(seg["start"] * audio.SAMPLE_RATE))
            b = int(round(seg["end"] * audio.SAMPLE_RATE))
            chunk = x[max(a, 0) : max(b, 0)]
            v = LUFS_FLOOR
            if len(chunk) >= int(0.4 * audio.SAMPLE_RATE):
                lufs = meter.integrated_loudness(chunk)
                if np.isfinite(lufs):
                    v = max(LUFS_FLOOR, float(lufs))
            values.append(round(v, 1))
        out[role] = values
        progress("loudness", (i + 1) / len(signals))
    return out


# ---------------------------------------------------------------- transcribe


def transcribe(stem_wavs: dict[str, Path]) -> dict[str, list[list[float]]]:
    from basic_pitch import ICASSP_2022_MODEL_PATH
    from basic_pitch.inference import Model, predict

    model = Model(ICASSP_2022_MODEL_PATH)
    out: dict[str, list[list[float]]] = {}
    for i, role in enumerate(TRANSCRIBE_ROLES):
        progress("transcribe", i / len(TRANSCRIBE_ROLES), role)
        _, _, events = predict(str(stem_wavs[role]), model)
        rows = sorted(
            ([round(float(s), 4), round(float(e), 4), int(p), round(float(a), 3)] for s, e, p, a, _ in events),
            key=lambda r: (r[0], r[2]),
        )
        out[role] = rows
    progress("transcribe", 1.0)
    return out


# ---------------------------------------------------------------- key


def key(notes: dict[str, list[list[float]]], mix: np.ndarray) -> dict:
    from . import skey

    progress("key", 0.0)
    merged = sorted((r for role in TRANSCRIBE_ROLES for r in notes[role]), key=lambda r: (r[0], r[2]))
    counts = keyheur.pitch_class_counts(r[2] for r in merged)
    heur = keyheur.determine_key(counts)
    heur_value = keyheur.key_name(*heur) if heur else None

    progress("key", 0.3, "skey")
    try:
        sk = skey.detect(mix.mean(axis=1), audio.SAMPLE_RATE, models_dir() / "skey" / "skey.pt")
    except Exception as exc:  # e.g. audio shorter than S-KEY's receptive field
        sk = {"value": None, "probs": {}, "error": f"{type(exc).__name__}: {exc}"}

    use_heur = heur_value is not None and (len(merged) >= MIN_HEURISTIC_NOTES or sk["value"] is None)
    progress("key", 1.0)
    sk.pop("label", None)
    return {
        "value": heur_value if use_heur else sk["value"],
        "source": keyheur.RECIPE if use_heur else f"skey@{SKEY_REV}",
        # §3.4: heuristic scores per key (sum of scale-list counts, root counted twice).
        "scores": keyheur.all_scores(counts),
        "note_count": len(merged),
        "pitch_class_counts": {n: counts.get(n, 0) for n in keyheur.NOTES},
        "heuristic": heur_value,
        "skey": sk,
        "agree": heur_value == sk["value"],
    }


# ---------------------------------------------------------------- run


def run(request: dict) -> dict:
    t0 = time.monotonic()
    src = Path(request["input"])
    out_dir = Path(request["out_dir"])
    recipe_name = request.get("recipe") or DEFAULT_RECIPE
    if recipe_name not in RECIPES:
        raise ValueError(f"unknown recipe {recipe_name!r}; known: {sorted(RECIPES)}")
    recipe = RECIPES[recipe_name]
    if not src.is_absolute() or not out_dir.is_absolute():
        raise ValueError("input and out_dir must be absolute paths")
    if not src.is_file():
        raise FileNotFoundError(f"input {src} does not exist")
    out_dir.mkdir(parents=True, exist_ok=True)

    work = Path(tempfile.mkdtemp(prefix="eseq-stems-", dir=os.environ.get("TMPDIR")))
    timings: dict[str, float] = {}

    def lap(name: str, since: float) -> float:
        now = time.monotonic()
        timings[name] = round(now - since, 1)
        return now

    try:
        t = time.monotonic()
        progress("decode", 0.0)
        mix = audio.decode(src)
        mix_wav = work / "mix.wav"
        audio.write_float_wav(mix_wav, mix)
        progress("decode", 1.0)
        t = lap("decode", t)

        stems = separate(recipe, mix, work)
        stems_dir = work / "stems"
        stems_dir.mkdir()
        stem_wavs = {}
        for role in ROLES:
            stem_wavs[role] = stems_dir / f"{role}.wav"
            audio.write_float_wav(stem_wavs[role], stems[role])
        t = lap("separate", t)

        st = structure(mix_wav, stems_dir, work)
        segments = [{"start": round(float(s.start), 3), "end": round(float(s.end), 3), "label": s.label} for s in st.segments]
        t = lap("structure", t)

        progress("loudness", 0.0)
        lufs = loudness(segments, {**stems, "mix": mix})
        t = lap("loudness", t)

        notes = transcribe(stem_wavs)
        t = lap("transcribe", t)

        k = key(notes, mix)
        t = lap("key", t)

        progress("write", 0.0)
        # A stem of a loud master can peak above full scale (the mix itself
        # clips, its parts need not). Rather than clip them, scale all four
        # stems by one factor so they stay summable; `stem_gain` records it.
        peak = max(float(np.max(np.abs(stems[r]))) for r in ROLES)
        stem_gain = 1.0 if peak <= 1.0 else 1.0 / peak
        stem_files = {}
        for role in ROLES:
            name = f"{role}.flac"
            audio.write_flac24(out_dir / name, stems[role] * stem_gain)
            stem_files[role] = name
        notes_doc = {
            "schema": 1,
            "tool": f"basic-pitch@{_version('basic-pitch')}",
            "columns": ["start_s", "end_s", "midi_pitch", "amplitude"],
            "stems": notes,
        }
        _write_json(out_dir / "notes.json", notes_doc)

        recipe_str = full_recipe(recipe)
        doc = {
            "schema": 1,
            "song": None,
            "recipe": recipe_str,
            "stem_recipe": stem_recipe(recipe),
            "stems": None,
            "stem_files": stem_files,
            "stem_gain": round(stem_gain, 6),
            "sample_rate": audio.SAMPLE_RATE,
            "duration_frames": int(mix.shape[0]),
            "bpm": float(st.bpm) if st.bpm is not None else None,
            "beats": [round(float(b), 3) for b in st.beats],
            "downbeats": [round(float(b), 3) for b in st.downbeats],
            "beat_positions": [int(p) for p in st.beat_positions],
            "segments": segments,
            "loudness": lufs,
            "key": k,
            "notes_ref": None,
            "notes_file": "notes.json",
        }
        _write_json(out_dir / "analysis.json", doc)
        lap("write", t)
        progress("write", 1.0)

        return {
            "analysis": str(out_dir / "analysis.json"),
            "notes": str(out_dir / "notes.json"),
            "stems": {role: str(out_dir / name) for role, name in stem_files.items()},
            "recipe": recipe_str,
            "stem_recipe": stem_recipe(recipe),
            "bpm": doc["bpm"],
            "key": k["value"],
            "segments": len(segments),
            "stem_gain": round(stem_gain, 6),
            "timings_s": {**timings, "total": round(time.monotonic() - t0, 1)},
        }
    finally:
        if not os.environ.get("ESEQ_STEMS_KEEP_WORK"):
            shutil.rmtree(work, ignore_errors=True)


def _finite(obj, silence: float | None = None):
    """Replace NaN/inf (JSON can't carry them) with `silence`, recursively.

    Loudness lists use the documented -70.0 silence floor; every other
    non-finite number (e.g. an undetectable bpm on a short excerpt) becomes
    null, which the eseq reader already accepts."""
    if isinstance(obj, float):
        return obj if obj == obj and abs(obj) != float("inf") else silence
    if isinstance(obj, dict):
        return {k: _finite(v, -70.0 if k == "loudness" or silence == -70.0 else None)
                for k, v in obj.items()}
    if isinstance(obj, (list, tuple)):
        return [_finite(v, silence) for v in obj]
    return obj


def _write_json(path: Path, obj) -> None:
    tmp = path.with_name(path.name + ".partial")
    tmp.write_text(json.dumps(_finite(obj), indent=1, allow_nan=False))
    tmp.replace(path)
