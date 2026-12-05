"""NDJSON protocol output and tqdm-driven progress.

Libraries in this pipeline print to stdout (basic-pitch's Core ML path prints
debug lines), so `main` moves the real stdout to a private descriptor and
points fd 1 at stderr before anything is imported. Only `emit` writes the
protocol stream.
"""

from __future__ import annotations

import json
import os
import sys
import threading

_out = None
_lock = threading.Lock()

# Stage -> (start, end) share of the whole job, for the overall fraction.
STAGES = {
    "decode": (0.00, 0.02),
    "separate": (0.02, 0.62),
    "structure": (0.62, 0.80),
    "loudness": (0.80, 0.83),
    "transcribe": (0.83, 0.95),
    "key": (0.95, 0.98),
    "write": (0.98, 1.00),
}


def claim_stdout() -> None:
    """Keep the protocol stream on a private fd; send everything else on fd 1 to stderr."""
    global _out
    proto_fd = os.dup(1)
    os.dup2(2, 1)
    sys.stdout = sys.stderr
    _out = os.fdopen(proto_fd, "w", buffering=1)


def emit(obj: dict) -> None:
    line = json.dumps(obj, separators=(",", ":"), allow_nan=False)
    with _lock:
        (_out or sys.__stdout__).write(line + "\n")
        (_out or sys.__stdout__).flush()


def progress(stage: str, stage_fraction: float = 0.0, detail: str | None = None) -> None:
    lo, hi = STAGES[stage]
    f = max(0.0, min(1.0, stage_fraction))
    body = {"stage": stage, "stage_fraction": round(f, 3), "fraction": round(lo + (hi - lo) * f, 3)}
    if detail:
        body["detail"] = detail
    # Both spellings: `progress` per docs/package-native-tools-spec.md §5.2,
    # flat `event` fields for readers keyed on them.
    emit({"event": "progress", **body, "progress": body})


def done(result: dict) -> None:
    emit({"event": "done", "result": result})


def error(message: str) -> None:
    emit({"event": "error", "message": message, "error": message})


class TqdmHook:
    """Route tqdm bars created inside `with TqdmHook(cb):` to cb(fraction_of_current_bar)."""

    def __init__(self, callback, modules=()):
        self.callback = callback
        self.modules = modules
        self._saved = []

    def __enter__(self):
        import tqdm as tqdm_mod

        callback = self.callback
        base = tqdm_mod.tqdm

        class Reporting(base):  # type: ignore[misc, valid-type]
            def update(self, n=1):
                r = super().update(n)
                if self.total:
                    try:
                        callback(self.n / self.total)
                    except Exception:
                        pass
                return r

            def __iter__(self):
                # tqdm's own __iter__ advances `n` without calling update().
                total = self.total
                for i, item in enumerate(super().__iter__()):
                    if total:
                        try:
                            callback(i / total)
                        except Exception:
                            pass
                    yield item

        targets = [tqdm_mod] + list(self.modules)
        for mod in targets:
            if hasattr(mod, "tqdm"):
                self._saved.append((mod, mod.tqdm))
                mod.tqdm = Reporting
        return self

    def __exit__(self, *exc):
        for mod, orig in reversed(self._saved):
            mod.tqdm = orig
        self._saved.clear()
        return False
