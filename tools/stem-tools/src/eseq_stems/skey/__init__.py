"""S-KEY key estimation (Kong et al., ICASSP 2025), vendored from deezer/skey.

Upstream: https://github.com/deezer/skey @ 80d9590e150b836a341dfc6dbf05aa20bc81d10b
(MIT, see LICENSE). `chromanet.py` and `convnext.py` are verbatim except for a
relative import. The harmonic VQT below is upstream `hcqt.py` with
`torchaudio.transforms.AmplitudeToDB(top_db=80)` inlined, so the environment
does not need a torchaudio build matched to torch. Audio loading is ours
(numpy in, no torchaudio/torchcodec). The checkpoint `skey.pt` is fetched by
scripts/fetch_stem_tools.sh and pinned in content/stem-tools.lock.
"""

from __future__ import annotations

import math
from pathlib import Path

import numpy as np

# Index -> key, exactly upstream's key_map (key_detection.py). Note the minor
# half is not in circle-of-fifths order relative to the major half; it is what
# the checkpoint was trained with.
KEY_MAP = [
    "A Major", "Bb Major", "B Major", "C Major", "C# Major", "D Major",
    "D# Major", "E Major", "F Major", "F# Major", "G Major", "G# Major",
    "B minor", "C minor", "C# minor", "D minor", "D# minor", "E minor",
    "F minor", "F# minor", "G minor", "G# minor", "A minor", "Bb minor",
]

_FLAT_TO_SHARP = {"Bb": "A#", "Db": "C#", "Eb": "D#", "Gb": "F#", "Ab": "G#"}


def short_name(name: str) -> str:
    """'Bb minor' -> 'A#m', 'C Major' -> 'C' (the analysis document's spelling)."""
    root, quality = name.split(" ")
    root = _FLAT_TO_SHARP.get(root, root)
    return root + ("m" if quality.lower() == "minor" else "")


def _build(device):
    import nnAudio.features.vqt
    import torch

    from .chromanet import ChromaNet

    class VQT(nnAudio.features.vqt.VQT):
        def __init__(self, *, harmonics, fmin, n_bins, bins_per_octave=12, **kwargs):
            self.harmonics = harmonics
            self.bin_shifts = [round(bins_per_octave * math.log2(h)) for h in harmonics]
            self.n_bins_per_slice = n_bins
            low_octave_shift = min([0] + self.bin_shifts) / bins_per_octave
            fmin = fmin * (2**low_octave_shift)
            n_bins = n_bins + max([0] + self.bin_shifts) - min([0] + self.bin_shifts)
            super().__init__(fmin=fmin, n_bins=n_bins, bins_per_octave=bins_per_octave, **kwargs)

        def forward(self, x, output_format="Magnitude", normalization_type="librosa"):
            vqt = super().forward(x, output_format, normalization_type)
            lo = min([0] + self.bin_shifts)
            hvqt = torch.stack(
                [vqt[:, s - lo : s - lo + self.n_bins_per_slice, ...] for s in self.bin_shifts], dim=1
            )
            # torchaudio AmplitudeToDB(stype="power", top_db=80): 10*log10(clamp(x, 1e-10)),
            # floored at (max over the last three dims) - 80, per batch item.
            db = 10.0 * torch.log10(torch.clamp(hvqt, min=1e-10))
            shape = db.size()
            db = db.reshape(-1, shape[-3], shape[-2], shape[-1])
            db = torch.max(db, (db.amax(dim=(-3, -2, -1)) - 80.0).view(-1, 1, 1, 1))
            return (1.0 / 80.0) * db.reshape(shape) + 1.0

    hcqt = VQT(harmonics=[1], fmin=27.5, n_bins=99).to(device)
    chromanet = ChromaNet(
        n_bins=84,
        n_harmonics=1,
        out_channels=[2, 3, 40, 40, 30, 10, 3],
        kernels=[7, 7, 7, 7, 7, 5, 5],
        temperature=1,
    ).to(device)
    return hcqt, chromanet


def detect(mono: np.ndarray, sample_rate: int, checkpoint: Path) -> dict:
    """Return {"value": "Am", "label": "A minor", "probs": {"Am": p, ...}} for a mono float signal."""
    import torch

    from ..audio import resample

    ckpt = torch.load(str(checkpoint), map_location="cpu", weights_only=False)
    sr = int(ckpt["audio"]["sr"])
    device = torch.device("cpu")
    hcqt, chromanet = _build(device)
    hcqt.load_state_dict({k.replace("hcqt.", ""): v for k, v in ckpt["stone"].items() if "hcqt" in k})
    chromanet.load_state_dict(
        {k.replace("chromanet.", ""): v for k, v in ckpt["stone"].items() if "chromanet" in k}
    )
    hcqt.eval()
    chromanet.eval()

    x = resample(mono.astype(np.float32), sample_rate, sr)
    peak = float(np.max(np.abs(x))) if x.size else 0.0
    if peak > 0:
        x = x / peak
    w = torch.from_numpy(np.ascontiguousarray(x)).reshape(1, 1, -1)
    with torch.no_grad():
        spec = hcqt(w)
        cropped = torch.stack([s[:, 0:84, :] for s in spec])  # CropCQT(84) at transpose 0
        # ChromaNet ends in a softmax; upstream takes argmax of the batch mean.
        probs = torch.mean(chromanet(cropped), dim=0).cpu().numpy()
    best = int(np.argmax(probs))
    return {
        "value": short_name(KEY_MAP[best]),
        "label": KEY_MAP[best],
        "probs": {short_name(KEY_MAP[i]): round(float(p), 4) for i, p in enumerate(probs)},
    }
