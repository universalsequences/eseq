# eseqlisp-lsp

A language server for eseqlisp: diagnostics, completion, hover, signature
help, go to definition, references, highlights and symbols. It indexes
`content/` and `~/.eseq.d`, and finds the host's natives by scanning the Rust
source. DGenLisp (`dsp.lisp`, `content/defmacros/`) is a different language
and is ignored.

```bash
cargo install --path crates/eseqlisp-lsp --locked   # install or update
eseqlisp-lsp                                        # serve over stdio
eseqlisp-lsp --check [FILE…]                        # print diagnostics
```

The checkout is found from the editor's root, else the one the binary was
built from; `ESEQ_ROOT` overrides both.

Uses inside a user macro's arguments, in shaders, and in `def-process`,
`def-sequencer` and `def-kind` bodies resolve for navigation but are never
diagnosed: those may bind names of their own. There is no rename, because
handlers can be named by string.
