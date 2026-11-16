;; Chop to pads (docs/rack-pad-variants-spec.md §11): right-click a
;; rack-member sampler's waveform to lay its slices out as variant pads, each
;; with its own start/end. Laying again on a member that already has chop
;; pads re-chops them in place.
;;
;; The host (src/ui/host_commands/chop_to_pads.rs) cuts and plans: every
;; control change here sends `chop-to-pads-preview` and the host answers with
;; `show-preview` (the chops and the pads they would take), so the grid shows
;; exactly what Lay will do. A previewed pad or chop plays on click; nothing
;; is created until Lay.
;;
;; Mounted by the step-panel buffers, like Save Region; Rust activates the
;; mount's tile before calling `open`.
(module eseq.chop-to-pads)
(import eseq.kinds :refer (selection))
(import eseq.view-kit :refer (index-of))
(import eseq.effects.pad-variants :refer (pad-cell-note pad-note-label pad-page-of-note
                                          pad-clamp-pad-page pad-at open-pad-in-tab))
(export chop-view panel open close show-preview committed refresh commit)

;; The controls (source, which, sens in percent, count, the first pad a new
;; chop may take, mono), the grid page shown, and the host's last preview:
;; how many slices the source found, each chop's start/end (percent of the
;; sample) and pad note, how many of those pads are new, the chop pads a
;; re-chop would delete, and an error ("" for none). `rechop` is how many
;; chop pads the member had when the modal opened (0: a first lay).
(def-kind chop-view
  :key ()
  :state ((open false)
          (source "Transients")
          (which "First")
          (sens 50)
          (count 16)
          (octave false)
          (note 0)
          (page 0)
          (mono true)
          (rechop 0)
          (has-selected false)
          (found 0)
          (starts '())
          (ends '())
          (notes '())
          (created 0)
          (removed '())
          (error "")))

(def effective-count ()
  (if chop-view.octave (min 12 chop-view.count) chop-view.count))

(def which-key ()
  (if (= chop-view.which "Best") "best"
    (if (= chop-view.which "From selected") "selected" "first")))

(def refresh ()
  (host-command "chop-to-pads-preview"
    (dict :source (if (= chop-view.source "Equal") "equal" "transients")
          :which (which-key)
          :sens (/ chop-view.sens 100)
          :count (effective-count)
          :note chop-view.note)))

;; `settings`: the patch's sens (0-1), the default first pad, how many chop
;; pads the member already has and whether a slice is picked in the panel.
(def open (settings)
  (set! chop-view.sens (round (* 100 (get settings :sens))))
  (set! chop-view.note (get settings :note))
  (set! chop-view.page (pad-page-of-note (get settings :note)))
  (set! chop-view.rechop (get settings :rechop))
  (set! chop-view.has-selected (get settings :selected))
  (set! chop-view.source "Transients")
  (set! chop-view.which (if (get settings :selected) "From selected" "First"))
  (set! chop-view.count (if (> (get settings :rechop) 0) (get settings :rechop) 16))
  (set! chop-view.octave false)
  (set! chop-view.error "")
  (set! chop-view.open true)
  (refresh))

(def close ()
  (set! chop-view.open false))

(def show-preview (result)
  (set! chop-view.found (get result :found))
  (set! chop-view.starts (get result :starts))
  (set! chop-view.ends (get result :ends))
  (set! chop-view.notes (get result :notes))
  (set! chop-view.created (get result :created))
  (set! chop-view.removed (get result :removed))
  (set! chop-view.error (get result :error)))

;; After Lay: the member's pads tab, on the first chop.
(def committed (note)
  (open-pad-in-tab note))

(def cancel () (host-command "chop-to-pads-close" (dict)))
(def commit () (host-command "chop-to-pads-commit" (dict :mono chop-view.mono)))
(def audition (index) (host-command "chop-to-pads-audition" (dict :index index)))

(def set-control! (apply-change)
  (do (apply-change) (refresh)))

;; ── summary ──

(def plural (n word) (str n " " word (if (= n 1) "" "s")))

(def summary-text ()
  (let ((mapped (len chop-view.notes))
        (off-page (len (filter |note| (not (on-page? note)) chop-view.notes))))
    (str (if (= chop-view.source "Equal") "" (str (plural chop-view.found "slice") " → "))
         mapped " mapped"
         (if (> chop-view.rechop 0)
           (str " · " chop-view.created " new"
                (if (> (len chop-view.removed) 0)
                  (str " · " (plural (len chop-view.removed) "pad") " removed") ""))
           "")
         (if (> off-page 0) (str " · " off-page " on other pages") ""))))

;; ── pad grid ──

(def on-page? (note)
  (and (>= note (pad-cell-note chop-view.page 12))
       (<= note (pad-cell-note chop-view.page 3))))

(def cell-width 4.6)
(def cell-height 1.6)

(def grid-cell (g note)
  (let ((chop (index-of chop-view.notes note))
        (removed (>= (index-of chop-view.removed note) 0))
        (p (pad-at g note)))
    (if (>= chop 0)
      ;; a pad the lay creates or rewrites: click to hear its chop
      (box :key (str "chop-pad-" note)
        :width cell-width :height cell-height :corner-radius 5 :padding 0
        :background-color (if (= p nil) :accent :mixer-strip-selected-border)
        :border-color (if (= note chop-view.note) :fg :transparent)
        :on-click |x y r| (audition chop)
        (label (str (+ chop 1)) :font-size 11 :color :black :bg :transparent
          :h-align :center :v-align :center :width :fill))
      (if removed
        (box :key (str "chop-pad-" note)
          :width cell-width :height cell-height :corner-radius 5 :padding 0
          :background-color :fx-panel-header-bg :border-color :red
          (label (str "× " (pad-note-label note)) :font-size 9 :color :red :bg :transparent
            :h-align :center :v-align :center :width :fill))
        (if (= p nil)
          ;; empty: new chops start here
          (box :key (str "chop-pad-" note)
            :width cell-width :height cell-height :corner-radius 5 :padding 0
            :background-color :mixer-control-bg :border-color :transparent
            :on-click |x y r| (set-control! (lambda () (set! chop-view.note note)))
            (label (pad-note-label note) :font-size 9 :color :dimmer :bg :transparent
              :h-align :center :v-align :center :width :fill))
          ;; taken by a pad the lay leaves alone
          (box :key (str "chop-pad-" note)
            :width cell-width :height cell-height :corner-radius 5 :padding 0
            :background-color :fx-panel-header-bg :border-color :transparent
            (label (str (substring p.track.name 0 5) " " p.label) :font-size 8 :color :dimmer
              :bg :transparent :h-align :center :v-align :center :width :fill)))))))

(def shift-page (delta)
  (set! chop-view.page (pad-clamp-pad-page (+ chop-view.page delta))))

(def grid (g)
  (v-stack :key "chop-grid" :gap 0.3
    (h-stack :key "chop-grid-header" :gap 0.35 :height 1.2 :align :center
      (button "<" :key "chop-page-prev" :width 1.6 :height 1.1 :padding 0 :font-size 10
        :on-click |x y r| (shift-page -1))
      (label (str (pad-note-label (pad-cell-note chop-view.page 12)) "–"
                  (pad-note-label (pad-cell-note chop-view.page 3)))
        :font-size 10 :width 6 :h-align :center :color :dim :bg :transparent)
      (button ">" :key "chop-page-next" :width 1.6 :height 1.1 :padding 0 :font-size 10
        :on-click |x y r| (shift-page 1)))
    (v-stack :gap 0.2
      (each (list 0 1 2 3) |row ri|
        (h-stack :key (str "chop-grid-row-" row) :gap 0.2
          (each (list 0 1 2 3) |col ci|
            (grid-cell g (pad-cell-note chop-view.page (+ (* row 4) col)))))))))

;; ── chop strip ──
;; The sample left to right: one block per mapped chop, gaps where it is not
;; mapped. Click a block to hear it.

(def strip-width 44)

(def strip ()
  (h-stack :key "chop-strip" :width strip-width :height 1.6 :gap 0
    (each (range 0 (len chop-view.starts)) |i|
      (let ((start (nth chop-view.starts i))
            (end (nth chop-view.ends i))
            (before (if (= i 0) 0 (nth chop-view.ends (- i 1)))))
        (h-stack :key (str "chop-strip-" i) :gap 0 :height 1.6
          (box :width (* strip-width (/ (max 0 (- start before)) 100)) :height 1.6 :bg :transparent)
          (box :key (str "chop-strip-block-" i)
            :width (* strip-width (/ (- end start) 100)) :height 1.6 :padding 0
            :corner-radius 3 :background-color :accent :border-color :black
            :on-click |x y r| (audition i)
            (label (str (+ i 1)) :font-size 8 :color :black :bg :transparent
              :h-align :center :v-align :center :width :fill)))))))

;; ── controls ──

(def control-row (name control)
  (h-stack :gap 0.6 :align :center :height 1.3
    (label name :width 5 :font-size 10 :color :dim :bg :transparent)
    control))

(def controls ()
  (v-stack :key "chop-controls" :gap 0.45 :width 20
    (control-row "Source"
      (dropdown :key "chop-source" :width 12 :height 1.1 :font-size 10
        :value chop-view.source :options '("Transients" "Equal")
        :on-change (lambda (v) (set-control! (lambda () (set! chop-view.source v))))))
    (if (= chop-view.source "Transients")
      (control-row "Which"
        (dropdown :key "chop-which" :width 12 :height 1.1 :font-size 10
          :value chop-view.which
          :options (if chop-view.has-selected '("First" "From selected" "Best") '("First" "Best"))
          :on-change (lambda (v) (set-control! (lambda () (set! chop-view.which v))))))
      (box :width 0 :height 0))
    (h-stack :gap 0.4
      (if (and (= chop-view.source "Transients") (not (= chop-view.which "Best")))
        (knob-number :key "chop-sens" :label "sens" :unit "%" :decimals 0
          :min 0 :max 100 :step 1 :value chop-view.sens
          :font-size 9.5 :label-font-size 9.0 :text-color :dim :label-color :dim
          :width 5.35 :height 3.55 :knob-size 2.85
          :on-change (lambda (v) (set-control! (lambda () (set! chop-view.sens (round v))))))
        (box :width 0 :height 0))
      (knob-number :key "chop-count" :label "count" :decimals 0
        :min 1 :max 32 :step 1 :value chop-view.count
        :font-size 9.5 :label-font-size 9.0 :text-color :dim :label-color :dim
        :width 5.35 :height 3.55 :knob-size 2.85
        :on-change (lambda (v) (set-control! (lambda () (set! chop-view.count (round v)))))))
    (h-stack :gap 0.6 :align :center
      (toggle :key "chop-octave" :value chop-view.octave
        :on-change (lambda (v) (set-control! (lambda () (set! chop-view.octave v)))))
      (label "One octave (12 pads)" :font-size 10 :color :white :bg :transparent))
    (h-stack :gap 0.6 :align :center
      (toggle :key "chop-mono" :value chop-view.mono
        :on-change (lambda (v) (set! chop-view.mono v)))
      (label "Mono: chops cut each other" :font-size 10 :color :white :bg :transparent))))

(def panel ()
  (modal :key "chop-to-pads-modal" :is-open chop-view.open :on-close (lambda () (cancel))
    :title (if (> chop-view.rechop 0) "Re-chop pads" "Chop to pads")
    :width-px 760 :height-px 640
    (if chop-view.open
      (let ((t selection.track))
        (v-stack :width :fill :height :fill :gap 0.6
          (h-stack :gap 1.2 :align :start
            (controls)
            (if (and t t.pad) (grid t.pad.group) (box :width 0 :height 0)))
          (strip)
          (if (= chop-view.error "")
            (label (summary-text) :key "chop-summary" :bg :transparent :font-size 11 :color :dim
              :width :fill)
            (label chop-view.error :key "chop-error" :bg :transparent :font-size 11 :color :red
              :width :fill :wrap true))
          (box :width :fill :height 0 :flex 1)
          (h-stack :width :fill :gap 0.8 :align :center
            (label "Click a pad or a block to hear it" :bg :transparent :font-size 10 :color :dimmer)
            (box :height 0 :flex 1)
            (button "Cancel" :key "chop-cancel" :variant :ghost :on-click |event| (cancel))
            (button (if (> chop-view.rechop 0) "Re-chop" "Lay") :key "chop-commit"
              :on-click |event| (commit)))))
      (box :height 0 :width 0))))
