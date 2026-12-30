;; File › Move Library… (docs/library-move-spec.md §7, slice L2).
;;
;; Moves the user's library (samples, stems, instruments, effects, presets
;; and curation) to another computer as one `.eseqlib` file. The host does
;; the work (`crates/sequencer/src/ui/host_commands/library_move.rs`) and
;; hands this window what it found through `host-update`; the window keeps
;; everything it shows in the `library-move` kind.
;;
;; Steps, as in the prototype: find (pairing with a computer nearby comes
;; with slice L3; until then the window offers the file), choose (what the
;; file would change here), move, arrive. Saving shows `saving`/`saved`.
(module eseq.library-move)

(export move-library panel open close host-update library-move)

(def-kind library-move
  :key ()
  :state ((open false)
          (step "find")
          (native-dialogs true)
          (save-path "")
          (open-path "")
          (message "")
          (progress 0)
          (moved "")
          (library (dict))
          (file-name "")
          (file-path "")
          (rows (list))
          (replaced (list))
          (kept (list))
          (arriving "")
          (nothing-new false)
          (arrived-samples 0)
          (arrived-units 0)
          (arrived-size "")
          (previous "")
          (tags-added 0)
          (bloom 0)))

(def move-library ()
  :doc "Move your samples, instruments, effects and presets to another computer."
  :command "Move Library…"
  :icon :upload
  :group "File"
  (host-command "library-move-open" (dict)))

(def open () (set! library-move.open true))
(def close ()
  (do
    (set! library-move.open false)
    (set! library-move.step "find")
    (set! library-move.message "")))

;; The host's fields, applied as they come. A field the host leaves out
;; keeps its value.
(def take (fields key) (get fields key))
(def host-update (fields)
  (do
    (let ((v (take fields :step))) (if (= v nil) nil (set! library-move.step v)))
    (let ((v (take fields :native-dialogs))) (if (= v nil) nil (set! library-move.native-dialogs v)))
    (let ((v (take fields :save-path))) (if (= v nil) nil (set! library-move.save-path v)))
    (let ((v (take fields :message))) (if (= v nil) nil (set! library-move.message v)))
    (let ((v (take fields :progress))) (if (= v nil) nil (set! library-move.progress v)))
    (let ((v (take fields :moved))) (if (= v nil) nil (set! library-move.moved v)))
    (let ((v (take fields :library))) (if (= v nil) nil (set! library-move.library v)))
    (let ((v (take fields :file-name))) (if (= v nil) nil (set! library-move.file-name v)))
    (let ((v (take fields :file-path))) (if (= v nil) nil (set! library-move.file-path v)))
    (let ((v (take fields :rows))) (if (= v nil) nil (set! library-move.rows v)))
    (let ((v (take fields :replaced))) (if (= v nil) nil (set! library-move.replaced v)))
    (let ((v (take fields :kept))) (if (= v nil) nil (set! library-move.kept v)))
    (let ((v (take fields :arriving))) (if (= v nil) nil (set! library-move.arriving v)))
    (let ((v (take fields :nothing-new))) (if (= v nil) nil (set! library-move.nothing-new v)))
    (let ((v (take fields :arrived-samples))) (if (= v nil) nil (set! library-move.arrived-samples v)))
    (let ((v (take fields :arrived-units))) (if (= v nil) nil (set! library-move.arrived-units v)))
    (let ((v (take fields :arrived-size))) (if (= v nil) nil (set! library-move.arrived-size v)))
    (let ((v (take fields :previous))) (if (= v nil) nil (set! library-move.previous v)))
    (let ((v (take fields :tags-added))) (if (= v nil) nil (set! library-move.tags-added v)))
    (let ((v (take fields :bloom))) (if (= v nil) nil (set! library-move.bloom v)))
    true))

;; ── Pictures ──

(def blue '(0.357 0.616 1.0 1.0))
(def orange '(0.949 0.518 0.227 1.0))
(def green '(0.361 0.8 0.502 1.0))
(def panel-bg '(0.063 0.067 0.075 1.0))
(def card-bg '(0.086 0.094 0.106 1.0))
(def line-color '(0.165 0.176 0.2 1.0))

;; Looking nearby: three rings leave the center and fade.
(defwidget lm-sonar
  :width 12 :height 8 :animates true
  :shader
  (let ((m (* 0.92 (min width height)))
        (tt (* itime 0.33))
        (p0 (fract tt))
        (p1 (fract (+ tt 0.3333)))
        (p2 (fract (+ tt 0.6667)))
        (blue (vec3 0.357 0.616 1.0)))
    (sdf/layer
      (sdf/stroke (sdf/circle (* m (max p0 0.05))) (* 1.5 design-px) (rgba blue (* 0.7 (- 1.0 (* 0.8 p0)))))
      (sdf/stroke (sdf/circle (* m (max p1 0.05))) (* 1.5 design-px) (rgba blue (* 0.7 (- 1.0 (* 0.8 p1)))))
      (sdf/stroke (sdf/circle (* m (max p2 0.05))) (* 1.5 design-px) (rgba blue (* 0.7 (- 1.0 (* 0.8 p2)))))
      (sdf/fill (sdf/circle (* m 0.2)) (material :color (rgba 0.12 0.13 0.15 1.0)))
      (sdf/stroke (sdf/circle (* m 0.2)) (* 1.0 design-px) (rgba 0.2 0.22 0.25 1.0)))))

;; Two libraries as constellations of samples. While `moving`, droplets
;; arc from the left one to the right one, and the right one fills in as
;; `progress` goes from 0 to 1.
(defwidget lm-flow
  :width 24 :height 9 :animates true
  :state (progress moving merged)
  :shader
  (let ((u (+ 0.5 (* 0.5 (/ x (max width 0.001)))))
        (v (- 0.5 (* 0.5 (/ y (max height 0.001)))))
        (sx (* 2.0 width))
        (sy (* 2.0 height))
        (r (* 0.011 sy))
        (filled (floor (* progress 70.0)))
        (grey (sdf/fold (i 160 160) (acc 0.0)
          (let ((h1 (fract (* (sin (* (+ i 1.0) 12.9898)) 43758.5453)))
                (h2 (fract (* (sin (* (+ i 1.0) 78.233)) 43758.5453)))
                (shown (if (< i 90.0) 1.0 (if (< (- i 90.0) filled) 1.0 0.0)))
                (home (if (< i 90.0) (+ 0.03 (* 0.29 h1)) (+ 0.68 (* 0.29 h1))))
                (cu (mix home (+ 0.03 (* 0.94 (fract (+ h1 (* i 0.137))))) (smoothstep 0.0 1.0 merged)))
                (cv (+ 0.1 (* 0.62 h2)))
                (warm (if (< (fract (* i 0.2)) 0.15) 0.0 1.0))
                (d (length (vec2 (* (- u cu) sx) (* (- v cv) sy)))))
            (max acc (* shown warm (smoothstep r (* 0.35 r) d))))))
        (warm-dots (sdf/fold (i 160 160) (acc 0.0)
          (let ((h1 (fract (* (sin (* (+ i 1.0) 12.9898)) 43758.5453)))
                (h2 (fract (* (sin (* (+ i 1.0) 78.233)) 43758.5453)))
                (shown (if (< i 90.0) 1.0 (if (< (- i 90.0) filled) 1.0 0.0)))
                (home (if (< i 90.0) (+ 0.03 (* 0.29 h1)) (+ 0.68 (* 0.29 h1))))
                (cu (mix home (+ 0.03 (* 0.94 (fract (+ h1 (* i 0.137))))) (smoothstep 0.0 1.0 merged)))
                (cv (+ 0.1 (* 0.62 h2)))
                (warm (if (< (fract (* i 0.2)) 0.15) 1.0 0.0))
                (d (length (vec2 (* (- u cu) sx) (* (- v cv) sy)))))
            (max acc (* shown warm (smoothstep r (* 0.35 r) d))))))
        (drops (sdf/fold (i 28 28) (acc 0.0)
          (let ((ph (fract (+ (* itime 0.42) (/ i 28.0))))
                (h1 (fract (* (sin (* (+ i 1.0) 39.346)) 43758.5453)))
                (h2 (fract (* (sin (* (+ i 1.0) 11.135)) 43758.5453)))
                (h3 (fract (* (sin (* (+ i 1.0) 91.917)) 43758.5453)))
                (h4 (fract (* (sin (* (+ i 1.0) 27.611)) 43758.5453)))
                (au (+ 0.03 (* 0.29 h1)))
                (av (+ 0.1 (* 0.62 h2)))
                (bu (+ 0.68 (* 0.29 h3)))
                (bv (+ 0.1 (* 0.62 h4)))
                (e (smoothstep 0.0 1.0 ph))
                (pu (mix au bu e))
                (pv (+ (mix av bv e) (* 0.2 (sin (* 3.14159 e)))))
                (d (length (vec2 (* (- u pu) sx) (* (- v pv) sy))))
                (glow (smoothstep (* 1.7 r) (* 0.2 r) d)))
            (max acc (* moving glow (- 1.0 (* 0.35 ph)))))))
        (a (max (* 0.55 grey) (max (* 0.85 warm-dots) drops))))
    (rgba
      (+ (* 0.82 grey) (* 0.95 (max warm-dots drops)))
      (+ (* 0.84 grey) (* 0.52 (max warm-dots drops)) (* 0.25 drops))
      (+ (* 0.88 grey) (* 0.23 (max warm-dots drops)) (* 0.2 drops))
      a)))

;; What arrived: a row of instruments as small plants. Each grows in grey,
;; then takes its colour as `bloom` passes it (the host moves `bloom` from 0
;; to 1 over a few seconds after a move).
(defwidget lm-garden
  :width 24 :height 4 :animates true
  :state (bloom count)
  :shader
  (let ((u (+ 0.5 (* 0.5 (/ x (max width 0.001)))))
        (v (- 0.5 (* 0.5 (/ y (max height 0.001)))))
        (sx (* 2.0 width))
        (sy (* 2.0 height))
        (n (max (min count 14.0) 1.0))
        (wood (sdf/fold (i 14 14) (acc 0.0)
          (let ((on (if (< i n) 1.0 0.0))
                (g (clamp (- (* bloom (+ n 1.0)) i) 0.0 1.0))
                (p (vec2 (* (- u (/ (+ i 0.5) 14.0)) sx) (* (- v 0.2) sy)))
                (lean (* sy 0.05 (- (fract (* (+ i 1.0) 0.618)) 0.5)))
                (top (vec2 lean (* sy (+ 0.3 (* 0.25 g)))))
                (fork (* top 0.5))
                (low (* top 0.25))
                (left (+ fork (vec2 (* -0.15 sy) (* 0.16 sy g))))
                (right (+ fork (vec2 (* 0.13 sy) (* 0.13 sy g))))
                (side (+ low (vec2 (* 0.12 sy) (* 0.07 sy g))))
                (ts (clamp (/ (dot p top) (dot top top)) 0.0 1.0))
                (ds (length (- p (* top ts))))
                (bl (- left fork))
                (tl (clamp (/ (dot (- p fork) bl) (dot bl bl)) 0.0 1.0))
                (dl (length (- (- p fork) (* bl tl))))
                (br (- right fork))
                (tr (clamp (/ (dot (- p fork) br) (dot br br)) 0.0 1.0))
                (dr (length (- (- p fork) (* br tr))))
                (bs (- side low))
                (tq (clamp (/ (dot (- p low) bs) (dot bs bs)) 0.0 1.0))
                (dq (length (- (- p low) (* bs tq))))
                (w (* 0.014 sy)))
            (max acc (* on (smoothstep w (* 0.3 w) (min (min ds dq) (min dl dr))))))))
        (buds (sdf/fold (i 56 56) (acc (vec4 0.0 0.0 0.0 0.0))
          (let ((plant (floor (/ i 4.0)))
                (bud (- i (* plant 4.0)))
                (on (if (< plant n) 1.0 0.0))
                (g (clamp (- (* bloom (+ n 1.0)) plant) 0.0 1.0))
                (p (vec2 (* (- u (/ (+ plant 0.5) 14.0)) sx) (* (- v 0.2) sy)))
                (lean (* sy 0.05 (- (fract (* (+ plant 1.0) 0.618)) 0.5)))
                (top (vec2 lean (* sy (+ 0.3 (* 0.25 g)))))
                (fork (* top 0.5))
                (low (* top 0.25))
                (c (if (< bud 1.0) top
                     (if (< bud 2.0) (+ fork (vec2 (* -0.15 sy) (* 0.16 sy g)))
                       (if (< bud 3.0) (+ fork (vec2 (* 0.13 sy) (* 0.13 sy g)))
                         (+ low (vec2 (* 0.12 sy) (* 0.07 sy g)))))))
                (k (* sy (+ 0.02 (* 0.028 g))))
                (a (* on (smoothstep k (* 0.4 k) (length (- p c)))))
                (hue (floor (* 4.0 (fract (+ (* plant 0.37) (* bud 0.29))))))
                (lit (smoothstep 0.85 1.0 g))
                (cr (mix 0.45 (if (< hue 1.0) 0.95 (if (< hue 2.0) 0.36 (if (< hue 3.0) 0.74 0.38))) lit))
                (cg (mix 0.47 (if (< hue 1.0) 0.52 (if (< hue 2.0) 0.62 (if (< hue 3.0) 0.5 0.8))) lit))
                (cb (mix 0.5 (if (< hue 1.0) 0.23 (if (< hue 2.0) 1.0 (if (< hue 3.0) 0.96 0.5))) lit)))
            (if (> a 0.01) (vec4 cr cg cb (max a acc.w)) acc))))
        (stem (* 0.78 wood)))
    (rgba
      (mix stem buds.x buds.w)
      (mix stem buds.y buds.w)
      (mix (+ stem 0.03) buds.z buds.w)
      (max wood buds.w))))

;; ── Pieces ──

(def title (text)
  (label text :font-size 20 :color :white :bg :transparent))

(def dim (text)
  (label text :width :fill :wrap true :font-size 12 :color :dim :bg :transparent))

(def meter (fraction color)
  (box :width :fill :height 0.35 :corner-radius 3 :background-color line-color
    (h-stack :width :fill :height :fill :gap 0
      (box :flex (max fraction 0.0001) :height :fill :corner-radius 3 :background-color color)
      (box :flex (max (- 1 fraction) 0.0001) :height :fill :bg :transparent))))

(def number-text (n)
  (if (= n nil) "0" (str (floor n))))

;; "1 sample", "2 samples".
(def counted (n one many)
  (str (number-text n) " " (if (= (floor (or n 0)) 1) one many)))

;; The one action a step wants, in the window's orange.
(def go-button (text key on-click)
  (button text :key key :variant :primary :background-color orange
    :color '(0.086 0.043 0.012 1.0) :on-click on-click))

(def status-line ()
  (if (= library-move.message "")
    (box :width 0 :height 0 :bg :transparent)
    (label library-move.message :key "library-move-message" :width :fill :wrap true
      :font-size 12 :color orange :bg :transparent)))

(def library-summary ()
  (let ((lib library-move.library))
    (if (= (get lib :size) nil)
      (dim "Counting what's in your library…")
      (dim (str "Your library: " (counted (get lib :samples) "sample" "samples") " · "
                (counted (get lib :units) "instrument or effect" "instruments and effects") " · "
                (counted (get lib :presets) "preset" "presets") " · " (get lib :size))))))

;; Where there is no native file dialog (Linux), the path is typed.
(def path-field (key caption value change)
  (if library-move.native-dialogs
    (box :width 0 :height 0 :bg :transparent)
    (h-stack :width :fill :gap 0.4 :align :center
      (label caption :width 8 :font-size 11 :color :dim :bg :transparent)
      (text-input :key key :flex 1 :height 1.2 :font-size 12 :value value
        :placeholder "/path/to/library.eseqlib" :on-change change))))

;; ── Steps ──

(def find-step ()
  (v-stack :width :fill :height :fill :gap 0.5
    (v-stack :width :fill :gap 0.15
      (title "Looking nearby")
      (dim "Open Move library on the other computer too."))
    (box :width :fill :flex 1 :bg :transparent
      (lm-sonar :key "library-move-sonar" :width :fill :height :fill))
    (dim "Pairing with a computer nearby comes next. For now, carry your library as one file: save it here, then open it on the other computer.")
    (library-summary)
    (path-field "library-move-save-path" "Save to" library-move.save-path (lambda (v) (set! library-move.save-path v)))
    (path-field "library-move-open-path" "Open from" library-move.open-path (lambda (v) (set! library-move.open-path v)))
    (status-line)
    (h-stack :width :fill :gap 0.5
      (button "Open a library file" :key "library-move-open-file"
        :on-click |x y r| (host-command "library-move-open-file"
                            (if library-move.native-dialogs (dict) (dict :path library-move.open-path))))
      (box :flex 1 :bg :transparent)
      (go-button "Save as a file" "library-move-save"
        |x y r| (host-command "library-move-save"
                  (if library-move.native-dialogs (dict) (dict :path library-move.save-path)))))))

(def review-row (row i)
  (h-stack :key (str "library-move-row-" i) :width :fill :gap 0.5 :align :center :padding 0.25
    (v-stack :flex 1 :gap 0.05
      (label (get row :label) :font-size 14 :color :white :bg :transparent)
      (if (= (get row :detail) "")
        (box :width 0 :height 0 :bg :transparent)
        (label (get row :detail) :font-size 11 :color :dim :bg :transparent)))
    (label (if (= (get row :label) "Tags, titles, favorites, packs")
             "combined"
             (str (number-text (get row :count)) " new"))
      :font-size 12 :color :dim :bg :transparent)))

(def names (items) (reduce |acc s| (if (= acc "") s (str acc ", " s)) "" items))

(def flags ()
  (v-stack :width :fill :gap 0.35
    (if (empty? library-move.replaced)
      (box :width 0 :height 0 :bg :transparent)
      (box :key "library-move-replaced" :width :fill :padding 0.4 :corner-radius 8
        :background-color '(0.11 0.1 0.086 1.0) :border-width 1 :border-color '(0.24 0.19 0.14 1.0)
        (label (str (names library-move.replaced) " changed on both computers. The other computer's is newer, so it's used; this one's is kept in previous versions.")
          :width :fill :wrap true :font-size 12 :color :white :bg :transparent)))
    (if (empty? library-move.kept)
      (box :width 0 :height 0 :bg :transparent)
      (box :key "library-move-kept" :width :fill :padding 0.4 :corner-radius 8
        :background-color '(0.11 0.1 0.086 1.0) :border-width 1 :border-color '(0.24 0.19 0.14 1.0)
        (label (str (names library-move.kept) " changed on both computers. This one's is newer, so it stays; the other's is kept in previous versions.")
          :width :fill :wrap true :font-size 12 :color :white :bg :transparent)))))

(def choose-step ()
  (v-stack :width :fill :height :fill :gap 0.4
    (v-stack :width :fill :gap 0.15
      (title (if library-move.nothing-new "Already up to date" "What comes in"))
      (dim (str "From " library-move.file-name ". Only what's different is listed.")))
    (scroll :key "library-move-rows" :width :fill :flex 1
      (v-stack :width :fill :gap 0.1
        (each library-move.rows |row i| (review-row row i))
        (flags)))
    (status-line)
    (h-stack :width :fill :gap 0.5 :align :center
      (label (if library-move.nothing-new
               "Everything in this file is already here."
               (str library-move.arriving " arriving. Nothing is deleted."))
        :font-size 12 :color :dim :bg :transparent)
      (box :flex 1 :bg :transparent)
      (button "Back" :key "library-move-back" :on-click |x y r| (set! library-move.step "find"))
      (if library-move.nothing-new
        (box :width 0 :height 0 :bg :transparent)
        (go-button "Move" "library-move-go" |x y r| (host-command "library-move-import" (dict)))))))

(def flow-step (heading sub)
  (v-stack :width :fill :height :fill :gap 0.45
    (h-stack :width :fill :align :center
      (label heading :font-size 13 :color :dim :bg :transparent)
      (box :flex 1 :bg :transparent)
      (label (if (>= library-move.progress 1) "Putting everything in place…" library-move.moved)
        :key "library-move-moved" :font-size 13 :color :dim :bg :transparent))
    (meter library-move.progress orange)
    (box :width :fill :flex 1 :corner-radius 10 :background-color card-bg
      (lm-flow :key "library-move-flow" :width :fill :height :fill
        :progress library-move.progress :moving (if (< library-move.progress 1) 1 0) :merged 0))
    (dim sub)
    (status-line)))

(def saved-step ()
  (v-stack :width :fill :height :fill :gap 0.45
    (title "Saved")
    (dim (str library-move.file-name " · " library-move.moved))
    (box :width :fill :flex 1 :corner-radius 10 :background-color card-bg
      (lm-flow :key "library-move-flow" :width :fill :height :fill :progress 1 :moving 0 :merged 0))
    (dim "Open it with File › Move Library… on the other computer. Only what that computer is missing comes in.")
    (label library-move.file-path :width :fill :wrap true :font-size 10 :color :dim :bg :transparent)
    (h-stack :width :fill
      (box :flex 1 :bg :transparent)
      (go-button "Done" "library-move-done" |x y r| (close)))))

(def arrive-step ()
  (v-stack :width :fill :height :fill :gap 0.45
    (v-stack :width :fill :gap 0.15
      (title "Your library is here")
      (dim (str (counted library-move.arrived-samples "sample" "samples") " and "
                (counted library-move.arrived-units "instrument or effect" "instruments and effects") " came in · "
                library-move.arrived-size)))
    (box :width :fill :flex 1 :corner-radius 10 :background-color card-bg
      (lm-flow :key "library-move-flow" :width :fill :height :fill :progress 1 :moving 0 :merged library-move.bloom))
    (label "Instruments and effects" :font-size 11 :color :dim :bg :transparent)
    (box :width :fill :height 4 :corner-radius 10 :background-color card-bg
      (lm-garden :key "library-move-garden" :width :fill :height :fill
        :bloom library-move.bloom :count library-move.arrived-units))
    (dim "Each instrument compiles for this computer the first time it plays.")
    (if (= library-move.previous "")
      (box :width 0 :height 0 :bg :transparent)
      (label (str "Versions set aside: " library-move.previous) :width :fill :wrap true
        :font-size 10 :color :dim :bg :transparent))
    (h-stack :width :fill
      (box :flex 1 :bg :transparent)
      (go-button "Done" "library-move-done" |x y r| (close)))))

(def body ()
  (let ((step library-move.step))
    (v-stack :width :fill :height :fill :gap 0.5
      (h-stack :width :fill :align :center
        (label "Move library" :font-size 13 :color :dim :bg :transparent)
        (box :flex 1 :bg :transparent)
        (button "×" :key "library-move-close" :on-click |x y r| (close)))
      (box :width :fill :flex 1 :bg :transparent
        (cond
          ((= step "choose") (choose-step))
          ((= step "move") (flow-step "Arriving from the library file" "Copies come in; nothing here is removed."))
          ((= step "saving") (flow-step "Saving your library" "Writing every sample, instrument and effect into one file."))
          ((= step "saved") (saved-step))
          ((= step "arrive") (arrive-step))
          (else (find-step)))))))

(def panel ()
  (modal :is-open library-move.open :on-close (lambda () (close)) :width-px 1080 :height-px 980
    (box :debug-name "library-move-panel" :key "library-move-panel" :width :fill :height :fill
      :padding 0.6 :background-color panel-bg
      (if library-move.open (body) (box :width 0 :height 0 :bg :transparent)))))
