;; alez.explorer.kind — Synplant-style Synth Explorer module (`synth-explorer`).
;;
;; All exploration strategies, multi-sample blending, sprout rules, and garden
;; layout live in hot-reloadable Lisp (`alez.explorer.engine` + `alez.explorer.layout`),
;; powered by fast native Rust compute primitives.
;;
;;   - Drop a WAV sample to match & explore the selected synth track
;;   - Toggle `drop: blend` (when buds exist) and drop a 2nd sample to crossbreed
;;     your current patch DNA with the new sample!
;;   - Click the glowing center seed to audition the target sample (A)
;;   - Click any bud or scrub anywhere across the garden to live-preview (or surf
;;     your playing melody in real time while the transport is running!)
;;   - Click Sprout to bloom 4 new 360° variation branches around your selected bud
;;   - Use Lock / Focus / Pitch / Decay brushes (macro-map style) to click knobs
;;     directly on the synth panel and steer the next exploration

(module alez.explorer.kind)

(import alez.explorer.garden :refer (explorer-garden explorer-tab-icon))
(import alez.explorer.engine :refer (start-match!
                                     start-recreate!
                                     recreate-current-target!
                                     start-sprout!
                                     start-blend-target!
                                     stop-exploration!
                                     select-bud!
                                     morph-buds!
                                     audition-target!
                                     audition-synth!
                                     apply-active-patch!
                                     save-active-sound!))
(import eseq.kinds :refer (explorer tracks))

(export explorer-panel explorer-panel-with explorer-pointer explorer-drop-sample)

;; ── Helpers ────────────────────────────────────────────────────────────────

(def evolving-status? (status)
  (or (= status "analyzing")
      (= status "compiling")
      (= status "screening")
      (= status "evolving")))

(def has-target-in? (ex)
  (and (not (= ex.target-name ""))
       (not (= ex.status "idle"))))

(def selected-synth-track ()
  (first (filter (lambda (t) t.selected) (tracks))))

(def active-synth-label (ex)
  (if (not (= ex.instrument-name ""))
    ex.instrument-name
    (let ((t (selected-synth-track)))
      (if (and t (not (= t.instrument-id "")))
        (explorer-display-instrument-name t.instrument-id)
        (if (and t (not (= t.name "")))
          t.name
          "Select a synth track")))))

(def fmt-ms (ms)
  (if (> ms 0.5)
    (str (round ms) " ms")
    ""))

(def analysis-summary (ex)
  (let ((f0 ex.pitch-hz)
        (fstart ex.start-hz)
        (dec ex.decay-ms))
    (if (> f0 1.0)
      (if (> fstart (* f0 1.25))
        (str (round fstart) "→" (round f0) " Hz · " (fmt-ms dec))
        (str (round f0) " Hz · " (fmt-ms dec)))
      (if (> dec 1.0) (fmt-ms dec) ""))))

;; ── Spatial Hit-Testing for Buds ───────────────────────────────────────────

(def nearest-bud-in (px py xs ys count idx best-idx best-d exclude)
  (if (>= idx count)
    (list best-idx best-d)
    (let ((d (if (= idx exclude)
               999.0
               (let ((dx (- px (nth xs idx)))
                     (dy (- py (nth ys idx))))
                 (sqrt (+ (* dx dx) (* dy dy)))))))
      (if (< d best-d)
        (nearest-bud-in px py xs ys count (+ idx 1) idx d exclude)
        (nearest-bud-in px py xs ys count (+ idx 1) best-idx best-d exclude)))))

(def find-nearest-bud (self px py exclude)
  (let ((n (min (len self.nodes-x) (len self.nodes-y))))
    (if (<= n 0)
      (list -1 999.0)
      (nearest-bud-in px py self.nodes-x self.nodes-y n 0 -1 999.0 exclude))))

(def project-morph-t (px py ax ay bx by)
  (let ((dx (- bx ax))
        (dy (- by ay))
        (len2 (+ (* dx dx) (* dy dy))))
    (if (< len2 0.0004)
      0.5
      (max 0.0 (min 1.0 (/ (+ (* (- px ax) dx) (* (- py ay) dy)) len2))))))

;; ── Pointer Interaction ────────────────────────────────────────────────────

(def scrub-between-nearest! (self px py trigger)
  (let ((xs self.nodes-x)
        (ys self.nodes-y)
        (n (min (len xs) (len ys))))
    (when (>= n 2)
      (let ((h1 (find-nearest-bud self px py -1))
            (a (nth h1 0)))
        (when (>= a 0)
          (let ((h2 (find-nearest-bud self px py a))
                (b (nth h2 0)))
            (when (and (>= b 0) (< a n) (< b n))
              (let ((ax (nth xs a))
                    (ay (nth ys a))
                    (bx (nth xs b))
                    (by (nth ys b))
                    (t (project-morph-t px py ax ay bx by)))
                (do
                  (set! self.morph-active 1)
                  (set! self.drag-origin a)
                  (set! self.morph-target b)
                  (set! self.morph-ax ax)
                  (set! self.morph-ay ay)
                  (set! self.morph-bx bx)
                  (set! self.morph-by by)
                  (set! self.morph-t t)
                  (morph-buds! self a b t trigger))))))))))

(def explorer-pointer (self p)
  (let ((px p.x)
        (py p.y)
        (r (sqrt (+ (* px px) (* py py)))))
    (cond
      ((= p.phase :down)
       (if (and (has-target-in? self) (< r 0.11))
         (do
           (set! self.morph-active 0)
           (set! self.drag-origin -1)
           (audition-target! self))
         (let ((hit (find-nearest-bud self px py -1))
               (slot (nth hit 0))
               (dist (nth hit 1)))
           (if (and (>= slot 0) (< dist 0.14))
             (do
               (set! self.drag-origin slot)
               (set! self.morph-active 0)
               (set! self.morph-target -1)
               (select-bud! self slot true))
             (scrub-between-nearest! self px py true)))))

      ((= p.phase :drag)
       (let ((origin self.drag-origin)
             (xs self.nodes-x)
             (ys self.nodes-y))
         (if (and (>= origin 0) (< origin (len xs)) (< origin (len ys)))
           (let ((ax (nth xs origin))
                 (ay (nth ys origin))
                 (moved (sqrt (+ (* (- px ax) (- px ax)) (* (- py ay) (- py ay))))))
             (when (> moved 0.055)
               (let ((other (find-nearest-bud self px py origin))
                     (slot-b (nth other 0)))
                 (when (and (>= slot-b 0) (< slot-b (len xs)) (< slot-b (len ys)))
                   (let ((bx (nth xs slot-b))
                         (by (nth ys slot-b))
                         (t (project-morph-t px py ax ay bx by)))
                     (do
                       (set! self.morph-active 1)
                       (set! self.morph-target slot-b)
                       (set! self.morph-ax ax)
                       (set! self.morph-ay ay)
                       (set! self.morph-bx bx)
                       (set! self.morph-by by)
                       (set! self.morph-t t)
                       (morph-buds! self origin slot-b t false)))))))
           (scrub-between-nearest! self px py false))))

      ((= p.phase :up)
       (do
         (when (and (= self.morph-active 1) (>= self.drag-origin 0) (>= self.morph-target 0))
           (morph-buds! self self.drag-origin self.morph-target self.morph-t true))
         (set! self.drag-origin -1)
         (set! self.morph-active 0)))

      (else nil))))

;; ── Sample Drop Handler (Match vs. Crossbreed Blend) ───────────────────────

(def explorer-drop-sample (self event)
  (let ((payload (get event :payload))
        (path (get payload :path))
        (name (or (get payload :name) (get payload :label))))
    (if (and path (not (= path "")))
      (if (and (= self.drop-mode "blend") (> self.node-count 0))
        (start-blend-target! self path (if name name ""))
        (if (= self.search-mode "recreate")
          (start-recreate! self path (if name name ""))
          (start-match! self path (if name name ""))))
      (status "Drop a WAV sample onto the Synth Explorer"))))

;; ── Role Brush Bar & Tagged-Param Chips (Macro-Map Style) ──────────────────

(def drop-n (xs n)
  (if (or (<= n 0) (empty? xs)) xs (drop-n (rest xs) (- n 1))))

(def take-n (xs n)
  (if (or (<= n 0) (empty? xs)) (list) (cons (first xs) (take-n (rest xs) (- n 1)))))

(def chunk-rows (xs size)
  (if (empty? xs)
    (list)
    (cons (take-n xs size) (chunk-rows (drop-n xs size) size))))

(def role-accent-bg (mode)
  (match mode
    "lock"  (rgba 0.90 0.28 0.28 0.85)
    "focus" (rgba 0.16 0.74 0.44 0.85)
    "pitch" (rgba 0.16 0.64 0.90 0.85)
    "decay" (rgba 0.62 0.36 0.92 0.85)
    _       :mixer-control-bg))

(def role-accent-fg (mode)
  (match mode
    "lock"  (rgba 1.00 0.56 0.56 1.0)
    "focus" (rgba 0.44 0.96 0.68 1.0)
    "pitch" (rgba 0.48 0.86 1.00 1.0)
    "decay" (rgba 0.82 0.66 1.00 1.0)
    _       :dim))

(def role-drawer-bg (mode)
  (match mode
    "lock"  (rgba 0.14 0.08 0.09 0.98)
    "focus" (rgba 0.07 0.13 0.10 0.98)
    "pitch" (rgba 0.07 0.11 0.15 0.98)
    "decay" (rgba 0.11 0.08 0.15 0.98)
    _       (rgba 0.08 0.09 0.11 0.98)))

(def role-chip-bg (mode)
  (match mode
    "lock"  (rgba 0.24 0.10 0.11 1.0)
    "focus" (rgba 0.08 0.22 0.15 1.0)
    "pitch" (rgba 0.08 0.18 0.26 1.0)
    "decay" (rgba 0.17 0.11 0.26 1.0)
    _       :mixer-control-bg))

(def role-chip-border (mode)
  (match mode
    "lock"  (rgba 0.98 0.40 0.34 0.78)
    "focus" (rgba 0.24 0.92 0.58 0.78)
    "pitch" (rgba 0.30 0.82 1.00 0.78)
    "decay" (rgba 0.78 0.54 1.00 0.78)
    _       :transparent))

(def role-params-for (roles-ex mode)
  (match mode
    "lock"  roles-ex.locked-params
    "focus" roles-ex.focus-params
    "pitch" roles-ex.pitch-params
    "decay" roles-ex.decay-params
    _       (list)))

(def all-tagged-entries (roles-ex)
  (append
    (map (lambda (p) (dict :role "lock" :param p)) roles-ex.locked-params)
    (append
      (map (lambda (p) (dict :role "focus" :param p)) roles-ex.focus-params)
      (append
        (map (lambda (p) (dict :role "pitch" :param p)) roles-ex.pitch-params)
        (map (lambda (p) (dict :role "decay" :param p)) roles-ex.decay-params)))))

(def role-chip-button (role param show-prefix?)
  (let ((caption (if show-prefix?
                   (str role ": " param " ×")
                   (str param " ×"))))
    (button caption
      :debug-name (str "explorer-role-chip-" role "-" param)
      :height 0.98
      :font-size 7.6
      :corner-radius 4
      :background-color (role-chip-bg role)
      :border-color (role-chip-border role)
      :color (role-accent-fg role)
      :on-click (lambda (event)
        (host-command "explorer-toggle-param-role"
          (dict :param param :role role))))))

(def role-brush-pill (roles-ex mode label-text count)
  (let ((active (= roles-ex.map-mode mode))
        (caption (if (> count 0) (str label-text " · " count) label-text)))
    (button caption
      :debug-name (str "explorer-role-" mode)
      :height 1.05
      :font-size 8.2
      :corner-radius 4
      :active (if active 1 0)
      :background-color :mixer-control-bg
      :active-background-color (role-accent-bg mode)
      :border-color :transparent
      :color (if (> count 0) (role-accent-fg mode) :dim)
      :active-color :white
      :on-click (lambda (event)
        (host-command "explorer-set-map-mode"
          (dict :mode (if active "" mode)))))))

(def role-drawer-height (roles-ex)
  (let ((mode roles-ex.map-mode)
        (armed (not (= mode ""))))
    (if armed
      (let ((rows (len (chunk-rows (role-params-for roles-ex mode) 4))))
        (if (> rows 1) 3.75 2.55))
      (let ((all-entries (all-tagged-entries roles-ex)))
        (if (empty? all-entries)
          0.0
          (let ((rows (len (chunk-rows all-entries 4))))
            (if (> rows 1) 2.55 1.45)))))))

(def role-strip-height (roles-ex)
  (let ((dh (role-drawer-height roles-ex)))
    (if (> dh 0.0) (+ 1.15 0.25 dh) 1.15)))

(def role-chip-rows (entries show-prefix? scroll-key max-h)
  (let ((rows (chunk-rows entries 4))
        (row-count (len rows)))
    (if (<= row-count 1)
      (h-stack :width :fill :height 1.05 :gap 0.25 :align :center
        (each (first rows) |e|
          (role-chip-button (get e :role) (get e :param) show-prefix?)))
      (scroll :key scroll-key :width :fill :height max-h
        (v-stack :width :fill :gap 0.22
          (each rows |row|
            (h-stack :width :fill :height 1.05 :gap 0.25 :align :center
              (each row |e|
                (role-chip-button (get e :role) (get e :param) show-prefix?)))))))))

(def role-brush-strip (roles-ex)
  (let ((mode roles-ex.map-mode)
        (armed (not (= mode "")))
        (active-params (role-params-for roles-ex mode))
        (all-entries (all-tagged-entries roles-ex))
        (dh (role-drawer-height roles-ex)))
    (v-stack :width :fill :height (role-strip-height roles-ex) :shrink 0 :gap 0.25
      (h-stack :width :fill :height 1.15 :shrink 0 :gap 0.3 :align :center
        (label "roles" :width 3.2 :font-size 8.0 :color :dim :bg :transparent)
        (role-brush-pill roles-ex "lock" "lock" (len roles-ex.locked-params))
        (role-brush-pill roles-ex "focus" "focus" (len roles-ex.focus-params))
        (role-brush-pill roles-ex "pitch" "pitch" (len roles-ex.pitch-params))
        (role-brush-pill roles-ex "decay" "decay" (len roles-ex.decay-params))
        (box :flex 1)
        (when (and (not armed) (not (empty? all-entries)))
          (button "clear all"
            :debug-name "explorer-role-clear-all"
            :width 5.4 :height 1.05 :font-size 7.8 :corner-radius 4
            :background-color :mixer-control-bg :color :dim
            :on-click (lambda (event)
              (host-command "explorer-clear-param-role" (dict :role "all")))))
        (when (and armed (> (len active-params) 0))
          (button "clear"
            :debug-name "explorer-role-clear"
            :width 4.0 :height 1.05 :font-size 7.8 :corner-radius 4
            :background-color :mixer-control-bg :color :dim
            :on-click (lambda (event)
              (host-command "explorer-clear-param-role" (dict :role mode)))))
        (when armed
          (button "done"
            :debug-name "explorer-role-done"
            :width 4.0 :height 1.05 :font-size 8.0 :corner-radius 4
            :background-color (role-accent-bg mode) :color :white
            :on-click (lambda (event)
              (host-command "explorer-set-map-mode" (dict :mode ""))))))
      (if armed
        (box :debug-name "explorer-role-drawer"
          :width :fill :height dh :shrink 0 :padding 0.22 :corner-radius 5
          :background-color (role-drawer-bg mode)
          :border-width 1 :border-color (role-chip-border mode)
          (v-stack :width :fill :gap 0.2
            (label (str mode " (" (len active-params) ") — click synth knobs below to toggle, or click × to remove")
              :debug-name "explorer-role-banner"
              :width :fill :height 0.85 :font-size 7.8
              :color (role-accent-fg mode) :bg :transparent)
            (if (empty? active-params)
              (label (str "No " mode " params selected yet")
                :debug-name "explorer-role-empty"
                :width :fill :height 1.0 :font-size 7.6 :color :dim :bg :transparent)
              (role-chip-rows
                (map (lambda (p) (dict :role mode :param p)) active-params)
                false
                (str "explorer-role-scroll-" mode)
                2.25))))
        (when (not (empty? all-entries))
          (box :debug-name "explorer-role-summary-drawer"
            :width :fill :height dh :shrink 0 :padding 0.18 :corner-radius 5
            :background-color (rgba 0.09 0.10 0.12 0.98)
            :border-width 1 :border-color (rgba 1 1 1 0.10)
            (role-chip-rows all-entries true "explorer-role-scroll-all" 2.15)))))))

;; ── Action & Readout Strips ────────────────────────────────────────────────

(def explorer-header (self ex)
  (let ((evolving (evolving-status? ex.status))
        (target-loaded (has-target-in? ex))
        (has-buds (> ex.node-count 0))
        (blend-mode (= ex.drop-mode "blend"))
        (recreate-mode (= ex.search-mode "recreate"))
        (summary (analysis-summary ex)))
    (h-stack :width :fill :height 1.35 :gap 0.35 :align :center
      (label (active-synth-label ex)
        :debug-name "explorer-synth-label"
        :font-size 9.5 :color :foreground :bg :transparent)
      (when target-loaded
        (label (if (not (= ex.blend-target-name ""))
                 (str "← " ex.target-name " × " ex.blend-target-name)
                 (str "← " ex.target-name))
          :debug-name "explorer-target-label"
          :font-size 8.8 :color (rgba 0.45 0.95 0.72 1.0) :bg :transparent))
      (when (not (= summary ""))
        (label summary
          :debug-name "explorer-analysis-label"
          :font-size 8.0 :color :dim :bg :transparent))
      (box :flex 1)
      (button (if recreate-mode "mode: recreate" "mode: explore")
        :debug-name "explorer-search-mode"
        :height 1.05 :font-size 8.0 :corner-radius 4
        :active (if recreate-mode 1 0)
        :background-color :mixer-control-bg
        :active-background-color (rgba 0.56 0.32 0.88 0.72)
        :color :dim :active-color :white
        :on-click (lambda (event)
          (set! self.search-mode (if recreate-mode "explore" "recreate"))))
      (when has-buds
        (button (if blend-mode "drop: blend" "drop: match")
          :debug-name "explorer-drop-mode"
          :height 1.05 :font-size 8.0 :corner-radius 4
          :active (if blend-mode 1 0)
          :background-color :mixer-control-bg
          :active-background-color (rgba 0.85 0.58 0.18 0.45)
          :color :dim :active-color :white
          :on-click (lambda (event)
            (set! self.drop-mode (if blend-mode "match" "blend")))))
      (when target-loaded
        (h-stack :gap 0.28 :align :center
          (button "target"
            :debug-name "explorer-audition-target"
            :width 4.8 :height 1.05 :font-size 8.0 :corner-radius 4
            :background-color :mixer-control-bg :color :foreground
            :on-click (lambda (event) (audition-target! self)))
          (button "synth"
            :debug-name "explorer-audition-synth"
            :width 4.6 :height 1.05 :font-size 8.0 :corner-radius 4
            :background-color :mixer-control-bg :color (rgba 0.45 0.95 0.72 1.0)
            :on-click (lambda (event) (audition-synth! self)))
          (button "stop"
            :debug-name "explorer-stop"
            :width 4.0 :height 1.05 :font-size 8.0 :corner-radius 4
            :background-color (if evolving (rgba 0.88 0.28 0.28 0.42) :mixer-control-bg)
            :color (if evolving :foreground :dim)
            :on-click (lambda (event) (stop-exploration! self))))))))

(def explorer-footer (self ex roles-ex)
  (let ((has-buds (> ex.node-count 0))
        (strip-h (role-strip-height roles-ex))
        (status-line (if (not (= ex.error ""))
                       ex.error
                       (if (not (= ex.selected-label ""))
                         (str ex.selected-label " · " ex.status-message)
                         (if (not (= ex.status-message ""))
                           ex.status-message
                           "Drop a WAV sample here to explore this synth's timbral space")))))
    (v-stack :width :fill :height (+ 1.2 0.35 strip-h) :shrink 0 :gap 0.35
      (h-stack :width :fill :height 1.2 :shrink 0 :gap 0.35 :align :center
        (label status-line
          :debug-name "explorer-status-label"
          :flex 1 :font-size 8.2
          :color (if (not (= ex.error "")) (rgba 1.0 0.48 0.48 1.0) :dim)
          :bg :transparent)
        (when has-buds
          (h-stack :gap 0.3 :align :center
            (button "recreate"
              :debug-name "explorer-recreate"
              :width 5.8 :height 1.05 :font-size 8.2 :corner-radius 4
              :background-color (rgba 0.56 0.32 0.88 0.38) :color :foreground
              :on-click (lambda (event) (recreate-current-target! self)))
            (button "sprout"
              :debug-name "explorer-sprout"
              :width 5.0 :height 1.05 :font-size 8.2 :corner-radius 4
              :background-color (rgba 0.20 0.78 0.56 0.28) :color :foreground
              :on-click (lambda (event) (start-sprout! self)))
            (button "apply"
              :debug-name "explorer-apply"
              :width 4.6 :height 1.05 :font-size 8.2 :corner-radius 4
              :background-color :mixer-control-bg :color :foreground
              :on-click (lambda (event) (apply-active-patch! self)))
            (button "save sound"
              :debug-name "explorer-save-sound"
              :width 6.8 :height 1.05 :font-size 8.2 :corner-radius 4
              :background-color (rgba 0.24 0.54 0.92 0.32) :color :foreground
              :on-click (lambda (event) (save-active-sound! self))))))
      (role-brush-strip roles-ex))))

;; ── Panel ──────────────────────────────────────────────────────────────────

(def explorer-panel-with (self ex roles-ex)
  (let ((evolving (if (evolving-status? ex.status) 1 0))
        (has-target (if (has-target-in? ex) 1 0)))
    (box :key (str "explorer-panel-" self.id)
      :debug-name "explorer-panel"
      :width :fill :height :fill :padding 0.45
      :background-color :buffer-bg
      :drop-types (list "sample")
      :drop-hover-border-color :mixer-strip-selected-border
      :on-drop (lambda (event) (explorer-drop-sample self event))
      (v-stack :width :fill :height :fill :gap 0.35
        (explorer-header self ex)
        (box :debug-name "explorer-garden-frame"
          :width :fill :flex 1 :min-height 6 :corner-radius 8
          :background-color (rgba 0.045 0.052 0.068 1.0)
          :border-width 1 :border-color (rgba 1 1 1 0.08)
          (explorer-garden :key (str "explorer-garden-" self.id)
            :debug-name "explorer-garden"
            :width :fill :height :fill
            :node-count ex.node-count
            :selected-idx ex.selected-idx
            :evolving evolving
            :has-target has-target
            :morph-active self.morph-active
            :morph-ax self.morph-ax
            :morph-ay self.morph-ay
            :morph-bx self.morph-bx
            :morph-by self.morph-by
            :morph-t self.morph-t
            :nodes-x ex.nodes-x
            :nodes-y ex.nodes-y
            :nodes-fit ex.nodes-fit
            :nodes-basin ex.nodes-basin
            :nodes-parent ex.nodes-parent
            :on-pointer (lambda (p) (explorer-pointer self p))))
        (explorer-footer self ex roles-ex)))))

(def explorer-panel (self)
  (explorer-panel-with self self explorer))

;; ── Instance Kind ──────────────────────────────────────────────────────────

(def-kind synth-explorer
  :document ()
  :state ((status "idle")
          (status-message "")
          (instrument-name "")
          (target-name "")
          (blend-target-name "")
          (pitch-hz 0)
          (start-hz 0)
          (decay-ms 0)
          (best-band-db 0)
          (best-mr 0)
          (selected-idx -1)
          (selected-label "")
          (node-count 0)
          (nodes-x :any :default '())
          (nodes-y :any :default '())
          (nodes-fit :any :default '())
          (nodes-basin :any :default '())
          (nodes-parent :any :default '())
          (drop-mode "match")
          (search-mode "explore")
          (error "")
          (session :any :default nil)
          (drag-origin -1)
          (morph-target -1)
          (morph-active 0)
          (morph-ax 0) (morph-ay 0)
          (morph-bx 0) (morph-by 0)
          (morph-t 0.5))
  :view explorer-panel
  :icon "explorer-tab-icon"
  :icon-fill '(0.20 0.88 0.62))
