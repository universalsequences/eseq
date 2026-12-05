"""Key from transcribed notes: a faithful port of Spores' `chord-key.py`.

`determine_key` in ~/code/spores/chords/chord-key.py (spores-spec §1.8):

- count transcribed notes per pitch class: no octave, no duration weighting;
- for each root that occurs, score its major and its natural-minor scale as the
  sum of counts over the scale list, which is built by walking the 7 steps from
  the root and so ends on the root again: the root is counted twice, which is
  what breaks relative-major/minor ties;
- the best major root and the best minor root are kept with a strict `>`
  (first root in the counts' insertion order wins a tie), and major wins only
  if strictly greater than minor.

Counts are built in onset order, which reproduces the original's dict
insertion order (first appearance). Scores for all 24 keys are reported for
provenance; the choice itself only considers roots that occur, as upstream.
"""

from __future__ import annotations

NOTES = ["C", "C#", "D", "D#", "E", "F", "F#", "G", "G#", "A", "A#", "B"]
MAJOR_STEPS = [2, 2, 1, 2, 2, 2, 1]
MINOR_STEPS = [2, 1, 2, 2, 1, 2, 2]

RECIPE = "keyheur@1"


def scale(root: str, steps: list[int]) -> list[str]:
    idx = NOTES.index(root)
    out = [root]
    for step in steps:
        idx = (idx + step) % 12
        out.append(NOTES[idx])
    return out


def score(counts: dict[str, int], scale_notes: list[str]) -> int:
    return sum(counts.get(n, 0) for n in scale_notes)


def pitch_class_counts(midi_pitches_in_onset_order) -> dict[str, int]:
    counts: dict[str, int] = {}
    for p in midi_pitches_in_onset_order:
        name = NOTES[int(p) % 12]
        counts[name] = counts.get(name, 0) + 1
    return counts


def determine_key(counts: dict[str, int]) -> tuple[str, str] | None:
    """Return (root, 'major'|'minor'), or None when there are no notes."""
    best_major = best_minor = 0
    root_major = root_minor = ""
    for note in counts:
        major_score = score(counts, scale(note, MAJOR_STEPS))
        minor_score = score(counts, scale(note, MINOR_STEPS))
        if major_score > best_major:
            best_major, root_major = major_score, note
        if minor_score > best_minor:
            best_minor, root_minor = minor_score, note
    if best_major == 0 and best_minor == 0:
        return None
    if best_major > best_minor:
        return root_major, "major"
    return root_minor, "minor"


def key_name(root: str, quality: str) -> str:
    return root + ("m" if quality == "minor" else "")


def all_scores(counts: dict[str, int]) -> dict[str, int]:
    out: dict[str, int] = {}
    for root in NOTES:
        out[key_name(root, "major")] = score(counts, scale(root, MAJOR_STEPS))
        out[key_name(root, "minor")] = score(counts, scale(root, MINOR_STEPS))
    return out
