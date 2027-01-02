# Agent tools over MCP

`metal_seq mcp` serves eseq's agent tools over the Model Context Protocol
(JSON-RPC 2.0 on stdio). Any MCP client can use them: Claude Code, Codex, or
the in-app agent that will call the same registry (epic eseq-maxc). The first
goal is authoring custom sequencer packages without reading Rust.

## Run it

```sh
cargo build -p sequencer --bin metal_seq
claude mcp add eseq -- "$PWD/target/debug/metal_seq" mcp
```

The server boots one headless app (the `metal_seq capture` boot: engine,
four empty sampler tracks Kick/Snare/Hat/Perc, UI runtime, editor) and keeps
it for the session, so definitions, instances and buffers persist between
calls. `--project SAVED_PROJECT_JSON` starts from a saved project instead, and
`--attach` also reaches the eseq you have open (see below).
Boot takes about 9 s in a debug build. macOS only: rendering uses the Metal
capture path.

To test without a client, script the calls:

```sh
ESEQ_CONFIG_DIR=/tmp/eseq-mcp-cfg python3 crates/sequencer/tools/mcp_session.py \
  target/debug/metal_seq calls.json /tmp/eseq-mcp-out
```

## Tools

| Tool | What it does |
|---|---|
| `guide` | An authoring guide: `sequencer`, `eseqlisp`, `instrument`, `effect` |
| `apropos` | Names containing every query word, with signature and first doc line |
| `describe` | One name's signature and docs; a kind's fields |
| `list_modules` | Module names on the load path |
| `search_source` | Grep over every loaded module: matching lines with module, line and the definition around them |
| `outline` | A module's top-level forms: lines, head, name, first doc line |
| `form_source` | The exact text of the forms defining a name |
| `create_module` | A new Local module (`a/b.lisp` under Local packages), imported |
| `define_form` | Replace or append one top-level form, write the file, reload |
| `write_module` | Replace a whole module file and reload it (same restore-on-failure rule) |
| `eval` | Evaluate forms; for questions and experiments, nothing is saved |
| `new_instance` | Create an instance of a kind; returns its buffer |
| `simulate` | Run an instance's tick for N bars headlessly; list its hits or the tick that threw |
| `capture` | Render a buffer (or a keyed subtree) to PNG, with a layout report; `click` a keyed widget and type `keys` first to operate the panel |
| `dgen_docs` | DGenLisp operators, special forms, @attributes and example patches from the compiler's API catalog (`apropos`/`describe` only know eseqlisp) |
| `dgen_values` | What DGenLisp defs in a dsp.lisp come to at given param values: constant arithmetic, `gswitch`, `iota` and math, vectors element-wise; defs reading a signal are reported as varying |
| `view_state` | The reactive state a drawn buffer reads: kind fields grouped across instances (`track.in-selection across 4 track instances: false, except track[1] true`) and other fields, with values and docs |

Rules the tools hold:

- **The file is the truth.** Definitions persist only through
  `define_form` / `create_module`, which write the file and reload it from
  disk. A failed reload restores the file and returns the errors, so live
  code never drifts from source. `eval` is scratch.
- **Read by form, not by line.** `outline` then `form_source`; `define_form`
  matches the existing form by the name it defines (a name defined twice is
  an error, not a guess). Forms with no name (`bind-key`) always append.
- **Only user tiers are writable**: Local modules and installed packages.
- **Every call answers.** Failures come back as `isError` results carrying
  the Lisp errors printed while the call ran (stdout belongs to the
  protocol; everything the app prints is captured per call).
- **Check what a tick plays.** `simulate` runs the instance's tick through
  the scheduler's generator runtime against a copy of its document in the
  selected scene, from a fresh RNG and clock as on Play, merges and routes
  the hits as the scheduler does (accents, rack pads), and lists them by bar
  and sixteenth. It runs on a throwaway state, so nothing a tick writes
  reaches the session; reads of other tracks' patterns see an empty project.
  Downstream processes, groove/swing, `chan-get` values and track harmony
  are not modelled.
- **Views that throw are reported.** A view or effect that throws while a
  call runs is appended to that call's result ("Render errors"), since the
  editor otherwise keeps the last good tree and says nothing.
- **Look at UI as data too.** `capture` lists every keyed widget's pixel
  rectangle with `clipped`, `offscreen` and `zero-size` problems, and
  overlapping siblings in stacks and grids.

## Attaching to your running eseq

By default every tool acts on the server's own headless app, which you never
see. `--attach` also connects the server to the eseq you have open, so an
outside agent can look at and change what is on your screen:

```sh
claude mcp add eseq -- "$PWD/target/debug/metal_seq" mcp --attach
```

First turn the endpoint on in the running app: set
`eseq.agent-pane/live-endpoint` (Customize, or `(setopt
eseq.agent-pane/live-endpoint true)`). Nothing listens until you do. The
app then opens a Unix socket, `<pid>.sock` in a folder that is private to
your user: `eseq-live` in `$XDG_RUNTIME_DIR` on Linux when that is set, else
`eseq-live-<uid>` in the temporary directory (mode 0700; the
socket is 0600), and shows its path in the status line. With more than one
eseq running, name one with `--pid PID`. The server fails at start when it
finds no endpoint, and a call made after the app quits says so; restart the
server to attach again.

With `--attach` the tools split three ways:

- **On your running app**, over the socket: the agent pane's live tools
  (`look`, `what_draws_live`, `read_buffer`, `view_state_live`,
  `dgen_values_live`, `try`, `keep_tried`, `edit_dsp`, `read_patch`,
  `edit_patch`, `read_ui`, `edit_ui`) and its project tools (`list_mixer`,
  `effect_params`, `set_volume`, `read_pattern`, `write_pattern`, …). They
  The project tools are held to the reach you set in the agent pane, as the
  pane's agent is. The tools that run code in the app or edit what is open
  in it (`try`, `keep_tried`, `edit_dsp`, `edit_patch`, `edit_ui`) are
  refused while the pane is set to suggest only. Above that they are not
  bounded by reach: `try` evaluates any Lisp, so an agent you let attach at
  Mix or higher can change anything in the app, and `keep_tried` writes your
  `init.lisp` without a click.
  The app's Lisp agent tools run there too: `track_names`, `find_sounds`,
  `add_sound_track`, `set_tempo`, `module_kinds`, `add_module`, and any a
  package adds with `define-agent-tool` (see below). The server asks the app
  for them each time the client lists tools, and a tool the app has replaces
  the headless one of the same name.
- **In the server**: `render_mix` asks the app to write the project out and
  runs the render itself, so a long render never holds the app;
  `render_bands`, `analyze_audio` and `compare_audio` run there too. Its
  renders go under `agent/attach-renders/<server pid>` in eseq's user data
  folder and are not listed in the pane.
- **On the headless app**, as without `--attach`: every tool in the table
  above.

The server refuses to attach when the socket folder is not a real folder
that only you can use, and the app refuses to open its socket in one: on a
shared `/tmp` another user could have made it. `render_mix` and
`render_bands` are not served over the socket itself; the server asks for
`project_snapshot` and renders in its own folder.

The socket speaks one JSON line per call: `{id, client, tool, input}` in,
`{id, result}` out (`result` is `{content, is_error}`), or `{id, error}` for
a line that is not a call. `client` is the MCP client's name, and the app
keeps each client's work apart under it:

- `try` evaluates as `user.try.<client>` (the name lowercased, anything but
  letters and digits turned to hyphens), so two agents trying a form with the
  same name do not overwrite each other or the pane's own agent.
- The agent pane draws one card per outside client for the forms it is
  trying, with the same View, Keep and Revert as the pane's own. Keep moves
  only that client's forms into `init.lisp`; Revert drops only them. Until
  then they are saved in `agent/try-<client>.lisp`, beside `try.lisp`.
- Mixer edits are listed in the pane per client, next to the pane's own.

Project edits do not carry the name into undo history yet: a history entry
has no source to put it in.

### On Linux

The headless app needs the Metal capture path, so `metal_seq mcp` alone is
still macOS only. `metal_seq mcp --attach` runs on Linux without it: the
session then has the running app's tools and the ones that run in the server
(the first two groups above), and none of the authoring tools. `--project`
is refused there, since it opens a project in the headless app.

`look` and `what_draws_live` are not offered on Linux: the app cannot take an
image of its window there yet.

## Adding a tool in Lisp

Host tools live in `crates/sequencer/src/ui/mcp/tools.rs`. Anything that can
be written in Lisp goes in the registry, `content/ui/agent-tools.lisp`
(`eseq.agent-tools`), from any module:

```lisp
(import eseq.agent-tools :refer (define-agent-tool))
(define-agent-tool "ring_lengths"
  :doc "Each ring's step count."
  :params '((instance :integer "Instance id") (verbose :bool "Long form" :optional true))
  :reach "read"
  :run (lambda (args) …))
```

`run` reads `args.instance`. It returns a string (shown as is) or any value
(printed). Host tools win a name clash: a registry tool named like a host
tool, or like a live, project or audio tool, is neither listed nor run.

The running app serves the same registry to the agent pane's agent and to
servers attached with `--attach`, where a tool acts on your own project.
There it is held to the reach you set in the pane, so say what the tool does
with `:reach`: `"read"` changes nothing, `"mix"` edits the mixer, `"sound"`
changes how a track sounds, `"parts"` writes patterns, adds tracks or
modules, or changes the tempo. A tool that gives none is held to `"parts"`.
A headless session does not check it: that project is its own.

The registry's own tools:

| Tool | Reach | What it does |
| --- | --- | --- |
| `track_names` | read | The project's tracks, by index. |
| `find_sounds` | read | Instrument presets by tag. |
| `add_sound_track` | parts | A new track playing an instrument, at a preset. |
| `set_tempo` | parts | The project tempo, 20 to 300 BPM, as one undo step. |
| `module_kinds` | read | The kinds Add Module can make (jaki, spores, …). |
| `add_module` | parts | A new module of a kind, as Add Module does. |
