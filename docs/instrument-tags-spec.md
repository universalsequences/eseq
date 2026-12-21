# Instrument and preset tags — spec rev 2

Status: BUILT 2026-12-19 (epic eseq-o5im7). Code: `crates/sequencer/src/instrument_tags/`
(vocabulary, effective tags, overlay, query), Instruments-tab accordions in
`content/ui/browser.lisp`, natives in `crates/sequencer/src/ui/natives.rs`,
agent tools in `content/ui/agent-tools.lisp`, CLI in `crates/sequencer/src/bin/eseq.rs`.

## 1. Problem

Agents that drive music-making need to answer "which instruments and presets
fit this request?" without reading `dsp.lisp`. A request like *"make a cool
physical-modeled perc rhythm"* needs two facts at once: the instrument's
**synthesis method** (physical model) and the preset's **role** (perc).

Folders cannot carry both. Today `Drums/PM Tabla` and `Drums/PM Bongos` live
under `Drums` while `Physical Models/PM Bonang` lives under `Physical Models`;
the `PM` name prefix is a tag stuck in the filename. A folder is one answer to
one question; tags are many answers to many questions.

Current state:

- `instrument.json` (`InstrumentMetadataFile`,
  `crates/sequencer/src/lisp_host/dgen/instrument_storage.rs`) has `version`,
  `run_mode`, `voice_controls`, release manifest, `deprecated`, `replaced_by`.
  No tags, no description.
- `.presets` entries (`InstrumentPreset`, same file) have `id`, `name`,
  `base_note_offset`, `params`, `key_locks`. No tags.
- Precedents already in the codebase:
  - Samples derive tags from their folder path (`path_tags`,
    `crates/sequencer/src/sample_manifest.rs`).
  - Packages ship manifest tags with a user overlay of added/removed tags
    (`crates/sequencer/src/ui/package_tags.rs`, `package_tags.json`).

## 2. Model

**Folders are location. Tags are meaning.** A folder decides where an item
sits in the browser tree; it also contributes implicit `folder:<slug>` tags
(`Physical Models/` → `folder:physical-models`), but nothing else reads folder
structure for semantics. The browser accordions leave `folder:` tags out (the
tree already shows folders); agents see them.

Effective tags of a preset:

```
effective(preset) = folder_tags(instrument path)
                  ∪ instrument.tags
                  ∪ preset.tags
                  − user_overlay.removed
                  ∪ user_overlay.added
```

Effective tags of an instrument (for instrument-level queries) are the same
without the preset term. Tags normalize through the existing `normalize_tags`
(lowercase, trimmed, deduplicated, order-preserving).

### 2.1 Two layers, by what does not change

| Layer | Lives in | Describes | Examples |
|---|---|---|---|
| Instrument | `instrument.json` `tags` | what the engine **is**; constant across presets | `synthesis:physical-model`, `synthesis:fm`, `pitched`, `mono` |
| Preset | `.presets` entry `tags` | what this patch **sounds like / is for** | `role:perc`, `role:bass`, `character:metallic` |
| Folder | path segments | coarse home | `drums`, `synths` |
| User | overlay JSON in `user_data_root` | personal additions/hides | anything |

A preset may also carry a `synthesis:` tag when one engine spans methods
(e.g. a hybrid engine whose preset leans entirely sampled), but the default
is that synthesis lives on the instrument.

## 3. Vocabulary

Faceted, `facet:value`. Factory content uses only the closed vocabulary
below; the `eseq instrument check` command rejects unknown factory facets or
values. User overlay tags are free-form and may be bare (no facet).

The closed list is what lets an agent query reliably: it can be handed the
whole vocabulary in a prompt and never guess spellings.

### 3.1 `role:` (preset) — Ableton-style sound categories

`role:bass` `role:lead` `role:pad` `role:keys` `role:pluck` `role:mallet`
`role:strings` `role:brass` `role:wind` `role:voice` `role:texture`
`role:fx` `role:drone` `role:arp` `role:chord` `role:sequence`
Drum roles: `role:kick` `role:snare` `role:clap` `role:hat` `role:cymbal`
`role:tom` `role:perc` `role:kit`.

`role:perc` is the umbrella for unpitched/short percussive hits that are not
one of the specific drum roles; specific drum roles **imply** `role:perc` at
query time (§5) so "perc" finds kicks and hats too.

### 3.2 `synthesis:` (instrument)

`physical-model` `modal` `waveguide` `fm` `subtractive` `virtual-analog`
`wavetable` `additive` `granular` `sample` `neural` `noise` `chaotic`
`phase-distortion`. The list lives in
`crates/sequencer/src/instrument_tags/vocabulary.rs`; a test
(`factory_content_uses_only_the_closed_vocabulary`) holds factory content to it.

### 3.3 `character:` (preset, optional)

`bright` `dark` `warm` `metallic` `wooden` `glassy` `gritty` `clean`
`airy` `punchy` `soft` `evolving` `static` `lofi` `acoustic` `electronic`.

### 3.4 Unfaceted capability tags (instrument)

`pitched` / `unpitched`, `mono` / `poly`, and `generative` for devices that
make their own note patterns (`Sequencers/*`). Rev 2 ships these hand-set by
the bootstrap pass (§6); render-based derivation is still open.

### 3.5 Implications

A small table, applied at query time only (never written back):

- `role:{kick,snare,clap,hat,cymbal,tom}` → `role:perc`
- `synthesis:{modal,waveguide}` → `synthesis:physical-model`

## 4. Schema changes

`instrument.json`:

```json
{
  "version": 1,
  "run_mode": "instrument",
  "description": "Two-head tabla model; strike position and damping shape the pitch bend.",
  "tags": ["synthesis:physical-model", "unpitched", "poly"]
}
```

`.presets` entry:

```json
{ "id": "init", "name": "Dayan Ge", "tags": ["role:perc", "character:wooden"], ... }
```

Both fields `#[serde(default, skip_serializing_if = "...is_empty")]`, so
untagged content round-trips byte-identical. `description` is one sentence,
written for an agent: what knobs matter and what the engine is good at. Tags
find candidates; the description lets the agent choose among them.

User overlay: `instrument_tags::TagOverlayStore` (`added` / `removed`, the
package overlay's shape) in `instrument_tags.json` under `user_data_root`,
keyed by tier-qualified instrument id (`factory:Drums/PM Tabla`) or
`<instrument id>#<preset name>`. It lives in the `sequencer` library (not the
UI crate) so the CLI and agents share it. Re-saving a preset keeps its tags.

## 5. Query surface (built)

- `instrument_tags::{catalog, find, format_hits, tag_counts}`.
- Agent tools `find_sounds` (all/any/exclude/text/limit; doc embeds the
  vocabulary) and `add_sound_track` in `content/ui/agent-tools.lisp`, shared by
  the in-app agent and `metal_seq mcp`; natives `seq-find-sounds`,
  `seq-sound-tag-vocabulary`.
- CLI `eseq instruments find [--all T] [--any T] [--exclude T] [--text W]
  [--limit N] [--json]` and `eseq instruments tags` (vocabulary + counts).
- Browser: Role / Synthesis / Character / Tags accordions above the
  Instruments tree, styled like the Samples tab's. `seq-instrument-tag-facets`
  counts each tag against the current selection and drops tags that would
  match nothing, so chips narrow as filters stack; a cyan results bar shows
  the match count and Clear. The tree (`seq-saved-instrument-tree` arg 7)
  keeps only presets carrying every selected tag and expands; builtins and
  project engines hide while a tag filter is on. Right-click an instrument or
  preset: Add Tag… (vocabulary suggestions) / Remove Tag: x.
- `eseq instrument check` fails on unknown vocabulary and warns on a missing
  `synthesis:` tag, description or preset `role:`.

### Original design notes

One query function used by every consumer:

```
find_presets(all: &[Tag], any: &[Tag], exclude: &[Tag]) -> Vec<PresetHit>
PresetHit { instrument_id, preset_id, name, effective_tags, description }
```

Implications (§3.5) expand the *stored* tags before matching, so
`all = [synthesis:physical-model, role:perc]` matches a modal snare preset.

Consumers:

1. **Agent tool** `find_sounds` in `crates/sequencer/src/agent/tools.rs`,
   plus the vocabulary in the tool description. Returns hits with
   descriptions, capped (e.g. 40) with a count of the rest.
2. **CLI** `eseq instruments find --tag role:perc --tag synthesis:physical-model`
   so users' own coding agents (authoring kit) get the same answer.
3. **Browser** tag filter chips over the instrument tree, reusing the package
   browser's tag UI where possible. Folder tree still renders; the filter
   prunes leaves and presets.
4. **Lisp** native `(instrument-find :all '(...))` for packages and scripted
   agents.

## 6. Bootstrapping factory tags

About 90 `.presets` files and the instrument folders are untagged.

1. **Derive what is computable.** `pitched`/`unpitched`: render C3 and C5
   with the default preset and compare pitch (the audition tooling already
   renders). `mono`/`poly` from voice config.
2. **Agent proposal pass.** For each instrument, an agent reads `dsp.lisp`
   and `ui.lisp`, renders each preset, and proposes `synthesis:` tags,
   a `description`, and per-preset `role:`/`character:` tags. Output is a
   reviewable diff to the JSON files, not a direct write.
3. **Human review** of the diff, instrument family by family.
4. **Guard**: `eseq instrument check` warns on a factory instrument with no
   `synthesis:` tag or a preset with no `role:` tag, and errors on
   unknown facet values.

Folder-derived tags cover everything from day one, so the system is useful
before step 2 finishes.

## 7. Non-goals

- Renaming or restructuring folders. Optional cleanup (e.g. dropping the
  `PM` prefix) can follow once tags carry that meaning.
- Tagging effects and MIDI processes. Same model applies later
  (`role:` becomes e.g. `fx:reverb`); out of scope for rev 1.
- Embedding-based "sounds like" search. Tags are the structured layer; audio
  similarity can sit beside them later.

## 8. Slices (all built in rev 2; open follow-ups below)

Open: render-based `pitched` detection and `mono`/`poly` from voice config;
human review of the bootstrap tags (Digi Syn and Heat presets were tagged
from names by keyword rules and are the roughest); tags for effects.


1. Schema: `tags` + `description` on `InstrumentMetadataFile`, `tags` on
   `InstrumentPreset`; round-trip tests; vocabulary module + `check` validation.
2. Effective-tag resolution: folder tags + instrument + preset + overlay +
   implications; `find_presets`; unit tests.
3. Agent tool `find_sounds` and `eseq instruments find` CLI.
4. Browser tag filter chips + user add/hide via context menu.
5. Bootstrap: computed `pitched`/`mono`, agent proposal pass, reviewed
   factory tag commit.
