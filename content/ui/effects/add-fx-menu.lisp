;; Quick FX insert button (tall "+" strip beside each FX drop zone) and its
;; anchored searchable popover menu (Ableton-style).
;;
;; Kept self-contained under ui/effects/ (no import of eseq.browser) so
;; standalone ui/effects.lisp harnesses load cleanly. The popover body is gated
;; on fx-picker.open so closed frames never query the effect catalog.
(module eseq.effects.add-fx-menu)

(import eseq.kinds :refer (browser))
(import eseq.effects.state :as st)

(export fx-picker
        open-for!
        close!
        set-search!
        set-filter!
        insert-item!
        add-fx-button
        fx-insert-popover)

;; The open FX insert popover: which chain it appends to ("track", "bus", or
;; "rack"), where it is anchored (top-left of the clicked "+" strip), the
;; active search text, category filter ("all", "builtin", "custom", "midi"),
;; keyboard-highlighted leaf index, and session recents (newest first).
(def-kind fx-picker
  :key ()
  :state ((open false)
          (at :point :default nil)
          (chain "track")
          (track -1)
          (bus -1)
          (rack-slot -1)
          (search "")
          (filter "all")
          (cursor 0)
          (recents (list-of :any) :default '())))

(def max-recents 6)

;; Tall vertical "+" strip background: matches the FX drop-zone card language
;; with subtle hover/active lift and a crisp SDF plus glyph centered inside.
(defwidget fx-add-strip-bg
  :width 2.2 :height 11.2
  :state (active)
  :shader
  (let ((r (min (* 14 design-px) (* 0.45 (min width height))))
        (bw (* 1.5 design-px))
        (panel (sdf/rounded-rect width height r))
        (inner (sdf/rounded-rect (- width bw) (- height bw) (max 0.0 (- r bw))))
        (bg (if (> active 0.5)
              :mixer-control-bg
              (if hit/hover :mixer-control-bg :fx-panel-bg)))
        (border (if (> active 0.5)
                  :mixer-strip-selected-border
                  (if hit/hover :mixer-strip-selected-border :mixer-strip-border)))
        (arm-len (* 8.5 design-px))
        (arm-half (* 1.4 design-px))
        (arm-r (* 0.8 design-px))
        (plus (min (sdf/rounded-rect arm-len arm-half arm-r)
                   (sdf/rounded-rect arm-half arm-len arm-r)))
        (ink (if (or (> active 0.5) hit/hover) :fg :dim)))
    (sdf/layer
      (sdf/fill panel border)
      (sdf/fill inner bg)
      (sdf/fill plus ink))))

;; Magnifying glass leading icon for the popover's search field.
(defwidget fx-picker-mag-glass
  :width 2 :height 2
  :paint-margin 0.4
  :shader
  (let ((__cx -0.05) (__cy 0.08) (__r 0.5)
        (__lens (- (sqrt (+ (* (- x __cx) (- x __cx))
                            (* (- y __cy) (- y __cy)))) __r))
        (__ring (- (abs __lens) 0.07))
        (__px (- x 0.35)) (__py (- y 0.385))
        (__cos 0.866) (__sin 0.5)
        (__rx (+ (* __cos __px) (* __sin __py)))
        (__ry (- (* __cos __py) (* __sin __px)))
        (__hx (- __rx (clamp __rx 0.0 0.4)))
        (__handle (- (sqrt (+ (* __hx __hx) (* __ry __ry))) 0.08))
        (__shape (min __ring __handle)))
    (sdf/fill __shape (rgba 0.52 0.54 0.58 1.0))))

(def take-n (xs n)
  (if (or (<= n 0) (empty? xs))
    (list)
    (cons (first xs) (take-n (rest xs) (- n 1)))))

(def same-target? (target)
  (and (= fx-picker.chain (or (get target :chain) "track"))
       (= fx-picker.track (if (= (get target :track) nil) -1 (get target :track)))
       (= fx-picker.bus (if (= (get target :bus) nil) -1 (get target :bus)))
       (= fx-picker.rack-slot (if (= (get target :rack-slot) nil) -1 (get target :rack-slot)))))

(def anchor-from-event (event)
  (if (and event (map? event) (number? (get event :col)) (number? (get event :row)))
    (let ((x (if (number? (get event :x)) (get event :x) 0))
          (y (if (number? (get event :y)) (get event :y) 0)))
      ;; Snap to the top-left of the clicked "+" strip with a small gap above.
      (dict :col (- (get event :col) x)
            :row (- (- (get event :row) y) 0.25)))
    (if (and event (map? event) (map? (get event :at)))
      (get event :at)
      (dict :col 0 :row 0))))

(def close! ()
  (do
    (set! fx-picker.open false)
    (set! fx-picker.search "")
    (set! fx-picker.cursor 0)))

(def open-for! (target &optional (event nil))
  (if (and fx-picker.open (same-target? target))
    (close!)
    (do
      (set! fx-picker.chain (or (get target :chain) "track"))
      (set! fx-picker.track (if (= (get target :track) nil) -1 (get target :track)))
      (set! fx-picker.bus (if (= (get target :bus) nil) -1 (get target :bus)))
      (set! fx-picker.rack-slot (if (= (get target :rack-slot) nil) -1 (get target :rack-slot)))
      (set! fx-picker.at (anchor-from-event event))
      (set! fx-picker.search "")
      (set! fx-picker.filter "all")
      (set! fx-picker.cursor 0)
      (set! fx-picker.open true))))

(def allows-midi? ()
  (= fx-picker.chain "track"))

(def set-search! (q)
  (do
    (set! fx-picker.search q)
    (set! fx-picker.cursor 0)))

(def set-filter! (f)
  (do
    (set! fx-picker.filter f)
    (set! fx-picker.cursor 0)))

(def insertable-kind? (kind)
  (or (= kind "builtin-audio-effect")
      (= kind "custom-audio-effect")
      (= kind "midi-effect")))

(def recent-allowed? (item)
  (let ((kind (get item :kind)))
    (if (allows-midi?)
      (insertable-kind? kind)
      (or (= kind "builtin-audio-effect") (= kind "custom-audio-effect")))))

(def record-recent! (item)
  (let ((kind (get item :kind))
        (name (get item :name))
        (entry (dict :label (or (get item :label) name)
                     :name name
                     :kind kind
                     :icon (or (get item :icon) (if (= kind "midi-effect") :note-arrow :drop))))
        (rest-items (filter (lambda (r)
                              (not (and (= (get r :kind) kind) (= (get r :name) name))))
                            fx-picker.recents)))
    (set! fx-picker.recents (take-n (cons entry rest-items) max-recents))))

(def insert-item! (item)
  (if (and item (map? item))
    (let ((kind (get item :kind))
          (name (get item :name))
          (label (or (get item :label) name)))
      (if (insertable-kind? kind)
        (do
          (match fx-picker.chain
            "bus"
            (if (= kind "builtin-audio-effect")
              (host-command "add-builtin-bus-effect" (dict :bus fx-picker.bus :name name))
              (if (= kind "custom-audio-effect")
                (host-command "add-bus-effect" (dict :bus fx-picker.bus :name name))
                nil))
            "rack"
            (if (or (= kind "builtin-audio-effect") (= kind "custom-audio-effect"))
              (host-command "add-rack-slot-effect"
                (dict :track fx-picker.track
                      :rack-slot fx-picker.rack-slot
                      :name name
                      :builtin (= kind "builtin-audio-effect")))
              nil)
            _
            (if (= kind "builtin-audio-effect")
              (if (>= fx-picker.track 0)
                (host-command "add-builtin-effect-to-track" (dict :track fx-picker.track :name name))
                (host-command "add-builtin-effect" (dict :name name)))
              (if (= kind "custom-audio-effect")
                (if (>= fx-picker.track 0)
                  (host-command "add-effect-to-track" (dict :track fx-picker.track :name name))
                  (host-command "add-effect" (dict :name name)))
                (if (= kind "midi-effect")
                  (if (>= fx-picker.track 0)
                    (host-command "add-midi-fx-to-track" (dict :track fx-picker.track :name name))
                    (host-command "add-midi-fx" (dict :name name)))
                  nil))))
          (record-recent! item)
          (status (str "Add " label))
          (close!)
          true)
        false))
    false))

;; Stamp unique :path keys on leaf rows so :selected-path uniquely identifies
;; a row even when the same effect appears in both Recents and a catalog section.
(def stamp-paths (rows prefix)
  (map (lambda (row)
         (let ((kind (get row :kind))
               (kids (get row :children)))
           (if kids
             (merge row :children (stamp-paths kids prefix))
             (if (insertable-kind? kind)
               (merge row :path (str prefix kind ":" (get row :name)))
               row))))
       rows))

(def flatten-leaves (rows)
  (reduce (lambda (acc row)
            (let ((kids (get row :children)))
              (if kids
                (append acc (flatten-leaves kids))
                (if (insertable-kind? (get row :kind))
                  (append acc (list row))
                  acc))))
          (list)
          rows))

(def filter-audio-builtin (rows)
  (filter (lambda (row) (= (get row :kind) "builtin-audio-effect"))
          (flatten-leaves rows)))

(def filter-audio-custom (rows)
  (reduce (lambda (acc row)
            (let ((kind (get row :kind))
                  (label (get row :label)))
              (if (or (= kind "builtin-audio-effect")
                      (and (= kind "header") (= label "Built-in")))
                acc
                (append acc (list row)))))
          (list)
          rows))

(def catalog-items ()
  (let ((query fx-picker.search)
        (empty-query? (= (string-trim query) ""))
        (flt (if (and (= fx-picker.filter "midi") (not (allows-midi?)))
               "all"
               fx-picker.filter))
        (audio-raw (if (= flt "midi")
                     (list)
                     (do browser.library-epoch (seq-audio-effect-tree query))))
        (midi-raw (if (and (allows-midi?) (or (= flt "all") (= flt "midi")))
                    (seq-midi-effect-tree query)
                    (list)))
        (audio (stamp-paths
                 (match flt
                   "builtin" (filter-audio-builtin audio-raw)
                   "custom" (filter-audio-custom audio-raw)
                   "midi" (list)
                   _ audio-raw)
                 ""))
        (midi (stamp-paths midi-raw ""))
        (recents (if (and empty-query? (= flt "all"))
                   (stamp-paths (filter recent-allowed? fx-picker.recents) "recent:")
                   (list))))
    (let ((with-recents (if (> (len recents) 0)
                          (append (list (dict :label "Recents" :kind "header")) recents audio)
                          audio)))
      (if (> (len midi) 0)
        (if (and empty-query? (= flt "all"))
          (append with-recents (list (dict :label "MIDI FX" :kind "header")) midi)
          (append with-recents midi))
        with-recents))))

(def move-cursor! (delta)
  (let ((leaves (flatten-leaves (catalog-items)))
        (n (len leaves)))
    (if (> n 0)
      (do
        (set! fx-picker.cursor (mod (+ fx-picker.cursor delta n) n))
        true)
      false)))

(def submit-cursor! ()
  (let ((leaves (flatten-leaves (catalog-items)))
        (n (len leaves)))
    (if (> n 0)
      (insert-item! (nth leaves (min fx-picker.cursor (- n 1))))
      false)))

(def search-placeholder ()
  (match fx-picker.chain
    "bus" "Search Audio Effects..."
    "rack" "Search Slot Audio Effects..."
    _ "Search Audio & MIDI Effects..."))

(def filter-chip (id caption)
  (let ((selected (= fx-picker.filter id)))
    (button caption
      :key (str "fx-picker-filter-" id)
      :debug-name (str "fx-picker-filter-" id)
      :variant :ghost
      :background-color (if selected :mixer-strip-selected-bg :mixer-control-bg)
      :color (if selected :fg :dim)
      :border-color (if selected :mixer-strip-selected-border :none)
      :height 1.05
      :padding 0.7
      :font-size 9
      :corner-radius 5
      :on-click (lambda (event) (set-filter! id)))))

(def filter-row ()
  (h-stack :key "fx-picker-filters" :debug-name "fx-picker-filters" :width :fill :gap 0.35 :align :center
    (filter-chip "all" "All")
    (filter-chip "builtin" "Built-in")
    (filter-chip "custom" "Custom")
    (if (allows-midi?)
      (filter-chip "midi" "MIDI")
      (box :width 0 :height 0))))

(def picker-body ()
  (let ((items (catalog-items))
        (leaves (flatten-leaves items))
        (leaf-count (len leaves))
        (clamped-cursor (if (> leaf-count 0) (min fx-picker.cursor (- leaf-count 1)) 0))
        (selected-path (if (> leaf-count 0) (get (nth leaves clamped-cursor) :path) "")))
    (v-stack :debug-name "fx-insert-popover-body" :width :fill :height :fill :gap 0.35
      (text-input
        :key "fx-picker-search"
        :debug-name "fx-picker-search"
        :width :fill
        :height 1.5
        :font-size 10.5
        :value fx-picker.search
        :placeholder (search-placeholder)
        :clearable true
        :auto-focus true
        :on-change (lambda (v) (set-search! v))
        :on-submit (lambda () (submit-cursor!))
        :on-focus-key (lambda (k text)
                        (match k
                          "DOWN" (move-cursor! 1)
                          "UP" (move-cursor! -1)
                          "C-n" (move-cursor! 1)
                          "C-p" (move-cursor! -1)
                          _ false))
        (fx-picker-mag-glass))
      (filter-row)
      (box :width :fill :height 0.045 :background-color :border-active)
      (if (= (len items) 0)
        (box :width :fill :flex 1 :padding 0.8 :h-align :center :v-align :center
          (label "No matching effects"
            :font-size 10 :color :dim :bg :transparent))
        (scroll :key "fx-picker-scroll" :debug-name "fx-picker-scroll" :width :fill :flex 1
          (tree
            :key "fx-picker-tree"
            :debug-name "fx-picker-tree"
            :width :fill
            :background-color :transparent
            :row-height 1.3
            :row-bg-alt '(rgba 0 0 0 0)
            :file-color :widget-label-fg
            :font-size 10.5
            :items items
            :expand-all (not (= (string-trim fx-picker.search) ""))
            :selected-path selected-path
            :selection-follows-external true
            :focusable false
            :on-select (lambda (item) (insert-item! item))
            :on-activate (lambda (item) (insert-item! item))))))))

;; The tall "+" button panel rendered directly beside an FX drop zone.
;; Wrapped in its own subtree so toggling the popover re-renders only this
;; strip (and the popover subtree), not the rest of the FX chain.
(def add-fx-button (&key (key "fx-add-button") (debug-name "fx-add-button") (target (dict :chain "track")))
  (subtree :key key
    (box :key (str key "-box")
         :debug-name debug-name
         :omit-in-preview true
         :background "fx-add-strip-bg"
         :active (if (and fx-picker.open (same-target? target)) 1 0)
         :width 2.2
         :height st/fx-fixed-panel-height
         :padding 0
         :on-click (lambda (event) (open-for! target event)))))

;; Mounted once inside *fx*'s root; zero footprint while closed.
(def fx-insert-popover ()
  (popover
    :key "fx-insert-popover"
    :debug-name "fx-insert-popover"
    :is-open fx-picker.open
    :anchor fx-picker.at
    :placement :above
    :width 30
    :height 22
    :padding 0.55
    :on-close (lambda () (close!))
    (if fx-picker.open
      (picker-body)
      (box :width 0 :height 0))))
