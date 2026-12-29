# Library Move — Moving a Library Between Computers

Status: rev 1, 2026-12-29. Slice L1 (the `.eseqlib` file) is built in
`crates/sequencer/src/library_move/`. Companion to `docs/sample-store-spec.md`
(store, journal) and `docs/content-tiers-spec.md` (user tier, units).

## 1. Why this is small

The library is already portable by identity:

- samples, `audio/` and `sample-assets/` are named by hash, and projects store
  `samples/<hash>.wav`, which resolves against whatever store a computer has;
- instruments and effects are folders projects name by tier id (`user:…`), and
  compiled dylibs live in the cache, keyed by source and toolchain, so they
  rebuild on arrival (which is what lets a macOS library land on Linux);
- `samples.db` is derived from `samples.jsonl` and `sample-packs.json`.

So nothing needs path rewriting. A move is: list both libraries, send the
difference, merge two text files.

## 2. The pick

Pair two computers on the local network and send only what's missing. The
same stream written to disk is a `.eseqlib` file, for computers that can't
see each other. Rejected:

- **Bundle only.** Copies the whole library (12 GB+) every time.
- **Synced folder** (iCloud, Dropbox, Syncthing). `samples.db` and a journal
  appended from two machines turn into conflict copies. (The store alone is
  safe to sync, since its files never change.)
- **Cloud store by hash.** Needs an account, a bucket and a bill.

Tradeoff: pairing needs both computers on and on the same network, and adds
discovery plus an encrypted stream.

## 3. What moves

| Section | Compared by | Notes |
| --- | --- | --- |
| `samples/`, `audio/`, `sample-assets/` | name (hash, any extension) | `<h>.wav` and `<h>.flac` are the same sample |
| `instruments/`, `effects/` | whole unit: a folder with `dsp.lisp`, or a flat `<name>.lisp` | unit digest = hash of (relative path, file hash) pairs |
| `presets/`, `kits/`, `grooves/`, `sounds/`, `filter-tables/`, `assets/` | file hash | preset banks beside instrument folders and `.package-presets/` too |
| `samples.jsonl`, `sample-packs.json` | merged (§5) | |
| `projects/` | file hash | only with `--projects` |

Never moved: `samples.db`, compiled code, caches, previews, `drag-exports/`,
preferences, crash logs, recordings. Packages in `~/.eseq.d/packages` are not
in L1 (§7).

## 4. The file

```text
eseqlib 1\n
<manifest: one line of JSON>\n
for each manifest entry, in order: <size bytes><32-byte SHA-256 of them>
```

The manifest comes first so a reader can show what will change before any
bytes arrive. Every file carries its own checksum: a store file is named by the
hash of the original import, not of the stored WAV/FLAC, so it can't be
checked by re-hashing (sample-store §2.1). Not compressed (FLAC already is),
so a network transport can send the stream as is.

Import streams everything into `<data>/.library-move-*`, checks every
checksum, and only then moves items into place. A damaged or cut-off file
changes nothing. Paths are checked before they touch the disk: relative, no
`..`, under a known section.

## 5. When the two libraries differ

- **Already here.** Skipped by name or hash. A second move only sends what's
  new, and an interrupted one resumes for free.
- **Changed on both** (unit or file with a different hash). The newer one is
  used; the other goes under `previous-versions/<UTC date>/this-computer/` or
  `/other-computer/`. Nothing is deleted.
- **Curation.** The journal is an event log, and a `sample` fact restates a
  sample's whole title and tag set, so replaying the other journal would undo
  later edits. Both journals are folded to per-sample state, and the merge
  writes new facts for the combination: tags union, favorite if either, a
  title only where this library has none. Removals (`remove_tag`, `forget`)
  don't travel, and a sample forgotten here stays forgotten. Other facts
  (sources, captures, stem links, attributes) are copied when this journal
  lacks the exact line. Importing the same file twice adds nothing.
- **Packs** merge by name: new packs are added, shared ones gain the missing
  hashes at the end.
- **Absolute paths** in instrument/effect source are reported on export.

The journal carries no times, so a rename or removal can't win by being newer.
An optional time on facts would fix that (open question 1).

## 6. CLI

```text
eseq library inventory [--projects] [OUT.json]
eseq library export OUT.eseqlib [--projects] [--missing-from INVENTORY.json]
eseq library import FILE.eseqlib [--dry-run]
```

`--missing-from` takes the other computer's inventory, which is how the paired
move will work: swap inventories, send the difference. Import replays the
sample index afterwards (`eseq samples sync`). A running app picks the
journal lines up the next time it opens the index.

## 7. Slices

- **L1 — the file (built).** Inventory, export, import, merge, CLI, tests.
- **L2 — app wiring.** File > Move Library…: Save as a file / Open a library
  file, the review step (what's new, what changed on both, outside paths), and
  a refresh of the sample browser and instrument lists after import. Then the
  animated window from the prototype.
- **L3 — pairing.** mDNS discovery (`_eseq-move._tcp`), a Noise XX handshake,
  and a short code shown as three sound glyphs and three notes, derived from
  the handshake hash and confirmed on both screens. Then exchange inventories
  and stream the difference both ways. Crate choices (`mdns-sd`, `snow`) still
  need a look.
- **L4 — fetch on demand.** When a project asks for a hash that isn't here and
  a paired computer has it, offer to fetch it.
- **Packages.** Git packages travel as URL and commit and are cloned on
  arrival; imported ones are copied.
- **Agents.** `library-inventory` and `library-diff` as MCP tools.

## 8. Open questions

1. A time field on journal facts, so renames and removals can travel.
2. Projects by default, or opt-in (L1: opt-in)?
3. "Newest wins, the other kept" for something changed on both, or ask each time?
4. Both directions by default once pairing exists, or one way?
