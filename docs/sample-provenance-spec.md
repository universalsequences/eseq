# Sample Provenance — Sources, Captures, Derivations, Attributes, and Crates

Status: rev 4 (proposal), 2026-11-16. Supersedes `docs/sample-store-spec.md`
§7.1 and slice M6 ("source graph revival"). Everything else in that spec
stands: the index is derived, the facts are files, delivery (`sample_provenance`)
and credit are separate axes. This document redesigns the credit axis.

Rev 2: the record entity is generalised to a **source of open kind** (record,
gear, pack, …), a sample may have one source per kind, and typed per-sample
**attributes** (BPM, key, …) are added as a second general mechanism (§3.4,
§3.5). Open questions 1 and 2 of rev 1 are decided (§13).

Rev 3: the curated sample lists the app calls "packs" are redesigned as
**crates** (§3.6), and "pack" now means only a downloaded sample pack, a source
kind.

## 1. Why

The goal is to browse samples by the record they came from: cover art first,
then year, label, style. The intended inflow is digging on YouTube with the
crate-digger extension and having each recording arrive already attached to
where it came from.

The tables for this exist (`sources`, `source_refs`, `source_assets`,
`source_contributors`, `sample_origins`, `source_metadata_guesses`) but nothing
in the app reads them, and the only writer besides package ingest was a one-time
import from the old browser DAW. That schema was designed around an Ethereum
contract. Since nothing depends on it yet, this is the cheap moment to replace
it.

## 2. What the current data says

Measured 2026-11-16 on `.local/samples.db` (17,087 samples). The release
database under `~/Library/Application Support/com.universalsequences.eseq/`
holds only the 77 factory samples and none of this.

| `sources.kind` | sources | samples |
| --- | ---: | ---: |
| `unknown_media` | 11,345 | 11,345 |
| `youtube_video` | 637 | 1,462 |
| `discogs_release` | 298 | 934 |
| `local_file` | 19 | 19 |
| `package` | 2 | 76 |

Problems, each of which drives a decision in §3:

1. **`kind` mixes three questions.** `discogs_release` names a provider,
   `youtube_video` and `local_file` name a medium, `package` names a delivery
   channel, `unknown_media` names nothing. A source can be only one. Five
   `youtube_video` sources already carry a Discogs release ref: they are a
   video *of* a record and the model cannot say so.
2. **Absence is stored as rows.** Every `unknown_media` source belongs to
   exactly one sample and repeats that sample's title (834 are
   "Frozen Pattern 1"). 5,515 of them are samples tagged `Resampled`: things
   made inside the old DAW by freezing or resampling, recorded with a tag
   because there was nowhere else to put it.
3. **No structured fields.** A source is one title string
   ("Jere McAllister - What I Do"). No artist, year, label. `source_contributors`
   has 3 rows, all from the factory package. `source_metadata_guesses` is empty.
4. **Titles are damaged.** They were Solidity `bytes32`. Source titles are cut
   at 32 bytes, and 1,597 begin with a stray byte that equals the string's
   length in 1,591 cases. 1,371 sample titles are exactly 32 bytes, so
   truncated too.
5. **Not in the journal.** `samples.jsonl` records sample, tag, favourite, and
   title facts keyed by hash. Sources are autoincrement rows that exist only in
   the database, which the sample-store spec defines as disposable.
6. **Regions carry no source.** 1,549 `region` origins point at a parent sample
   and nothing else.
7. **Things that are not tags are stored as tags.** "Prophet 6 Module" (767
   samples) and "Boutique JU-06A" (607) name the instrument a sample was
   recorded from. There is no place for a tempo or a key at all: analysis
   results live in memory per loaded buffer and are never persisted.

8. **Curated lists are ad hoc.** The browser's "packs" (`sample-packs.json`,
   mirrored into `packs` / `pack_members`) are lists the user builds by hand:
   two exist, "set" with 53 samples and "randomshit" with 1. A pack is
   identified by its name, lives in a second fact file with its own format,
   has no image or notes, and cannot be shipped by a package.

What is worth keeping: 303 Discogs release ids, 637 YouTube video ids, the
sample links, and 297 cover-art rows. The covers do not depend on the retired
IPFS gateway: all 297 rows resolve to files on disk (262 distinct JPEGs, 3.1 MB,
`.local/sample-assets/<sha256>.jpg`), copied from `samplemgmt/coverArt` at
import time. They exist only in those two gitignored directories.

## 3. Model

```
sample ──▶ capture ──▶ source (record)
   ├─────▶ source, one per kind     (record / gear / pack / …)
   ├─────▶ parent sample            (derivation: region / resample / freeze)
   ├─────  attributes               (bpm, key, …: typed values)
   └─────◀ crates                   (lists the user puts it in)
```

Five things, five questions:

- **Source** — *what is it from?* A thing with its own identity, picture, and
  facts. Its `kind` says what sort of thing.
- **Capture** — *where did the audio reach me from?* A YouTube video, a file.
- **Derivation** — *what did I make it from?* A parent sample, inside eseq.
- **Attribute** — *what is true of this sound?* A typed value: 92 BPM, A minor.
- **Crate** — *what have I grouped it with?* A list the user curates.

Every link is optional. A sample with no source of a given kind is
**unsourced** for that kind, a real state the browser can filter on.

Choosing between the three ways to describe a sample:

| If it… | it is a… | Examples |
| --- | --- | --- |
| has a picture and facts of its own, shared by many samples | source kind | record, gear, pack |
| is a value you would sort or range-filter | attribute | bpm, key, root note |
| is neither | tag | "dusty", "kick", "breaks" |

### 3.1 Source kinds

`sources.kind` is an open string. Every kind shares a small common shape:
creator, title, year, a primary image, refs, credits, tags. Kinds differ in
which extra fields mean something and in how the common ones are labelled:

| kind | creator is the… | extra fields | image |
| --- | --- | --- | --- |
| `record` | artist | original year, label, catalog number, country, format | cover |
| `gear` | maker | — | product photo |
| `pack` | author | license | pack art |

`pack` means a sample pack that was downloaded or bought: a published thing a
sound came from, whose provenance should stick to its samples wherever they
end up. It is not a list the user makes; that is a crate (§3.6).

A kind is described by a small descriptor (field labels, which extras apply,
grid aspect). The descriptors live in one Rust table to start; an unknown kind
renders with the common shape only, so a package or a later feature can
introduce one without a schema change. Browsing is generic over kind: the
cover grid for records is the same view as a photo grid for gear.

A sample may link to **one source per kind**. A Prophet 6 one-shot from a
commercial pack has a `gear` source and a `pack` source. A break lifted from a
record and resampled through an SP-1200 has a `record` and a `gear`.

### 3.2 Resolution

For each kind, a sample's *effective source* is the first of:

1. its own link of that kind,
2. its capture's source, when that source is of that kind,
3. its parent sample's effective source of that kind (recursively).

Effective capture resolves the same way through the parent. So identifying one
video as a record labels every sample recorded from it, and every region cut
from those, with no copying. A direct link on a sample overrides the capture's,
which covers a mix or compilation video that spans many records.

The index materialises this as `sample_effective`, recomputed on any write that
can change it. The index is derived, so a materialised table costs nothing in
correctness.

### 3.3 Identity

Local integer ids never leave the machine (sample-store §2). Sources and
captures each carry a wire id:

- `user:<uuid>` minted locally,
- `pkg:author.name/<slug>` from a package manifest (existing convention).

External refs are the convergence key. Two statements that cite the same
identifying ref (`discogs/release/123`, `youtube/video/<id>`) are the same
entity and merge on ingest; the second wire id becomes an alias of the first.

### 3.4 Layered facts

Samples already keep one title per origin (`sample_titles`) and resolve by
precedence. Sources and attributes do the same, so a re-fetch or a re-analysis
never overwrites a hand edit, and a package uninstall retracts exactly what it
said.

Precedence, highest first: `user`, `pkg:*`, provider or detector
(`discogs`, `musicbrainz`, `detect:<method>`), `file` (read from a file's tags
or folder at import, §9), `legacy`. Resolution is per
field: the user can fix the year and still take the label from Discogs.

This replaces `source_metadata_guesses`. A provider's answer is a lower layer,
visible immediately and overridden by typing. Candidate *matches* (which
record is this video?) are a different thing and live in §8.

### 3.5 Attributes

An attribute is a named, typed value on a sample, stored per origin and
resolved by the same precedence. This is where automatic detection lands: a
detector writes `bpm = 92.1` under `detect:aubio` with a confidence; typing 92
writes the `user` layer and wins.

Each attribute has a definition: name, type, unit, and how it filters.

| name | type | filter | notes |
| --- | --- | --- | --- |
| `bpm` | number | range; also half/double time | |
| `key` | text, canonical ("Am", "F#") | chips; compatible-key lookup | |
| `root` | number, MIDI note | range | for pitched one-shots |
| `pc_set` | number, 12-bit pitch-class mask | contains / equals | the chord-search field from the sampledelica work |
| `duration_ms` | number | range | derived from the file |

Definitions live in one Rust table to start, like kind descriptors; the
storage is generic, so adding `loudness` or `brightness` later is a definition
and a detector, not a migration.

Attributes do **not** inherit through derivations. A region has its own key and
possibly its own tempo; copying the parent's would be wrong more often than
right. A definition may opt in later if one turns out to need it.

### 3.6 Crates

A crate is an ordered list of samples the user curates: a kit in progress, a
training set, "things to flip this week". It replaces the feature currently
called packs.

A crate is deliberately **not** a source kind, because the relationship is a
different one:

| | source | crate |
| --- | --- | --- |
| answers | where is this from? | what did I group together? |
| per sample | one per kind | any number |
| order | none | meaningful |
| regions of a member | inherit it | do not join |

What it shares with sources is the machinery: a stable wire id (so renaming is
a rename), an image and notes (so crates appear in the same grid as records
and gear), facts in the one journal, and an origin on membership (so a package
can ship a crate and uninstall retracts exactly its members).

A sample from a downloaded pack that the user drops into a crate keeps its
`pack` source; the two never compete.

## 4. Index schema

Replaces `sources`, `source_contributors`, `source_refs`, `source_assets`,
`sample_origins`, `source_metadata_guesses`, `package_sources`. Several new
tables reuse old names with new shapes, so the migration first renames the old
ones to `legacy_*`; §7 reads those and then drops them. Before renaming it
writes `samples.db.pre-provenance.bak`, because a build from before this change
cannot read regions or ingest packages once the tables have moved.

```sql
CREATE TABLE sources (             -- resolved row, rewritten from the layers
    id            INTEGER PRIMARY KEY,
    uid           TEXT NOT NULL UNIQUE,
    kind          TEXT NOT NULL,   -- open: 'record' | 'gear' | 'pack' | ...
    creator       TEXT,            -- display string: artist / maker / author
    creator_sort  TEXT,
    title         TEXT,
    year          INTEGER,         -- record: this pressing
    image_hash    TEXT,            -- primary image
    -- record extras
    original_year INTEGER,         -- first issue of the recording
    label         TEXT,
    catno         TEXT,
    country       TEXT,
    format        TEXT             -- 'LP', '12"', 'CD', ...
);
CREATE INDEX idx_sources_kind_year
    ON sources(kind, COALESCE(original_year, year));

CREATE TABLE source_layers (       -- one row per (source, origin), §3.4
    source_id INTEGER NOT NULL REFERENCES sources(id) ON DELETE CASCADE,
    origin    TEXT NOT NULL,
    creator TEXT, creator_sort TEXT, title TEXT, year INTEGER,
    original_year INTEGER, label TEXT, catno TEXT, country TEXT, format TEXT,
    extra     TEXT,                -- JSON, fields a future kind needs
    PRIMARY KEY (source_id, origin)
);

CREATE TABLE source_credits (
    source_id INTEGER NOT NULL REFERENCES sources(id) ON DELETE CASCADE,
    origin    TEXT NOT NULL,
    role      TEXT NOT NULL,       -- 'artist' | 'producer' | 'manufacturer' ...
    name      TEXT NOT NULL COLLATE NOCASE,
    position  INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (source_id, origin, role, name)
);

CREATE TABLE source_tags (         -- Discogs genres/styles, gear categories
    source_id INTEGER NOT NULL REFERENCES sources(id) ON DELETE CASCADE,
    origin    TEXT NOT NULL,
    facet     TEXT NOT NULL,       -- 'genre' | 'style' | 'category'
    name      TEXT NOT NULL COLLATE NOCASE,
    PRIMARY KEY (source_id, origin, facet, name)
);

CREATE TABLE source_refs (
    source_id   INTEGER NOT NULL REFERENCES sources(id) ON DELETE CASCADE,
    provider    TEXT NOT NULL,     -- 'discogs' | 'musicbrainz' | 'license' ...
    ref_kind    TEXT NOT NULL,     -- 'release' | 'master' | ...
    ref_value   TEXT NOT NULL,
    url         TEXT,
    identifying INTEGER NOT NULL DEFAULT 1,
    PRIMARY KEY (source_id, provider, ref_kind, ref_value)
);
CREATE UNIQUE INDEX idx_source_refs_identity
    ON source_refs(provider, ref_kind, ref_value) WHERE identifying = 1;

CREATE TABLE assets (              -- sample-assets/<sha256>.<ext>
    hash TEXT PRIMARY KEY, ext TEXT, mime_type TEXT, width INTEGER, height INTEGER
);
CREATE TABLE source_assets (
    source_id INTEGER NOT NULL REFERENCES sources(id) ON DELETE CASCADE,
    origin    TEXT NOT NULL,
    role      TEXT NOT NULL,       -- 'front' | 'back' | 'label' | 'other'
    hash      TEXT NOT NULL REFERENCES assets(hash),
    position  INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (source_id, origin, role, hash)
);

CREATE TABLE captures (
    id          INTEGER PRIMARY KEY,
    uid         TEXT NOT NULL UNIQUE,
    medium      TEXT NOT NULL,     -- 'youtube' | 'file' | 'web' | 'vinyl'
    ref         TEXT,              -- video id, absolute path, ...
    url         TEXT,
    title       TEXT,              -- the video or file title, verbatim
    uploader    TEXT,
    captured_at INTEGER,
    thumb_hash  TEXT REFERENCES assets(hash),
    source_id   INTEGER REFERENCES sources(id) ON DELETE SET NULL,
    track_title TEXT,
    track_pos   TEXT               -- 'A2', '7'
);
CREATE UNIQUE INDEX idx_captures_ref ON captures(medium, ref) WHERE ref IS NOT NULL;

CREATE TABLE sample_sources (      -- one per (origin, kind); user wins
    sample_id   INTEGER NOT NULL REFERENCES samples(id) ON DELETE CASCADE,
    origin      TEXT NOT NULL,
    kind        TEXT NOT NULL,
    source_id   INTEGER NOT NULL REFERENCES sources(id) ON DELETE CASCADE,
    track_title TEXT, track_pos TEXT,
    PRIMARY KEY (sample_id, origin, kind)
);

CREATE TABLE sample_captures (
    sample_id  INTEGER NOT NULL REFERENCES samples(id) ON DELETE CASCADE,
    origin     TEXT NOT NULL,
    capture_id INTEGER NOT NULL REFERENCES captures(id) ON DELETE CASCADE,
    start_ms   INTEGER,            -- position in the capture, when known
    end_ms     INTEGER,
    PRIMARY KEY (sample_id, origin)
);

CREATE TABLE sample_derivations (
    sample_id    INTEGER PRIMARY KEY REFERENCES samples(id) ON DELETE CASCADE,
    method       TEXT NOT NULL,    -- 'region' | 'resample' | 'freeze'
    parent_hash  TEXT,             -- null when the parent is unknown (legacy)
    parent_title TEXT,
    start_frame INTEGER, end_frame INTEGER, sample_rate INTEGER
);

CREATE TABLE sample_attrs (        -- §3.5
    sample_id  INTEGER NOT NULL REFERENCES samples(id) ON DELETE CASCADE,
    origin     TEXT NOT NULL,
    name       TEXT NOT NULL,
    num        REAL,
    text       TEXT,
    confidence REAL,
    PRIMARY KEY (sample_id, origin, name)
);
CREATE TABLE sample_attr_resolved (   -- derived: the winning layer
    sample_id INTEGER NOT NULL REFERENCES samples(id) ON DELETE CASCADE,
    name      TEXT NOT NULL,
    num REAL, text TEXT, origin TEXT NOT NULL,
    PRIMARY KEY (sample_id, name)
);
CREATE INDEX idx_attr_num  ON sample_attr_resolved(name, num);
CREATE INDEX idx_attr_text ON sample_attr_resolved(name, text);

CREATE TABLE sample_effective (    -- §3.2, derived
    sample_id INTEGER NOT NULL REFERENCES samples(id) ON DELETE CASCADE,
    kind      TEXT NOT NULL,       -- a source kind, or '' for the capture row
    source_id INTEGER, capture_id INTEGER,
    PRIMARY KEY (sample_id, kind)
);

CREATE TABLE crates (              -- §3.6; replaces packs / pack_members
    id         INTEGER PRIMARY KEY,
    uid        TEXT NOT NULL UNIQUE,
    name       TEXT NOT NULL COLLATE NOCASE,
    notes      TEXT,
    image_hash TEXT REFERENCES assets(hash),
    created_at INTEGER
);
CREATE TABLE crate_members (
    crate_id INTEGER NOT NULL REFERENCES crates(id) ON DELETE CASCADE,
    hash     TEXT NOT NULL,        -- by hash: a member may not be in the store
    origin   TEXT NOT NULL,
    position INTEGER NOT NULL,
    PRIMARY KEY (crate_id, hash)
);
CREATE INDEX idx_crate_members_hash ON crate_members(hash);

CREATE TABLE provenance_uid_aliases (  -- a wire id that converged, §3.3
    uid TEXT NOT NULL, entity TEXT NOT NULL,   -- 'source' | 'capture'
    target_id INTEGER NOT NULL,
    PRIMARY KEY (entity, uid)
);

CREATE TABLE sample_aliases (      -- old identities, outside the model
    sample_id INTEGER NOT NULL REFERENCES samples(id) ON DELETE CASCADE,
    scheme    TEXT NOT NULL,       -- 'ipfs' for now
    value     TEXT NOT NULL,
    PRIMARY KEY (scheme, value)
);
```

Notes:

- **Which refs identify.** As built, only a Discogs or MusicBrainz `release`
  ref is identifying. Everything else (a license, a master, a repository
  revision) is shared by many sources and never merges them. The old schema
  made every ref globally unique, which would have welded together any two
  sources under the same license.
- **A source lives while someone describes or uses it.** Retracting an origin
  (a package uninstall) deletes a source only when no layer, sample link, or
  capture still refers to it.
- **One wide table, not a table per kind.** The record extras are nullable
  columns because they are what gets sorted and range-filtered. Anything a
  future kind needs goes in `extra` until it earns a column.
- **Master versus release.** A Discogs master is shared by many pressings, so
  it is stored as a non-identifying ref and feeds `original_year`. Browsing by
  year uses `COALESCE(original_year, year)`: a break lifted from a 1986
  compilation of 1973 recordings should be findable under either, and the
  per-sample `track_title` leaves room to credit the original later.
- **No tracks table.** Track is two text fields on the capture or the sample
  link. Promote it only when something needs to query it.
- **`sample_derivations` takes over regions.** Today a region is a
  `sample_origins` row with the `RegionOrigin` JSON in `notes`. Same fields,
  real columns.
- **Source tags are not sample tags.** They belong to the source and reach
  samples through `sample_effective` at query time. Sample tags stay the user's
  opinions (sample-store §7.2).

## 5. Facts of record

### 5.1 The journal

`samples.jsonl` gains facts. `UserFact` already has an `Unknown` catch-all, so
older builds skip them.

```jsonl
{"kind":"source","id":"user:6f1c…","source_kind":"record","fields":{"creator":"Lyn Collins","title":"Think (About It)","year":1972,"label":"People"},"refs":[{"provider":"discogs","ref_kind":"release","ref_value":"1020991"}],"assets":[{"role":"front","hash":"4587261d…"}]}
{"kind":"capture","id":"user:a0b2…","medium":"youtube","ref":"_R00LH6-kUU","url":"https://…","title":"…","uploader":"…","source":"user:6f1c…"}
{"kind":"set_capture","hash":"7cb19a0c…","capture":"user:a0b2…","start_ms":61200}
{"kind":"set_source","hash":"7cb19a0c…","source_kind":"gear","source":"user:91d4…"}
{"kind":"set_attr","hash":"7cb19a0c…","name":"bpm","num":92}
{"kind":"merge_source","from":"user:…","into":"user:…"}
{"kind":"alias","hash":"7cb19a0c…","scheme":"ipfs","value":"QmPwwe…"}
{"kind":"crate","id":"user:c3e0…","name":"break snares","notes":null,"image":null}
{"kind":"crate_add","crate":"user:c3e0…","hashes":["96d9a771…","cb700731…"]}
{"kind":"crate_remove","crate":"user:c3e0…","hashes":["cb700731…"]}
{"kind":"crate_order","crate":"user:c3e0…","hashes":["…","…"]}
{"kind":"crate_delete","crate":"user:c3e0…"}
```

`source` and `capture` are upserts into the `user` layer; a field set to `null`
clears the user's value and lets a lower layer show through. `set_source` and
`set_capture` with a null target clear the link. The existing `region` payload
on the `sample` fact stays as is and populates `sample_derivations`.

### 5.2 Packages

The `{"kind":"source", …}` manifest line from sample-store §5.2 keeps its name
and maps onto a source with origin `pkg:<name>`: `release_title` becomes
`title`, `contributors` become credits, `refs` and `assets` carry over, and a
missing `source_kind` defaults to `pack`. The factory sample pack's two sources
become `pack` sources. Manifests may also carry `capture`, `set_source`, and
`set_attr` lines in the journal's shape.

### 5.3 Provider responses

Raw responses are kept verbatim as files beside the database:

```
provider-cache/discogs/release/1020991.json
provider-cache/discogs/master/45526.json
provider-cache/youtube/oembed/_R00LH6-kUU.json
```

Rebuilding the index re-derives the provider layers from these with no network.
Adding a field later (tracklist, credits) is a re-parse, not a re-fetch.

### 5.4 Detected attributes

Detection is recomputable but expensive across 17,000 samples, so results are
cached in `analysis.jsonl` beside the database, one line per
`(hash, name, method)`. It is a cache: deleting it loses nothing but time. User
values are journal facts (§5.1) and never live here.

### 5.5 Assets

`sample-assets/<sha256>.<ext>`, named by the hash of the stored bytes, so
unlike the sample store these are self-verifying. Grid thumbnails are a derived
cache (`sample-assets/thumbs/<hash>-256.jpg`), regenerated on demand.

## 6. Promoting a tag

Existing libraries already hold source-shaped and attribute-shaped information
as tags. A **promote** action turns one tag into a source or an attribute for
every sample that carries it:

- "Prophet 6 Module" → create a `gear` source, link all 767 samples.
- a tag like "120bpm" → `set_attr bpm 120`.

It is a user action on one tag at a time, never automatic: the same tag list
contains "IAC Driver Bus 1" (417 samples), which is a MIDI port name. Promotion
writes journal facts and leaves the tag in place unless the user asks to remove
it.

## 7. Legacy conversion

A one-shot binary beside `import_regions`, run against the `legacy_*` tables
before they are dropped. It appends journal facts; it does not write the new
tables directly, so the result survives an index rebuild.

| Legacy row | Becomes |
| --- | --- |
| `discogs_release` (298) | `source` fact, kind `record`, Discogs ref, cover asset, title in the `legacy` layer |
| `youtube_video` (637) | `capture` fact, medium `youtube`; the 5 with a Discogs ref also get a `record` source and the link |
| `local_file` (19) | `capture` fact, medium `file` |
| `unknown_media` (11,345) | nothing |
| `unknown_media` + tag `Resampled` (5,515) | derivation, parent unknown: `freeze` when titled "Frozen Pattern …", else `resample` |
| `package` (2) | nothing; package ingest regenerates them |
| `legacy_ipfs` refs (13,741) | `alias` fact, scheme `ipfs` |

| `sample-packs.json` (2 packs, 54 members) | `crate` and `crate_add` facts; the file is kept as a `.bak` and no longer read |

The `Resampled` tag stays on its samples (decided, §13).

Repairs:

- Strip the leading length byte from the 1,591 titles where it matches. It is
  mechanical and verifiable.
- Truncation is not repaired here. For sources and captures the provider fetch
  (§8) supplies the full title in a higher layer. The 1,371 truncated *sample*
  titles have no other source and stay as they are.
- The 523 thumbnails in `samplemgmt/youtubeThumbs` are 120x90. Import them only
  as a fallback for videos that no longer resolve.

## 8. Enrichment

A command-line pass first, in-app later. Network access is opt-in and gated on
a token in the environment, following `JEV_API_KEY`.

- **Discogs, by id.** `GET /releases/{id}` fills creator, title, year, label,
  catalog number, country, format, genres, styles, images, and the master id;
  `GET /masters/{id}` fills `original_year`. For the 303 legacy refs this is an
  exact lookup with no matching. Requests are rate limited and images need
  authentication; confirm both limits against current Discogs documentation
  when building this.
- **YouTube, by id.** The oEmbed endpoint returns the full title, uploader, and
  a thumbnail without a key.
- **MusicBrainz + Cover Art Archive.** Fallback only. Open data, no key,
  weaker on the obscure pressings this library is made of.
- **Matching an unidentified capture.** Parse the video title, search Discogs,
  and store ranked candidates in a derived `capture_candidates` table. The
  browser offers them; accepting one writes a `capture` fact with the source
  link. Nothing is applied automatically.
- **Detectors.** BPM and onsets already exist in `analysis.rs` but only for
  loaded buffers. A batch pass writes `detect:*` attribute layers (§5.4). Key
  and chord detection come from the sampledelica pipeline
  (`tools/sampledelica-scan/SPEC.md`), which already produces `pc_set`.

## 9. Import

There is one import path, and it is the one that exists: drag files or folders
onto the window, or **File > Import Samples…**, and confirm in the Import
dialog. What changes is that each dropped folder is first shown to a list of
**recognizers**. A recognizer looks at a folder and, if it understands it,
returns an *import plan*: which files to ingest, and the facts it proposes for
them in the journal's own shape (§5.1). Every recognizer produces the same
thing, so the dialog, the dedupe, and the write path are shared, and a new
inflow is a new recognizer and nothing else.

### 9.1 Recognizers

Tried in order; the first that claims a folder wins, and the dialog lets the
user switch to another or to "plain files".

| Recognizer | Claims a folder when… | Proposes |
| --- | --- | --- |
| **manifest** | it holds a crate-digger `manifest.json`, or a package `samples.jsonl` | exactly what the manifest says |
| **record** | the audio files carry album tags, or there are few long files beside one image | one `record` source; track title and position per file |
| **pack** | many short files, nested category folders | one `pack` source; folder names as tags (sample-store §5.3) |
| **plain** | always | nothing; today's behaviour |

The record-versus-pack call is a heuristic and only pre-selects the choice.

**Crate-digger manifest.** Per dig it carries `title`, `channel`, `url`,
`videoId`, `startedAt`, `stoppedAt`, `durationMs`, `audioFile`,
`thumbnailFile`. The plan: ingest the audio, upsert a `youtube` capture by
video id (so twenty digs from one video share one capture), store the thumbnail
as its asset, write `set_capture`. The session is offered as a new crate named
for its date, ticked by default: a digging session is already a list.

**Record folder.** Sources of evidence, best first: embedded tags (album,
album artist, date, label, track number, and MusicBrainz ids when a tagger has
been over the files); an image named `cover`, `folder`, or `front`, else the
only image present, else embedded art; and last the folder name parsed as
"Artist - Album (Year)". The files link straight to the source with their
track fields. No capture is created: a path under Downloads is not worth
remembering.

Full-length tracks imported this way are ordinary samples. Chopping them
produces regions, which inherit the record (§3.2), so the originals stay whole
and the annotations sit on top, as the sampledelica work wants.

### 9.2 The dialog

The Import dialog gains a **From** panel per folder: the proposed source as a
card (image, creator, title, year, kind), editable in place.

- **Match before create.** If the plan's source converges with one already in
  the library, by identifying ref or by the same creator, title, and year, the
  card says so and the import links to the existing source. Importing side B a
  month after side A lands on the same record.
- **Look up.** With a Discogs token present, a button searches for the card's
  creator and title and offers candidates (§8). Without one the card is still
  importable as it stands.
- **What was typed versus what was read.** Values a recognizer read are written
  in a `file` layer; only fields the user actually edits go in the `user`
  layer. So a later Discogs fetch can correct a sloppy tag but never something
  typed. Precedence becomes `user`, `pkg:*`, provider, `file`, `legacy`.

### 9.3 Crate-digger exports as they are

Measured 2026-11-16 over the 24 exports in `~/Downloads`. The current
extension's output imports as is: the newest (`crate-mwjfj2hr`) has its
manifest, three 16-bit 48 kHz stereo WAVs, and three 1280x720 thumbnails.
20 of 24 exports have a manifest and WAV audio; the two oldest hold `.webm`
and no manifest and are not worth supporting.

What the importer must tolerate:

- **Missing files.** Of 124 digs listed in manifests, 32 have no audio file
  (across 4 exports, two of which hold no audio at all) and 3 have no
  thumbnail. Whether files were dropped at export or moved afterwards is
  unknown. Import the digs that are complete, list the rest, and fall back to
  fetching the thumbnail by video id.
- **Repeated thumbnails.** Every dig from one video carries its own copy of the
  same image. Assets are keyed by content hash, so it is stored once.
- **Repeated videos.** The 124 digs come from 58 videos; the capture is
  upserted by video id.

As built (2026-11-16): the importer reads `videoStart` and `videoEnd`, the
player's position in seconds, from each dig when present, and the extension
writes them (uncommitted change in the crate-digger checkout). Exports from
before that have neither and import with no position.

The reasoning for that change: store the player's `currentTime` at
start and stop. `startedAt` is wall-clock time, so the position inside the
video is lost today; with it `start_ms`/`end_ms` are real and "open the video
at this point" works. Exporting a single zip per session would make an export
all-or-nothing and is optional.

### 9.4 Later

- **Inbox.** Watch a chosen folder for new crate-digger exports and surface
  them as a badge on the Samples tab; one click opens the Import dialog.
- **Direct send.** The extension posts a dig to a running eseq over localhost,
  skipping Downloads. Same plan format, different transport. Worth doing only
  after the file route is solid, since it must still work when eseq is closed.

## 10. Read surface

- `SampleRow` gains an optional summary per effective source (uid, kind,
  creator, title, year, image hash) and its resolved attributes.
- Browser filters, alongside the existing `sample/<hash>`: `crate/<uid>`
  (replacing `pack/<name>`), `source/<uid>`, `capture/<uid>`, `unsourced/<kind>`, `made/<method>`,
  `year/<from>..<to>`, `label/<name>`, `style/<name>`, and
  `attr/<name>/<value or range>`.
- A source listing per kind for the grid: resolved fields plus sample count,
  sortable by year, creator, date added. Crates list in the same shape.

## 11. Naming

"Origin" currently means three things: `sample_provenance.origin` (which tier
delivered the file), `sample_origins` (lineage), and the browser's `origins`
filter list (pack and parent-sample filters). After this change:

- **delivery** — tier or package that put the file on this machine. Rename
  `sample_provenance` to `sample_delivery`.
- **source / capture** — this spec.
- **derivation** — parent sample.
- **origin** — only the layer a fact came from (`user`, `pkg:*`, `discogs`, …).
- The browser's list becomes `filters`.
- **pack** — only a downloaded sample pack (a source kind). The curated lists
  become **crates** everywhere a user or a script can see the word.

The rename touches Rust and Lisp and changes no behaviour; it is the last
slice and can be dropped.

## 12. Slices

1. **Schema and journal.** Rename old tables to `legacy_*`; new tables, new
   facts, layer resolution, `sample_effective`; regions moved to
   `sample_derivations`; package ingest moved onto the new tables.
2. **Legacy conversion.** The §7 binary; back up `.local/samples.db` and
   `.local/sample-assets` first; then drop `legacy_*`.
3. **Read surface.** §10, plus the source line and cover in the preview strip.
4. **Set source.** Pick or create a source of a chosen kind for the selected
   samples, with an image from a file.
5. **Source grid** in the Samples tab, generic over kind; records first.
6. **Discogs and YouTube enrichment by id** (§8), with the provider cache.
7. **Import recognizers** (§9): the plan format and the From panel first,
   then manifest, record, and pack recognizers in that order.
8. **Attributes.** `sample_attrs`, `set_attr`, the definitions table, range
   and chip filters, and a batch BPM detector as the first writer.
9. **Promote tag** (§6), which gives gear its first real data.
10. **Crates** (§3.6). Tables, journal facts, conversion of
    `sample-packs.json`, and the rename. The rename is wider than the browser:
    the `seq-sample-packs` / `seq-sample-new-pack` natives, `browser.lisp`,
    `sample-region.lisp`, the plugin's `app_natives.rs`,
    `tools/sample-packs/export_pack.py`, and `tools/modal/train/dataset.py`
    all name a pack. Independent of slices 2 to 9.
11. **Candidate matching** for unidentified captures; year, label, and style
    facets.
12. **Naming** (§11).

Slices 1 to 3 make the existing 2,400 sourced samples browsable by cover. 4 and
5 are the minimum the feature was asked for. Slice 8 is independent of 2 to 7
and can move earlier if detection becomes the priority.

## 13. Decisions and open questions

Decided 2026-11-16:

- **The `Resampled` tag stays.** Conversion adds the derivation and leaves the
  tag alone.
- **Legacy IPFS ids are kept** in `sample_aliases` (scheme `ipfs`), outside the
  provenance model.
- **Gear is a source kind**, and kinds are open (§3.1).
- **Curated lists are crates; "pack" is a downloaded sample pack** (§3.6).

Open:

1. **Where the developer library lives.** All of this data is in the repo's
   `.local/`, not in Application Support. Whether the release app should ever
   see it is a separate decision, but the conversion needs to know which
   journal it is writing to.
2. **Who may define kinds and attributes.** Both start as Rust tables. Letting
   a package or `init.lisp` register one is plausible and deliberately not
   designed here.
3. **Key representation.** One canonical text value ("Am") is enough for chips
   and compatible-key lookup. If modes beyond major and minor matter, it wants
   a root plus a mode instead.
