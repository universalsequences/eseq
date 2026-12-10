;; ui/sequencer-keys.lisp — the shared sequencer keymap as a parent mode.
;;
;; Every sequencer-facing view (step grid, mixer, fx panel, arrangement,
;; piano roll, browser, transport, …) used to get its bare navigation keys
;; from a Rust table in src/ui/input.rs that ran before the editor keymap and
;; admitted any widget-only buffer. That table was invisible to Lisp: a
;; package could not see it, rebind it, or keep its own view out of it.
;;
;; It now lives here as an ordinary mode. Views that want the sequencer keys
;; inherit it — `(define-mode "my-mode" :inherit "eseq.sequencer-keys/sequencer-keys")`
;; or `(set-buffer-mode-for "*my-buffer*" "eseq.sequencer-keys/sequencer-keys")` —
;; and a view that declares its own mode without inheriting owns its keys.
;; Key precedence is the editor's: mode on-key, mode keymap (ancestors
;; included), global bind-key, chords, builtins. Rebind any of these with
;; mode-bind-key from user lisp; `M-x describe-key` shows the winner.
(module eseq.sequencer-keys)

(import eseq.kinds :refer (tracks selection scenes banks transport launch!))
(import eseq.scene-banks :refer (view-scene-bank! scene-viewed-bank bank-tracks))
(import eseq.view-kit :refer (index-of))

(export mode-name
        view-mode-name
        cursor-left
        cursor-right
        cursor-select-left
        cursor-select-right
        cursor-toggle
        delete-selected-steps
        track-up
        track-down
        track-relative
        scene-previous
        scene-next
        bank-previous
        bank-next
        quantize
        quantize-settings
        open-command-palette)

(def mode-name "eseq.sequencer-keys/sequencer-keys")

;; The step-grid verbs are late-bound qualified calls: eseq.step-grid-interactions
;; is a library module loaded by main.lisp, and dispatch happens at key time.
(def cursor-left () (do (eseq.step-grid-interactions/cursor-left) true))
(def cursor-right () (do (eseq.step-grid-interactions/cursor-right) true))
(def cursor-select-left () (do (eseq.step-grid-interactions/cursor-select-left) true))
(def cursor-select-right () (do (eseq.step-grid-interactions/cursor-select-right) true))
(def cursor-toggle () (do (eseq.step-grid-interactions/cursor-toggle) true))

;; BS / Delete: a selected patch-bay cable goes first (a graph node's bay
;; lives in a package view, not *sequencer*); then the selected steps when
;; there are any and no p-lock row owns the selection; otherwise leave the
;; key to the next binding (a child mode's own delete, then the global map).
(def delete-selected-steps ()
  (if (eseq.sequencer/lane-patch-delete-selected)
    true
    (if (and (seq-has-selection?) (not (eseq.effects.track-panels/plock-row-selected?)))
      (do (eseq.step-grid-interactions/delete-selected-steps) true)
      false)))

;; UP / DOWN: select the previous / next track in visual order. The drum
;; rack owns the visual order (group members are not contiguous); with no
;; answer (no row visible) fall back to plain wrap-around over the tracks the
;; viewed bank uses (docs/rig-spec.md §9), staying put when it uses none.
(def track-relative (current delta)
  (or (eseq.drum-rack-v2/track-relative current delta)
      (let ((all (bank-tracks (scene-viewed-bank) (list)))
            (n (len all))
            (at (index-of all current)))
        (if (= n 0)
          current
          (nth all (mod (+ (max at 0) delta n) n))))))

(def select-track-delta (delta)
  (let ((current selection.track))
    (when current
      (eseq.sequencer/select-track-for-edit (track-relative current delta)))))

(def track-up () (do (select-track-delta -1) true))
(def track-down () (do (select-track-delta 1) true))

;; Cmd+LEFT / Cmd+RIGHT: launch the previous / next scene. Banks are
;; consecutive spans of the scene list, so stepping the flat list crosses
;; into the neighboring bank (the last scene of a bank steps to the next
;; bank's first). No wrap: at either end of the list the scene stays. The
;; step is from the queued scene when one waits, so repeated presses keep
;; walking during a quantized launch; the strip follows into a new bank.
(def scene-step (delta)
  (let ((current (or transport.queued transport.scene)))
    (when current
      (let ((all (scenes))
            (i (+ current.index delta)))
        (when (and (>= i 0) (< i (len all)))
          (let ((s (nth all i)))
            (unless (= s.bank current.bank) (view-scene-bank! s.bank))
            (launch! s)))))
    true))

(def scene-previous () (scene-step -1))
(def scene-next () (scene-step 1))

;; Cmd+Option+LEFT / RIGHT: show the previous / next scene bank in the strip
;; without launching anything; the playing scene keeps playing. No wrap.
(def bank-step (delta)
  (let ((viewed (scene-viewed-bank)))
    (when viewed
      (let ((all (banks))
            (i (+ viewed.index delta)))
        (when (and (>= i 0) (< i (len all)))
          (view-scene-bank! (nth all i)))))
    true))

(def bank-previous () (bank-step -1))
(def bank-next () (bank-step 1))

;; Cmd+U / Shift+Cmd+U: quantize selection (piano roll or step sequencer) and
;; open quantize settings in the command palette. Late-bound qualified calls
;; keep this keymap module free of UI-root imports.
(def quantize () (do (eseq.quantize/quantize) true))
(def quantize-settings () (do (eseq.quantize/open-quantize-settings) true))

;; /: the command palette. Only sequencer views bind it, so a slash still
;; types into code buffers and focused text fields.
(def open-command-palette () (do (command-palette) true))

;; SPC /: the command palette from a code buffer in Vim normal mode, where a
;; bare / is not free (a key that would type text never opens a chord, so
;; this costs typing nothing).
(bind-key "SPC /" "eseq.sequencer-keys/open-command-palette")

;; Cmd+Left / Cmd+Right step the scene wherever the keyboard is (a module's
;; view, the browser, an editor), and with Option the bank: the sequencer
;; mode binds them too, but a tile in another mode would otherwise ignore
;; them.
;; Cmd+B shows or hides the sidebar, from any tile.
(bind-key "s-b" "eseq.application-menus/toggle-browser")
(bind-key "s-LEFT" "eseq.sequencer-keys/scene-previous")
(bind-key "s-RIGHT" "eseq.sequencer-keys/scene-next")
(bind-key "M-s-LEFT" "eseq.sequencer-keys/bank-previous")
(bind-key "M-s-RIGHT" "eseq.sequencer-keys/bank-next")

;; What a sequencer view shows, for the agent pane's context: the current
;; track and selection, the scene and the transport. Every view inheriting
;; this mode says this much; one with more to say declares its own :describe.
(def describe-view (buffer)
  (let ((current selection.track)
        (steps (len selection.steps))
        (scene transport.scene))
    (dict :about (str "current track: " (if current (str (eseq.kinds/track-number current) " " current.name) "none")
                      (if (> steps 0) (str ", " steps " of its steps selected") "")
                      "; scene: " (if scene (str scene.number " " scene.name " of bank " scene.bank.label) "none")
                      "; " (if transport.playing "playing" "stopped") " at " transport.bpm " bpm"))))

;; The keys every view in the sequencer pane answers, whatever else it binds:
;; today only the command palette. The host gives this mode to an instance
;; view whose kind declares no :keymap (a package's def-kind tab), so `/`
;; works there without handing the view the step-grid keys below, which
;; would edit a grid the tab is not showing.
(def view-mode-name "eseq.sequencer-keys/view-keys")
(define-mode "eseq.sequencer-keys/view-keys" :read-only true :live-keys true :describe "describe-view")
(mode-bind-key view-mode-name "/" "open-command-palette")

(define-mode "eseq.sequencer-keys/sequencer-keys" :read-only true :live-keys true :describe "describe-view"
  :inherit "eseq.sequencer-keys/view-keys")
(mode-bind-key mode-name "LEFT" "cursor-left")
(mode-bind-key mode-name "RIGHT" "cursor-right")
(mode-bind-key mode-name "S-LEFT" "cursor-select-left")
(mode-bind-key mode-name "S-RIGHT" "cursor-select-right")
(mode-bind-key mode-name "RET" "cursor-toggle")
(mode-bind-key mode-name "UP" "track-up")
(mode-bind-key mode-name "DOWN" "track-down")
(mode-bind-key mode-name "BS" "delete-selected-steps")
(mode-bind-key mode-name "Delete" "delete-selected-steps")
(mode-bind-key mode-name "s-LEFT" "scene-previous")
(mode-bind-key mode-name "s-RIGHT" "scene-next")
(mode-bind-key mode-name "C-LEFT" "scene-previous")
(mode-bind-key mode-name "C-RIGHT" "scene-next")
(mode-bind-key mode-name "M-s-LEFT" "bank-previous")
(mode-bind-key mode-name "M-s-RIGHT" "bank-next")
(mode-bind-key mode-name "s-u" "quantize")
(mode-bind-key mode-name "S-s-u" "quantize-settings")
