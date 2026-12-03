#!/usr/bin/env python3
"""Import a Roland SP-404SX SD card into an eseq sample library.

Reads SMPL/PAD_INFO.BIN and SMPL/*.WAV from a mounted SP-404SX SD card (or a
copied folder), deduplicates pads that share the same underlying PCM recording,
optionally identifies source records via Shazam + MusicBrainz, downloads cover
art, and writes native eseq library files:

  - <library>/samples/<sha256>.wav           canonical 16-bit PCM WAVs
  - <library>/sample-assets/<sha256>.<ext>   cover art images
  - <library>/samples.jsonl                  UserFact journal entries
  - <library>/sample-packs.json              pad-ordered Packs drawer entry
  - <library>/provider-cache/{shazam,musicbrainz}/  cached API responses

Full recordings become parent samples linked to:
  - gear source:   Roland SP-404SX (shared across all imported SD cards)
  - pack source:   this SD card (shown under Sample packs in the grid)
  - record source: identified album/release with cover art (when recognized)

Trimmed pads (where PAD_INFO.BIN MARK start/end differ from the full WAV) are
imported as linked regions (`sample_derivations`, method `region`), so they
automatically inherit their parent's record, gear, and pack sources.

Usage:
  uv run --with shazamio python3 tools/sample-packs/import_sp404sx.py \\
      --card /Volumes/SP-404SX --name "4gb sandisck 1" --year 2011 --scan-only

  uv run --with shazamio python3 tools/sample-packs/import_sp404sx.py \\
      --card /Volumes/SP-404SX --name "4gb sandisck 1" --year 2011
"""

from __future__ import annotations

import argparse
import array
import asyncio
import dataclasses
import hashlib
import json
import os
import re
import sqlite3
import struct
import subprocess
import sys
import time
import urllib.error
import urllib.parse
import urllib.request
import wave
from pathlib import Path
from typing import Any

BANKS = "ABCDEFGHIJ"
PADS_PER_BANK = 12
TOTAL_PADS = len(BANKS) * PADS_PER_BANK
PAD_RECORD_SIZE = 32
GEAR_UID = "user:gear-roland-sp404sx"
USER_AGENT = "eseq-sp404sx-importer/1.0 (https://github.com/universalsequences/eseq)"


@dataclasses.dataclass(frozen=True)
class PadInfo:
    index: int
    bank: str
    pad: int
    label: str
    wav_path: Path
    is_aiff: bool
    file_sha256: str
    pcm_sha256: str
    sample_rate: int
    channels: int
    bits_per_sample: int
    block_align: int
    data_offset: int
    data_size: int
    total_frames: int
    start_frame: int
    end_frame: int
    is_trimmed: bool
    volume: int
    lofi: bool
    loop: bool
    gate: bool
    reverse: bool
    orig_bpm: float
    user_bpm: float

    @property
    def full_duration_s(self) -> float:
        return self.total_frames / self.sample_rate if self.sample_rate else 0.0

    @property
    def trimmed_duration_s(self) -> float:
        return (self.end_frame - self.start_frame) / self.sample_rate if self.sample_rate else 0.0


@dataclasses.dataclass
class RecordingGroup:
    pcm_sha256: str
    canonical_pad: PadInfo
    pads: list[PadInfo]
    shazam_match: dict[str, Any] | None = None
    mb_enrichment: dict[str, Any] | None = None


@dataclasses.dataclass
class RecordIdentity:
    uid: str
    layer: str
    creator: str
    title: str
    year: int | None
    original_year: int | None
    label: str | None
    catno: str | None
    country: str | None
    format: str | None
    genre: str | None
    refs: list[dict[str, Any]]
    cover_url: str | None
    cover_asset: dict[str, Any] | None = None


def slugify(text: str) -> str:
    slug = re.sub(r"[^a-z0-9]+", "-", text.lower()).strip("-")
    return slug or "card"


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def resolve_smpl_dir(card_path: Path) -> Path:
    candidates = [
        card_path / "ROLAND" / "SP-404SX" / "SMPL",
        card_path / "SP-404SX" / "SMPL",
        card_path / "SMPL",
        card_path,
    ]
    for candidate in candidates:
        if (candidate / "PAD_INFO.BIN").is_file():
            return candidate
    raise FileNotFoundError(f"PAD_INFO.BIN not found under {card_path}")


def parse_wav_chunks(raw: bytes, path: Path) -> tuple[int, int, int, int, int, int]:
    """Return (sample_rate, channels, bits_per_sample, block_align, data_offset, data_size)."""
    if len(raw) < 12 or raw[:4] != b"RIFF" or raw[8:12] != b"WAVE":
        raise ValueError(f"{path}: not a RIFF/WAVE file")
    pos = 12
    fmt: tuple[int, int, int, int] | None = None
    while pos + 8 <= len(raw):
        cid = raw[pos : pos + 4]
        csz = struct.unpack_from("<I", raw, pos + 4)[0]
        body_start = pos + 8
        body_end = body_start + csz
        if body_end > len(raw):
            raise ValueError(f"{path}: truncated chunk {cid!r}")
        if cid == b"fmt ":
            if csz < 16:
                raise ValueError(f"{path}: short fmt chunk")
            audio_fmt, channels, sample_rate, _, _header_align, bits = struct.unpack_from("<HHIIHH", raw, body_start)
            if audio_fmt != 1 or bits != 16:
                raise ValueError(f"{path}: unsupported WAV format={audio_fmt} bits={bits}")
            # Roland SP-404SX firmware writes block_align=4 even for mono 16-bit WAVs;
            # compute true PCM frame size from channels and bits per sample.
            frame_bytes = channels * (bits // 8)
            fmt = (sample_rate, channels, bits, frame_bytes)
        elif cid == b"data":
            if fmt is None:
                raise ValueError(f"{path}: data chunk before fmt chunk")
            return (*fmt, body_start, csz)
        pos = body_end + (csz % 2)
    raise ValueError(f"{path}: missing data chunk")


def parse_aiff_chunks(raw: bytes, path: Path) -> tuple[int, int, int, int, int, int]:
    """Return (sample_rate, channels, bits_per_sample, frame_bytes, data_offset, data_size)."""
    if len(raw) < 12 or raw[:4] != b"FORM" or raw[8:12] not in (b"AIFF", b"AIFC"):
        raise ValueError(f"{path}: not a FORM/AIFF file")
    pos = 12
    comm: tuple[int, int, int, int] | None = None
    ssnd: tuple[int, int] | None = None
    while pos + 8 <= len(raw):
        cid = raw[pos : pos + 4]
        csz = struct.unpack_from(">I", raw, pos + 4)[0]
        body_start = pos + 8
        body_end = body_start + csz
        if body_end > len(raw):
            raise ValueError(f"{path}: truncated chunk {cid!r}")
        if cid == b"COMM":
            if csz < 18:
                raise ValueError(f"{path}: short COMM chunk")
            channels, _nframes, bits = struct.unpack_from(">HIH", raw, body_start)
            if bits != 16:
                raise ValueError(f"{path}: unsupported AIFF bits={bits}")
            exp_raw, mant = struct.unpack_from(">HQ", raw, body_start + 8)
            exp = (exp_raw & 0x7FFF) - 16383
            sample_rate = int(round((mant / (1 << 63)) * (2.0**exp)))
            frame_bytes = channels * (bits // 8)
            comm = (sample_rate, channels, bits, frame_bytes)
        elif cid == b"SSND":
            if csz < 8:
                raise ValueError(f"{path}: short SSND chunk")
            offset, _block_size = struct.unpack_from(">II", raw, body_start)
            ssnd = (body_start + 8 + offset, csz - 8 - offset)
        pos = body_end + (csz % 2)
    if comm is None or ssnd is None:
        raise ValueError(f"{path}: missing COMM or SSND chunk")
    return (*comm, *ssnd)


def extract_pcm_le16(raw: bytes, data_offset: int, data_size: int, is_aiff: bool) -> bytes:
    pcm = raw[data_offset : data_offset + data_size]
    if not is_aiff:
        return pcm
    # AIFF 16-bit PCM is big-endian; canonical WAV is little-endian.
    buf = array.array("h")
    buf.frombytes(pcm)
    if sys.byteorder == "little":
        buf.byteswap()
    return buf.tobytes()


def read_sp404sx_pads(smpl_dir: Path) -> list[PadInfo]:
    pad_info_bytes = (smpl_dir / "PAD_INFO.BIN").read_bytes()
    expected = TOTAL_PADS * PAD_RECORD_SIZE
    if len(pad_info_bytes) != expected:
        raise ValueError(f"PAD_INFO.BIN size {len(pad_info_bytes)} != {expected}")

    pads: list[PadInfo] = []
    for idx in range(TOTAL_PADS):
        bank = BANKS[idx // PADS_PER_BANK]
        pad_num = (idx % PADS_PER_BANK) + 1
        label = f"{bank}{pad_num:02d}"
        wav_path = smpl_dir / f"{bank}{pad_num:07d}.WAV"
        aif_path = smpl_dir / f"{bank}{pad_num:07d}.AIF"
        if wav_path.is_file():
            audio_path = wav_path
            is_aiff = False
        elif aif_path.is_file():
            audio_path = aif_path
            is_aiff = True
        else:
            continue

        rec = pad_info_bytes[idx * PAD_RECORD_SIZE : (idx + 1) * PAD_RECORD_SIZE]
        orig_start, orig_end, user_start, user_end = struct.unpack(">IIII", rec[0:16])
        vol, lofi, loop, gate, rev, _fmt, _ch, _tmode = struct.unpack("BBBBBBBB", rec[16:24])
        orig_tempo, user_tempo = struct.unpack(">II", rec[24:32])

        raw = audio_path.read_bytes()
        if is_aiff:
            sr, ch, bits, align, data_off, data_sz = parse_aiff_chunks(raw, audio_path)
        else:
            sr, ch, bits, align, data_off, data_sz = parse_wav_chunks(raw, audio_path)
        if orig_start != data_off or orig_end != data_off + data_sz:
            raise ValueError(
                f"{label}: PAD_INFO orig range {orig_start}..{orig_end} "
                f"does not match audio data {data_off}..{data_off + data_sz}"
            )
        if not (data_off <= user_start < user_end <= data_off + data_sz):
            raise ValueError(
                f"{label}: PAD_INFO user range {user_start}..{user_end} "
                f"outside audio data {data_off}..{data_off + data_sz}"
            )
        if (user_start - data_off) % align != 0 or (user_end - data_off) % align != 0:
            raise ValueError(f"{label}: PAD_INFO user range not frame-aligned (align={align})")

        pcm = extract_pcm_le16(raw, data_off, data_sz, is_aiff)
        total_frames = data_sz // align
        start_frame = (user_start - data_off) // align
        end_frame = (user_end - data_off) // align
        is_trimmed = (start_frame != 0) or (end_frame != total_frames)

        pads.append(
            PadInfo(
                index=idx,
                bank=bank,
                pad=pad_num,
                label=label,
                wav_path=audio_path,
                is_aiff=is_aiff,
                file_sha256=sha256_bytes(raw),
                pcm_sha256=sha256_bytes(pcm),
                sample_rate=sr,
                channels=ch,
                bits_per_sample=bits,
                block_align=align,
                data_offset=data_off,
                data_size=data_sz,
                total_frames=total_frames,
                start_frame=start_frame,
                end_frame=end_frame,
                is_trimmed=is_trimmed,
                volume=vol,
                lofi=bool(lofi),
                loop=bool(loop),
                gate=bool(gate),
                reverse=bool(rev),
                orig_bpm=orig_tempo / 10.0,
                user_bpm=user_tempo / 10.0,
            )
        )
    return pads


def group_recordings(pads: list[PadInfo]) -> list[RecordingGroup]:
    by_pcm: dict[str, RecordingGroup] = {}
    ordered: list[RecordingGroup] = []
    for pad in pads:
        group = by_pcm.get(pad.pcm_sha256)
        if group is None:
            group = RecordingGroup(pcm_sha256=pad.pcm_sha256, canonical_pad=pad, pads=[pad])
            by_pcm[pad.pcm_sha256] = group
            ordered.append(group)
        else:
            group.pads.append(pad)
    return ordered


def extract_shazam_summary(raw_response: dict[str, Any]) -> dict[str, Any] | None:
    track = raw_response.get("track")
    if not isinstance(track, dict):
        return None
    meta: dict[str, str] = {}
    for sec in track.get("sections") or []:
        if sec.get("type") == "SONG":
            for item in sec.get("metadata") or []:
                title = item.get("title")
                text = item.get("text")
                if title and text:
                    meta[title] = text.strip()
    images = track.get("images") or {}
    cover_url = images.get("coverarthq") or images.get("coverart")
    genres = track.get("genres") or {}
    year_str = meta.get("Released", "")
    year_match = re.search(r"\b(19\d{2}|20\d{2})\b", year_str)
    year = int(year_match.group(1)) if year_match else None
    return {
        "key": str(track.get("key") or ""),
        "artist": (track.get("subtitle") or "").strip(),
        "track_title": (track.get("title") or "").strip(),
        "album": meta.get("Album"),
        "label": meta.get("Label"),
        "year": year,
        "genre": (genres.get("primary") or "").strip() or None,
        "isrc": (track.get("isrc") or "").strip() or None,
        "url": (track.get("url") or "").strip() or None,
        "cover_url": cover_url,
    }


async def recognize_groups_shazam(
    groups: list[RecordingGroup],
    cache_dir: Path,
    min_duration: float = 2.5,
    delay_s: float = 3.0,
) -> None:
    try:
        from shazamio import Shazam
    except ImportError:
        print("note: shazamio not installed; skipping Shazam recognition (run via `uv run --with shazamio`)", file=sys.stderr)
        return

    cache_dir.mkdir(parents=True, exist_ok=True)
    shazam = Shazam()
    total = len(groups)
    matched = 0
    skipped = 0

    for i, group in enumerate(groups, 1):
        pad = group.canonical_pad
        pads_label = ",".join(p.label for p in group.pads)
        cache_file = cache_dir / f"{group.pcm_sha256}.json"

        if cache_file.is_file():
            raw_res = json.loads(cache_file.read_text())
            cached = True
        elif pad.full_duration_s < min_duration:
            skipped += 1
            continue
        else:
            cached = False
            raw_res = None
            raw = pad.wav_path.read_bytes()
            pcm = extract_pcm_le16(raw, pad.data_offset, pad.data_size, pad.is_aiff)
            clean_wav = write_canonical_wav_bytes(pcm, pad.sample_rate, pad.channels)
            for attempt in range(3):
                try:
                    raw_res = await shazam.recognize(clean_wav)
                    break
                except Exception as exc:
                    if attempt == 2:
                        raw_res = {"_error": str(exc)}
                    else:
                        await asyncio.sleep(5.0 * (attempt + 1))
            if raw_res is not None and "_error" not in raw_res:
                cache_file.write_text(json.dumps(raw_res, indent=1))
            await asyncio.sleep(delay_s)

        summary = extract_shazam_summary(raw_res) if isinstance(raw_res, dict) else None
        group.shazam_match = summary
        if summary:
            matched += 1
            album = summary["album"] or "(single/unknown album)"
            yr = summary["year"] or "?"
            lbl = summary["label"] or ""
            tag = "cached" if cached else "shazam"
            print(
                f"  [{i:2d}/{total}] {pads_label:11s} ({pad.full_duration_s:5.2f}s) [{tag}] "
                f"MATCH: {summary['artist']} — {summary['track_title']} | {album} ({yr}) [{lbl}]",
                flush=True,
            )
        elif isinstance(raw_res, dict) and raw_res.get("_error"):
            print(
                f"  [{i:2d}/{total}] {pads_label:11s} ({pad.full_duration_s:5.2f}s) ERROR: {raw_res['_error']}",
                flush=True,
            )
        elif not cached:
            print(
                f"  [{i:2d}/{total}] {pads_label:11s} ({pad.full_duration_s:5.2f}s) no match",
                flush=True,
            )

    print(f"Shazam summary: {matched}/{total} unique recordings matched ({skipped} < {min_duration:.1f}s skipped)", flush=True)


def http_get_json(url: str, timeout: float = 15.0) -> dict[str, Any] | None:
    req = urllib.request.Request(url, headers={"User-Agent": USER_AGENT, "Accept": "application/json"})
    for attempt in range(3):
        try:
            with urllib.request.urlopen(req, timeout=timeout) as resp:
                return json.loads(resp.read().decode("utf-8"))
        except urllib.error.HTTPError as exc:
            if exc.code == 404:
                return {"_not_found": True}
            if exc.code in (429, 503) and attempt < 2:
                time.sleep(2.0 * (attempt + 1))
                continue
            print(f"  warn: HTTP {exc.code} for {url}", file=sys.stderr)
            return None
        except Exception as exc:
            if attempt < 2:
                time.sleep(1.5 * (attempt + 1))
                continue
            print(f"  warn: request failed for {url}: {exc}", file=sys.stderr)
            return None
    return None


def parse_year(date_str: str | None) -> int | None:
    if not date_str:
        return None
    m = re.match(r"^(\d{4})", date_str.strip())
    return int(m.group(1)) if m else None


def normalize_title_key(text: str) -> str:
    text = text.lower()
    text = re.sub(r"\([^)]*\)|\[[^\]]*\]", " ", text)
    text = re.sub(r"[^a-z0-9]+", " ", text).strip()
    return text


def pick_musicbrainz_release(mb_data: dict[str, Any], shazam: dict[str, Any]) -> dict[str, Any] | None:
    recordings = mb_data.get("recordings") or []
    if not recordings:
        return None
    target_album = normalize_title_key(shazam.get("album") or "")
    candidates: list[tuple[tuple[int, int, int], dict[str, Any]]] = []
    for rec in recordings:
        for rel in rec.get("releases") or []:
            rel_title = (rel.get("title") or "").strip()
            rg = rel.get("release-group") or {}
            rg_type = rg.get("primary-type") or ""
            secondary = set(rg.get("secondary-types") or [])
            status = rel.get("status") or ""
            rel_year = parse_year(rel.get("date"))
            orig_year = parse_year(rg.get("first-release-date"))
            norm_rel = normalize_title_key(rel_title)

            album_match = 0
            if target_album and norm_rel:
                if norm_rel == target_album or target_album in norm_rel or norm_rel in target_album:
                    album_match = 2
            is_comp = 1 if "Compilation" in secondary else 0
            is_official = 1 if status == "Official" else 0
            # Higher score is better: exact album match, non-compilation, official, album/single, earliest year.
            score = (
                album_match,
                -is_comp,
                is_official,
                1 if rg_type in ("Album", "EP", "Single") else 0,
                -(rel_year or 9999),
            )
            media = rel.get("media") or []
            fmt = media[0].get("format") if media else None
            label_info = rel.get("label-info") or []
            label_name = None
            catno = None
            if label_info:
                lbl = label_info[0].get("label") or {}
                label_name = lbl.get("name")
                catno = label_info[0].get("catalog-number")
            candidates.append(
                (
                    score,
                    {
                        "release_id": rel.get("id"),
                        "release_title": rel_title,
                        "year": rel_year,
                        "original_year": orig_year,
                        "country": rel.get("country"),
                        "label": label_name,
                        "catno": catno,
                        "format": fmt,
                        "album_matched": album_match > 0,
                    },
                )
            )
    if not candidates:
        return None
    candidates.sort(key=lambda pair: pair[0], reverse=True)
    return candidates[0][1]


def enrich_groups_musicbrainz(groups: list[RecordingGroup], cache_dir: Path) -> None:
    cache_dir.mkdir(parents=True, exist_ok=True)
    seen_isrcs: dict[str, dict[str, Any] | None] = {}
    seen_releases: dict[str, dict[str, Any] | None] = {}
    enriched = 0

    for group in groups:
        if not group.shazam_match:
            continue
        isrc = group.shazam_match.get("isrc")
        if not isrc:
            continue
        if isrc in seen_isrcs:
            mb_raw = seen_isrcs[isrc]
        else:
            cache_file = cache_dir / f"isrc-{isrc}.json"
            if cache_file.is_file():
                mb_raw = json.loads(cache_file.read_text())
            else:
                url = (
                    f"https://musicbrainz.org/ws/2/isrc/{urllib.parse.quote(isrc)}"
                    f"?inc=releases&fmt=json"
                )
                mb_raw = http_get_json(url)
                if mb_raw is not None:
                    cache_file.write_text(json.dumps(mb_raw, indent=1))
                time.sleep(1.1)
            seen_isrcs[isrc] = mb_raw

        if isinstance(mb_raw, dict) and not mb_raw.get("_not_found"):
            picked = pick_musicbrainz_release(mb_raw, group.shazam_match)
            if picked and picked.get("release_id"):
                rel_id = picked["release_id"]
                if rel_id in seen_releases:
                    rel_raw = seen_releases[rel_id]
                else:
                    rel_cache = cache_dir / f"release-{rel_id}.json"
                    if rel_cache.is_file():
                        rel_raw = json.loads(rel_cache.read_text())
                    else:
                        rel_url = (
                            f"https://musicbrainz.org/ws/2/release/{urllib.parse.quote(rel_id)}"
                            f"?inc=labels+media+release-groups&fmt=json"
                        )
                        rel_raw = http_get_json(rel_url)
                        if rel_raw is not None:
                            rel_cache.write_text(json.dumps(rel_raw, indent=1))
                        time.sleep(1.1)
                    seen_releases[rel_id] = rel_raw
                if isinstance(rel_raw, dict) and not rel_raw.get("_not_found"):
                    media = rel_raw.get("media") or []
                    if media and media[0].get("format"):
                        picked["format"] = media[0]["format"]
                    label_info = rel_raw.get("label-info") or []
                    if label_info:
                        lbl = label_info[0].get("label") or {}
                        if lbl.get("name"):
                            picked["label"] = lbl["name"]
                        if label_info[0].get("catalog-number"):
                            picked["catno"] = label_info[0]["catalog-number"]
                    rg = rel_raw.get("release-group") or {}
                    if rg.get("first-release-date"):
                        picked["original_year"] = parse_year(rg["first-release-date"]) or picked.get("original_year")
                group.mb_enrichment = picked
                enriched += 1

    print(f"MusicBrainz enrichment: {enriched} recording(s) linked to MusicBrainz releases", flush=True)


def build_record_identities(groups: list[RecordingGroup]) -> dict[str, RecordIdentity]:
    """Deduplicate matched groups into canonical record sources.

    Returns mapping from group.pcm_sha256 -> RecordIdentity.
    """
    by_key: dict[str, RecordIdentity] = {}
    group_to_record: dict[str, RecordIdentity] = {}

    for group in groups:
        shazam = group.shazam_match
        if not shazam:
            continue
        mb = group.mb_enrichment
        artist = shazam["artist"]
        album = shazam["album"] or (mb["release_title"] if mb else None) or shazam["track_title"]
        mb_release_id = mb["release_id"] if (mb and mb.get("release_id")) else None

        if mb_release_id:
            dedup_key = f"mb:{mb_release_id}"
            uid = f"user:mb-release-{mb_release_id}"
        else:
            norm = f"{normalize_title_key(artist)}::{normalize_title_key(album)}"
            dedup_key = f"shazam:{norm}"
            uid = f"user:shazam-record-{sha256_bytes(norm.encode('utf-8'))[:24]}"

        existing = by_key.get(dedup_key)
        if existing is None:
            refs: list[dict[str, Any]] = []
            if mb_release_id:
                refs.append(
                    {
                        "provider": "musicbrainz",
                        "ref_kind": "release",
                        "ref_value": mb_release_id,
                        "url": f"https://musicbrainz.org/release/{mb_release_id}",
                    }
                )
            if shazam.get("key"):
                refs.append(
                    {
                        "provider": "shazam",
                        "ref_kind": "track",
                        "ref_value": shazam["key"],
                        "url": shazam.get("url"),
                    }
                )
            if shazam.get("isrc"):
                refs.append(
                    {
                        "provider": "isrc",
                        "ref_kind": "recording",
                        "ref_value": shazam["isrc"],
                        "url": None,
                    }
                )

            year = shazam.get("year") or (mb.get("year") if mb else None)
            orig_year = mb.get("original_year") if mb else None
            if orig_year and year and orig_year > year:
                orig_year = year

            existing = RecordIdentity(
                uid=uid,
                layer="shazam",
                creator=artist,
                title=album,
                year=year,
                original_year=orig_year,
                label=shazam.get("label") or (mb.get("label") if mb else None),
                catno=mb.get("catno") if mb else None,
                country=mb.get("country") if mb else None,
                format=mb.get("format") if mb else None,
                genre=shazam.get("genre"),
                refs=refs,
                cover_url=shazam.get("cover_url"),
            )
            by_key[dedup_key] = existing
        else:
            # Merge additional Shazam track refs for other tracks from the same album.
            if shazam.get("key") and not any(
                r["provider"] == "shazam" and r["ref_value"] == shazam["key"] for r in existing.refs
            ):
                existing.refs.append(
                    {
                        "provider": "shazam",
                        "ref_kind": "track",
                        "ref_value": shazam["key"],
                        "url": shazam.get("url"),
                    }
                )
            if not existing.cover_url and shazam.get("cover_url"):
                existing.cover_url = shazam["cover_url"]

        group_to_record[group.pcm_sha256] = existing

    return group_to_record


def detect_image_type(data: bytes) -> tuple[str, str] | None:
    if data[:3] == b"\xff\xd8\xff":
        return ("jpg", "image/jpeg")
    if data[:8] == b"\x89PNG\r\n\x1a\n":
        return ("png", "image/png")
    if data[:4] == b"RIFF" and data[8:12] == b"WEBP":
        return ("webp", "image/webp")
    return None


def download_cover_asset(url: str, assets_dir: Path) -> dict[str, Any] | None:
    req = urllib.request.Request(url, headers={"User-Agent": USER_AGENT})
    try:
        with urllib.request.urlopen(req, timeout=20.0) as resp:
            data = resp.read()
    except Exception as exc:
        print(f"  warn: cover download failed ({url}): {exc}", file=sys.stderr)
        return None
    detected = detect_image_type(data)
    if not detected:
        print(f"  warn: unrecognized image format from {url}", file=sys.stderr)
        return None
    ext, mime_type = detected
    digest = sha256_bytes(data)
    assets_dir.mkdir(parents=True, exist_ok=True)
    target = assets_dir / f"{digest}.{ext}"
    if not target.is_file():
        tmp = assets_dir / f"{digest}.{ext}.tmp-{os.getpid()}"
        tmp.write_bytes(data)
        os.replace(tmp, target)
    return {"role": "front", "hash": digest, "ext": ext, "mime_type": mime_type}


def store_local_asset(path: Path, assets_dir: Path) -> dict[str, Any]:
    data = path.read_bytes()
    detected = detect_image_type(data)
    if not detected:
        raise ValueError(f"Unsupported image format: {path}")
    ext, mime_type = detected
    digest = sha256_bytes(data)
    assets_dir.mkdir(parents=True, exist_ok=True)
    target = assets_dir / f"{digest}.{ext}"
    if not target.is_file():
        tmp = assets_dir / f"{digest}.{ext}.tmp-{os.getpid()}"
        tmp.write_bytes(data)
        os.replace(tmp, target)
    return {"role": "front", "hash": digest, "ext": ext, "mime_type": mime_type}


def write_canonical_wav_bytes(pcm: bytes, sample_rate: int, channels: int) -> bytes:
    """Encode standard 16-bit PCM RIFF/WAVE bytes (matches hound::WavWriter)."""
    byte_rate = sample_rate * channels * 2
    block_align = channels * 2
    data_size = len(pcm)
    riff_size = 36 + data_size
    header = struct.pack(
        "<4sI4s4sIHHIIHH4sI",
        b"RIFF",
        riff_size,
        b"WAVE",
        b"fmt ",
        16,
        1,  # PCM
        channels,
        sample_rate,
        byte_rate,
        block_align,
        16,
        b"data",
        data_size,
    )
    return header + pcm


def write_wav_atomic(dest: Path, wav_bytes: bytes) -> None:
    if dest.is_file():
        return
    dest.parent.mkdir(parents=True, exist_ok=True)
    tmp = dest.parent / f"{dest.name}.tmp-{os.getpid()}"
    tmp.write_bytes(wav_bytes)
    os.replace(tmp, dest)


def load_existing_hashes(db_path: Path) -> set[str]:
    if not db_path.is_file():
        return set()
    conn = sqlite3.connect(f"file:{db_path}?mode=ro", uri=True)
    try:
        return {row[0] for row in conn.execute("SELECT hash FROM samples")}
    finally:
        conn.close()


def format_parent_title(card_name: str, group: RecordingGroup) -> str:
    if len(group.pads) == 1:
        pad = group.pads[0]
        suffix = " (full)" if pad.is_trimmed else ""
        pad_part = f"{pad.label}{suffix}"
    else:
        pad_part = f"{group.pads[0].label}-{group.pads[-1].label} (full)"
    if group.shazam_match:
        track = group.shazam_match["track_title"]
        artist = group.shazam_match["artist"]
        return f"{card_name} {pad_part} · {artist} - {track}"
    return f"{card_name} {pad_part}"


def format_region_title(card_name: str, pad: PadInfo, shazam: dict[str, Any] | None) -> str:
    if shazam:
        return f"{card_name} {pad.label} · {shazam['artist']} - {shazam['track_title']}"
    return f"{card_name} {pad.label}"


def pad_tags(pad: PadInfo, include_trimmed_flags: bool) -> list[str]:
    tags = ["sp404sx"]
    if include_trimmed_flags:
        if pad.loop:
            tags.append("loop")
        if pad.reverse:
            tags.append("reversed")
        if pad.lofi:
            tags.append("lofi")
    return tags


def update_packs_json(packs_path: Path, pack_name: str, sample_hashes: list[str]) -> None:
    if packs_path.is_file():
        data = json.loads(packs_path.read_text())
    else:
        data = {"packs": []}
    packs: list[dict[str, Any]] = data.get("packs", [])
    deduped = list(dict.fromkeys(sample_hashes))
    replaced = False
    for pack in packs:
        if pack.get("name", "").lower() == pack_name.lower():
            pack["name"] = pack_name
            pack["samples"] = deduped
            replaced = True
            break
    if not replaced:
        packs.append({"name": pack_name, "samples": deduped})
    data["packs"] = packs
    encoded = json.dumps(data, indent=2) + "\n"
    tmp = packs_path.with_suffix(".json.tmp")
    tmp.write_text(encoded)
    os.replace(tmp, packs_path)


def import_card(args: argparse.Namespace) -> int:
    card_path = Path(args.card)
    smpl_dir = resolve_smpl_dir(card_path)
    library = Path(args.library)
    samples_dir = library / "samples"
    assets_dir = library / "sample-assets"
    journal_path = library / "samples.jsonl"
    packs_path = library / "sample-packs.json"
    db_path = library / "samples.db"
    cache_root = library / "provider-cache"

    pads = read_sp404sx_pads(smpl_dir)
    groups = group_recordings(pads)
    trimmed_pads = [p for p in pads if p.is_trimmed]
    print(
        f"SP-404SX card '{args.name}': {len(pads)} pads "
        f"({len(groups)} unique recordings, {len(trimmed_pads)} trimmed regions)"
    )

    if not args.no_recognize:
        asyncio.run(
            recognize_groups_shazam(
                groups,
                cache_root / "shazam",
                min_duration=args.min_duration,
                delay_s=args.shazam_delay,
            )
        )
        if not args.no_musicbrainz:
            enrich_groups_musicbrainz(groups, cache_root / "musicbrainz")

    group_to_record = build_record_identities(groups)
    unique_records = list({rec.uid: rec for rec in group_to_record.values()}.values())

    print(f"\nIdentified {len(group_to_record)}/{len(groups)} recordings across {len(unique_records)} unique record(s):")
    for rec in sorted(unique_records, key=lambda r: (r.creator.lower(), r.title.lower())):
        rec_pads = [p.label for g in groups if group_to_record.get(g.pcm_sha256) is rec for p in g.pads]
        yr = rec.original_year or rec.year or "?"
        mb_flag = " [MB]" if any(r["provider"] == "musicbrainz" for r in rec.refs) else ""
        print(f"  - {rec.creator} — {rec.title} ({yr}){mb_flag}  pads: {', '.join(rec_pads)}")

    if args.scan_only:
        return 0

    # Download cover art for every identified record.
    covers_ok = 0
    for rec in unique_records:
        if rec.cover_url:
            asset = download_cover_asset(rec.cover_url, assets_dir)
            if asset:
                rec.cover_asset = asset
                covers_ok += 1
    print(f"Cover art stored: {covers_ok}/{len(unique_records)} record(s)")

    existing_hashes = load_existing_hashes(db_path)
    facts: list[dict[str, Any]] = []

    # 1. Gear source (shared across all SP-404SX cards)
    gear_assets = [store_local_asset(Path(args.gear_image), assets_dir)] if args.gear_image else []
    gear_fact: dict[str, Any] = {
        "kind": "source",
        "id": GEAR_UID,
        "source_kind": "gear",
        "fields": {"creator": "Roland", "title": "SP-404SX", "year": 2009},
    }
    if gear_assets:
        gear_fact["assets"] = gear_assets
    facts.append(gear_fact)

    # 2. Sample pack source (one per SD card)
    pack_uid = f"user:sp404sx-pack-{slugify(args.name)}"
    pack_fields: dict[str, Any] = {"creator": "SP-404SX", "title": args.name}
    if args.year is not None:
        pack_fields["year"] = args.year
    pack_assets = [store_local_asset(Path(args.pack_image), assets_dir)] if args.pack_image else []
    pack_fact: dict[str, Any] = {
        "kind": "source",
        "id": pack_uid,
        "source_kind": "pack",
        "fields": pack_fields,
    }
    if pack_assets:
        pack_fact["assets"] = pack_assets
    facts.append(pack_fact)

    # 3. Record sources (provider layer so user edits always win)
    for rec in unique_records:
        fields: dict[str, Any] = {"creator": rec.creator, "title": rec.title}
        if rec.year is not None:
            fields["year"] = rec.year
        if rec.original_year is not None:
            fields["original_year"] = rec.original_year
        if rec.label:
            fields["label"] = rec.label
        if rec.catno:
            fields["catno"] = rec.catno
        if rec.country:
            fields["country"] = rec.country
        if rec.format:
            fields["format"] = rec.format
        rec_fact: dict[str, Any] = {
            "kind": "source",
            "id": rec.uid,
            "layer": rec.layer,
            "source_kind": "record",
            "fields": fields,
        }
        if rec.refs:
            rec_fact["refs"] = rec.refs
        if rec.cover_asset:
            rec_fact["assets"] = [rec.cover_asset]
        if rec.genre:
            rec_fact["tags"] = [{"facet": "genre", "name": rec.genre}]
        facts.append(rec_fact)

    # 4. Full parent samples + linked regions
    parent_hashes: dict[str, tuple[str, str]] = {}  # pcm_sha256 -> (parent_hash, parent_title)
    pad_playable_hashes: dict[int, str] = {}  # pad.index -> hash for Packs drawer
    new_parents = 0
    new_regions = 0

    for group in groups:
        canon = group.canonical_pad
        raw = canon.wav_path.read_bytes()
        pcm = extract_pcm_le16(raw, canon.data_offset, canon.data_size, canon.is_aiff)
        parent_hash = canon.file_sha256
        parent_title = format_parent_title(args.name, group)
        parent_hashes[group.pcm_sha256] = (parent_hash, parent_title)

        canonical_wav = write_canonical_wav_bytes(pcm, canon.sample_rate, canon.channels)
        write_wav_atomic(samples_dir / f"{parent_hash}.wav", canonical_wav)

        # For a single untrimmed pad, attach its loop/lofi/reverse flags to the parent itself.
        single_untrimmed = len(group.pads) == 1 and not canon.is_trimmed
        if parent_hash not in existing_hashes:
            facts.append(
                {
                    "kind": "sample",
                    "hash": parent_hash,
                    "title": parent_title,
                    "tags": pad_tags(canon, include_trimmed_flags=single_untrimmed),
                    "favorited": False,
                }
            )
            existing_hashes.add(parent_hash)
            new_parents += 1

        # Link parent to gear, pack, and (if identified) record. Regions inherit all three.
        facts.append({"kind": "set_source", "hash": parent_hash, "source_kind": "gear", "source": GEAR_UID})
        facts.append({"kind": "set_source", "hash": parent_hash, "source_kind": "pack", "source": pack_uid})
        rec = group_to_record.get(group.pcm_sha256)
        if rec is not None:
            set_rec: dict[str, Any] = {
                "kind": "set_source",
                "hash": parent_hash,
                "source_kind": "record",
                "source": rec.uid,
            }
            if group.shazam_match and group.shazam_match.get("track_title"):
                set_rec["track_title"] = group.shazam_match["track_title"]
            facts.append(set_rec)

        # Create regions for trimmed pads; map untrimmed pads directly to parent.
        for pad in group.pads:
            if not pad.is_trimmed:
                pad_playable_hashes[pad.index] = parent_hash
                continue
            start_byte = pad.start_frame * pad.block_align
            end_byte = pad.end_frame * pad.block_align
            region_wav = write_canonical_wav_bytes(pcm[start_byte:end_byte], pad.sample_rate, pad.channels)
            region_hash = sha256_bytes(region_wav)
            write_wav_atomic(samples_dir / f"{region_hash}.wav", region_wav)
            pad_playable_hashes[pad.index] = region_hash

            if region_hash not in existing_hashes:
                facts.append(
                    {
                        "kind": "sample",
                        "hash": region_hash,
                        "title": format_region_title(args.name, pad, group.shazam_match),
                        "tags": pad_tags(pad, include_trimmed_flags=True),
                        "favorited": False,
                        "region": {
                            "parent_hash": parent_hash,
                            "parent_title": parent_title,
                            "start_frame": pad.start_frame,
                            "end_frame": pad.end_frame,
                            "sample_rate": pad.sample_rate,
                        },
                    }
                )
                existing_hashes.add(region_hash)
                new_regions += 1

    # Append facts to samples.jsonl
    journal_path.parent.mkdir(parents=True, exist_ok=True)
    with journal_path.open("a", encoding="utf-8") as jf:
        for fact in facts:
            jf.write(json.dumps(fact, ensure_ascii=False, separators=(",", ":")) + "\n")

    # Update sample-packs.json in pad order (A01..J12)
    pack_drawer_name = args.pack_name or f"SP-404SX — {args.name}"
    ordered_pad_hashes = [pad_playable_hashes[p.index] for p in pads]
    update_packs_json(packs_path, pack_drawer_name, ordered_pad_hashes)

    print(
        f"\nWrote {len(facts)} journal facts ({new_parents} new full recordings, {new_regions} new regions) "
        f"and updated pack '{pack_drawer_name}' ({len(ordered_pad_hashes)} pads)"
    )

    if args.sync_cmd:
        print(f"Syncing {db_path} via: {' '.join(args.sync_cmd)}")
        subprocess.run(args.sync_cmd, check=True)

    return 0


def main() -> int:
    parser = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    parser.add_argument("--card", default="/Volumes/SP-404SX", help="Path to mounted SP-404SX SD card or SMPL folder")
    parser.add_argument("--name", required=True, help='Name of this SD card (e.g. "4gb sandisck 1")')
    parser.add_argument("--pack-name", default=None, help='Packs drawer name (default: "SP-404SX — <name>")')
    parser.add_argument("--year", type=int, default=None, help="Year of the SD card (e.g. 2011)")
    parser.add_argument("--library", default=".local", help="eseq sample library directory (default: .local)")
    parser.add_argument("--gear-image", default=None, help="Optional image file for the Roland SP-404SX gear source")
    parser.add_argument("--pack-image", default=None, help="Optional image file for this SD card's sample pack source")
    parser.add_argument("--scan-only", action="store_true", help="Run recognition and print report without writing library files")
    parser.add_argument("--no-recognize", action="store_true", help="Skip Shazam and MusicBrainz recognition")
    parser.add_argument("--no-musicbrainz", action="store_true", help="Skip MusicBrainz ISRC enrichment")
    parser.add_argument("--min-duration", type=float, default=2.5, help="Skip Shazam for clips shorter than N seconds")
    parser.add_argument("--shazam-delay", type=float, default=3.0, help="Seconds between Shazam API requests")
    parser.add_argument(
        "--sync-cmd",
        nargs="+",
        default=None,
        help="Optional command to replay samples.jsonl into samples.db after writing",
    )
    return import_card(parser.parse_args())


if __name__ == "__main__":
    raise SystemExit(main())
