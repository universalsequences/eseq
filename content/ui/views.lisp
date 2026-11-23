;; Views: whole window layouts under a name, switched from a rail of tabs
;; on the left (Rex / terminal-multiplexer style). Experimental; off until
;; `eseq.seq-layout/views-rail` is turned on.
;;
;; A view owns only its split tree (`select-view`, a host native); buffers
;; are shared, so the same *sequencer* or *mixer* can sit in any number of
;; views. "main" is the factory layout, still driven by seq-layout's
;; set-layout calls; every other view keeps whatever splits it was given.
;; Each view's tree carries the *views* rail in its left column, so the rail
;; looks the same from every view.
;;
;; Kind instances (neural, jaki, ... added to a project) are views of their
;; own while the rail is on: each instance's registered tab (the one it
;; adds to the sequencer tile otherwise, eseq.seq-step-tabs) becomes a view
;; holding its buffer, and leaves the sequencer tile's tab strip.

(module eseq.views)
(import eseq.seq-core-state)
(import eseq.seq-layout :as layout)
(import eseq.seq-step-tabs :as tabs)
(import eseq.kinds :refer (transport song))

(export new-view
        add-view
        def-buffer-icon
        show-view
        close-view
        next-view
        previous-view
        views
        current-view-name)

;; The views made here, in rail order (kind instances come from the tab
;; registry instead, see `all-views`). :name is the host view name, :label
;; what the tab shows, :icon the tab chip's defwidget (nil: the first buffer
;; with an icon) and :body the view's layout spec without the rail (nil for
;; main, which seq-layout builds).
(defstate views (list (dict :name "main" :label "Main" :icon "seq-tab-icon" :body nil)))

;; ── Buffer icons ────────────────────────────────────────────────────────
;; A view's tab shows the icon of what it holds, the others stacked behind
;; it (as a multiplexer tab shows a pane with several apps). Buffers without
;; an icon here do not count (the rail, the transport, footers).
;; A package adds its own: (eseq.views/def-buffer-icon "*my-view*" "my-icon" '(0.9 0.3 0.6))
;; An entry's optional :border draws a bezel round its chip (Keys: a dark
;; face in a lighter rim, like Rex's terminal icon).

;; The chip glyphs follow the transport's panel icons (mix-panel-icon,
;; fx-panel-icon, arrangement-view-icon), scaled from their wide 3.5x1.5
;; boxes up to the chip's square, the Seq grid's extent.
(defwidget mixer-chip-icon
  :width 1 :height 1
  :state (selected)
  :shader
  ;; Three vertical faders: thin tracks, caps at different heights.
  (let ((fg (rgba 1 1 1 1)))
    (sdf/layer
      (sdf/fill (sdf/translate -0.65 0.0 (sdf/rounded-rect 0.09 0.79 0.054)) fg)
      (sdf/fill (sdf/translate 0.0 0.0 (sdf/rounded-rect 0.09 0.79 0.054)) fg)
      (sdf/fill (sdf/translate 0.65 0.0 (sdf/rounded-rect 0.09 0.79 0.054)) fg)
      (sdf/fill (sdf/translate -0.65 0.29 (sdf/rounded-rect 0.22 0.13 0.072)) fg)
      (sdf/fill (sdf/translate 0.0 -0.36 (sdf/rounded-rect 0.22 0.13 0.072)) fg)
      (sdf/fill (sdf/translate 0.65 0.07 (sdf/rounded-rect 0.22 0.13 0.072)) fg))))

(defwidget device-chip-icon
  :width 1 :height 1
  :state (selected)
  :shader
  ;; Two knobs: outlined dials with pointers at different settings.
  (let ((fg (rgba 1 1 1 1)))
    (sdf/layer
      (sdf/fill (sdf/translate -0.47 0.03 (- (abs (sdf/circle 0.4)) 0.095)) fg)
      (sdf/fill (sdf/translate -0.47 0.03 (- (sdf/line 0.0 0.0 -0.2 -0.23) 0.095)) fg)
      (sdf/fill (sdf/translate 0.47 0.03 (- (abs (sdf/circle 0.4)) 0.095)) fg)
      (sdf/fill (sdf/translate 0.47 0.03 (- (sdf/line 0.0 0.0 0.25 -0.16) 0.095)) fg))))

(defwidget browser-chip-icon
  :width 1 :height 1
  :state (selected)
  :shader
  (let ((fg (rgba 1 1 1 1)))
    (sdf/layer
      (sdf/fill (sdf/translate 0.0 -0.5 (sdf/rounded-rect 0.75 0.1 0.08)) fg)
      (sdf/fill (sdf/translate 0.0 0.0 (sdf/rounded-rect 0.75 0.1 0.08)) fg)
      (sdf/fill (sdf/translate 0.0 0.5 (sdf/rounded-rect 0.75 0.1 0.08)) fg))))

(defwidget piano-chip-icon
  :width 1.25 :height 1
  :state (selected)
  :shader
  ;; Rex's terminal chip, as a keyboard: a charcoal chip (its fill in
  ;; buffer-icons) holding five ivory keys, slightly rounded, the C# D# and
  ;; F# black keys over their tops (the E-F gap has none, so it reads as a
  ;; keyboard), and one key held down in pink, the way the terminal glyph
  ;; carries its one accent. Wider than tall: it spans the chip.
  (let ((ivory (rgba 0.93 0.92 0.89 1))
        (held (rgba 0.98 0.42 0.62 1))
        (ebony (rgba 0.08 0.08 0.09 1))
        (key-w (* width 0.33)))
    (sdf/layer
      (sdf/fill (sdf/translate (* -2.0 key-w) 0.0 (sdf/rounded-rect (* 0.42 key-w) 0.7 (* 0.14 key-w))) ivory)
      (sdf/fill (sdf/translate (* -1.0 key-w) 0.0 (sdf/rounded-rect (* 0.42 key-w) 0.7 (* 0.14 key-w))) ivory)
      (sdf/fill (sdf/translate 0.0 0.0 (sdf/rounded-rect (* 0.42 key-w) 0.7 (* 0.14 key-w))) held)
      (sdf/fill (sdf/translate (* 1.0 key-w) 0.0 (sdf/rounded-rect (* 0.42 key-w) 0.7 (* 0.14 key-w))) ivory)
      (sdf/fill (sdf/translate (* 2.0 key-w) 0.0 (sdf/rounded-rect (* 0.42 key-w) 0.7 (* 0.14 key-w))) ivory)
      (sdf/fill (sdf/translate (* -1.5 key-w) -0.29 (sdf/rounded-rect (* 0.27 key-w) 0.41 (* 0.1 key-w))) ebony)
      (sdf/fill (sdf/translate (* -0.5 key-w) -0.29 (sdf/rounded-rect (* 0.27 key-w) 0.41 (* 0.1 key-w))) ebony)
      (sdf/fill (sdf/translate (* 1.5 key-w) -0.29 (sdf/rounded-rect (* 0.27 key-w) 0.41 (* 0.1 key-w))) ebony))))

(defwidget arrangement-chip-icon
  :width 1 :height 1
  :state (selected)
  :shader
  ;; Three staggered clips on three lanes.
  (let ((fg (rgba 1 1 1 1)))
    (sdf/layer
      (sdf/fill (sdf/translate -0.28 -0.45 (sdf/rounded-rect 0.48 0.11 0.11)) fg)
      (sdf/fill (sdf/translate -0.11 0.0 (sdf/rounded-rect 0.64 0.11 0.11)) fg)
      (sdf/fill (sdf/translate 0.06 0.45 (sdf/rounded-rect 0.81 0.11 0.11)) fg))))

(defstate buffer-icons
  (list (dict :buffer "*sequencer*" :icon "seq-tab-icon" :fill '(0.16 0.47 0.98))
        (dict :buffer "*mixer*" :icon "mixer-chip-icon" :fill '(0.22 0.74 0.42))
        (dict :buffer "*fx*" :icon "device-chip-icon" :fill '(0.98 0.55 0.18))
        (dict :buffer "*samples*" :icon "browser-chip-icon" :fill '(0.6 0.48 0.95))
        (dict :buffer "*piano-roll*" :icon "piano-chip-icon" :fill '(0.11 0.115 0.13) :border '(0.36 0.37 0.4))
        (dict :buffer "*arrangement*" :icon "arrangement-chip-icon" :fill '(0.2 0.72 0.78))))

(def def-buffer-icon (buffer icon fill)
  (set! buffer-icons
    (append (filter (lambda (e) (not (= e.buffer buffer))) buffer-icons)
            (list (dict :buffer buffer :icon icon :fill fill)))))

(def buffer-icon (buffer)
  (first (filter (lambda (e) (= e.buffer buffer)) buffer-icons)))

;; The buffers a layout spec shows, in tree order. A split is
;; (:rows|:cols [:key value ...] ratio child ratio child ...): a child is
;; whatever follows a ratio, so option values are never mistaken for one.
(def spec-buffers (spec)
  (if (string? spec)
    (list spec)
    (if (list? spec)
      (if (= (first spec) :buf)
        (list (nth spec 1))
        (spec-children (rest spec) false))
      (list))))

(def spec-children (items after-ratio)
  (if (= (len items) 0)
    (list)
    (let ((x (first items)))
      (append (if (and after-ratio (not (number? x))) (spec-buffers x) (list))
              (spec-children (rest items) (number? x))))))

;; Whether `spec` shows `buffer`.
(def spec-has? (spec buffer)
  (> (len (filter (lambda (b) (= b buffer)) (spec-buffers spec))) 0))

;; The icons of what a view holds, one per icon, in tree order.
(def unique-icons (entries seen)
  (if (= (len entries) 0)
    (list)
    (let ((e (first entries)))
      (if (> (len (filter (lambda (i) (= i e.icon)) seen)) 0)
        (unique-icons (rest entries) seen)
        (append (list e) (unique-icons (rest entries) (append seen (list e.icon))))))))

(def view-icons (v)
  (let ((shown (view-buffers v.name))
        (spec (if (= v.name "main") layout/main-layout-spec (view-body v))))
    ;; What its tiles show, once it has them; before that, its spec.
    (unique-icons (filter (lambda (e) e) (map any-buffer-icon (if shown shown (spec-buffers spec))))
                  (list))))

;; A kind instance's buffer shows its kind's icon; any other, its
;; registered one.
(def any-buffer-icon (b)
  (let ((v (first (filter (lambda (v) (= v.body b)) (all-instance-views)))))
    (if v
      (dict :icon (instance-icon v.instance) :fill (instance-icon-fill v.instance) :border nil)
      (buffer-icon b))))
(defstate current-view-name "main")
;; Bumped on every view switch: each view's tree holds its own *views* rail
;; tile, and a new one can come up with a layout retained from before the
;; rail last changed (a kind added since); re-rendering on the switch keeps
;; every view's rail current.
(defstate rail-revision 0)
(defstate view-counter 0)

(defcustom new-view-buffer "*sequencer*"
  :type :string
  :doc "Buffer a new view (Cmd+T) starts with.")

(def index-in (names name i)
  (if (= (len names) 0)
    -1
    (if (= (first names) name) i (index-in (rest names) name (+ i 1)))))

;; Bodies changed by dragging tiles between views, as (name body) pairs: a
;; kind instance's view starts from the tab registry's buffer, so its new
;; arrangement has to live here.
(defstate body-overrides (list))

;; The rail's order below Main, by view name, as tabs are dragged; views not
;; in it follow in their own order.
(defstate view-order (list))

;; The right-click menu on a rail tab: the view it is for (nil: closed) and
;; where it opens, in the rail's cells.
(defstate tab-menu-view nil)
(defstate tab-menu-col 0)
(defstate tab-menu-row 0)

;; Names given with Rename View (right-click a tab), as (name label) pairs.
(defstate label-overrides (list))

;; Each kind instance's tab as a view, while the rail is on.
(def all-instance-views ()
  (if layout/views-rail
    (map (lambda (tab)
           (let ((id (tabs/seq-step-tab-instance-id tab)))
             (dict :name (str "instance:" id) :label (nth tab 0) :icon nil
                   :body (tabs/seq-step-tab-buffer tab) :instance id)))
         (filter tabs/seq-instance-step-tab? tabs/seq-registered-step-tabs))
    (list)))

;; Kind instances whose only tile was moved into another view: their own
;; view is gone while that view still holds the buffer (closing the tile
;; there brings it back).
(defstate merged-views (list))

(def held-elsewhere? (name buffer)
  (let ((bodies (append (map (lambda (o) (nth o 1))
                             (filter (lambda (o) (not (= (first o) name))) body-overrides))
                        (filter (lambda (b) b) (map (lambda (v) v.body) (rest views))))))
    (> (len (filter (lambda (b) (spec-has? b buffer)) bodies)) 0)))

(def merged? (v)
  (and (> (len (filter (lambda (n) (= n v.name)) merged-views)) 0)
       (held-elsewhere? v.name v.body)))

;; The instance views the rail lists.
(def instance-views ()
  (filter (lambda (v) (not (merged? v))) (all-instance-views)))

(def named? (names name) (> (len (filter (lambda (n) (= n name)) names)) 0))

;; `vs` in rail order: those dragged into place first, in that order.
(def in-rail-order (vs)
  (append (filter (lambda (v) v)
                  (map (lambda (n) (first (filter (lambda (v) (= v.name n)) vs))) view-order))
          (filter (lambda (v) (not (named? view-order v.name))) vs)))

;; Every view in rail order: main, then the kind instances and the views
;; made with Cmd+T / add-view, as dragged.
(def all-views ()
  (cons (first views) (in-rail-order (append (instance-views) (rest views)))))

(def take-n (xs n) (if (or (<= n 0) (= (len xs) 0)) (list) (cons (first xs) (take-n (rest xs) (- n 1)))))
(def drop-n (xs n) (if (or (<= n 0) (= (len xs) 0)) xs (drop-n (rest xs) (- n 1))))

;; Drag a rail tab onto another to move it there: above the target when
;; dropped on its upper half, else below (onto Main: first under it).
(def move-view-tab (name target below)
  (let ((names (filter (lambda (n) (not (= n name))) (map (lambda (v) v.name) (rest (all-views))))))
    (when (not (= name target))
      (do
        (set! view-order
          (if (= target "main")
            (cons name names)
            (let ((at (+ (index-in names target 0) (if below 1 0))))
              (append (take-n names at) (cons name (drop-n names at))))))
        (set! rail-revision (+ rail-revision 1))))))

(def find-view (name)
  (first (filter (lambda (v) (= v.name name)) (all-views))))


(def body-override (name)
  (first (filter (lambda (o) (= (first o) name)) body-overrides)))

(def view-body (v)
  (let ((o (body-override v.name)))
    (if o (nth o 1) v.body)))

(def view-label (v)
  (let ((o (first (filter (lambda (o) (= (first o) v.name)) label-overrides))))
    (if o (nth o 1) v.label)))

(def rename-view (name label)
  (do
    (set! label-overrides (cons (list name label)
                                (filter (lambda (o) (not (= (first o) name))) label-overrides)))
    (set! rail-revision (+ rail-revision 1))))

(def restore-view-label (name)
  (do
    (set! label-overrides (filter (lambda (o) (not (= (first o) name))) label-overrides))
    (set! rail-revision (+ rail-revision 1))))

;; Right-click a view's tab: the command palette as a rename prompt, with
;; the view's other actions under the field.
(def view-tab-menu (v)
  (palette-prompt "Rename View"
    :placeholder (view-label v)
    :on-submit (lambda (text) (rename-view v.name text))
    :actions (append
               (list (dict :label "Restore Default Title" :on-select (lambda () (restore-view-label v.name))))
               (if (= v.name "main")
                 (list)
                 (list (dict :label "Close View" :on-select (lambda () (close-view v.name))))))))

(def view-index (name)
  (index-in (map (lambda (v) v.name) (all-views)) name 0))

;; ── The tab menu (right-click a rail tab) ─────────────────────────────
(def open-tab-menu (v event)
  (do
    (set! tab-menu-col (get event :col))
    (set! tab-menu-row (get event :row))
    (set! tab-menu-view v.name)
    (set! rail-revision (+ rail-revision 1))))

(def close-tab-menu ()
  (do
    (set! tab-menu-view nil)
    (set! rail-revision (+ rail-revision 1))))

;; Run a menu item: the menu closes first.
(def tab-menu-run (f)
  (do (close-tab-menu) (f)))

;; The view next to `name` below Main (-1 above, 1 below), or nil.
(def neighbour-view (name step)
  (let ((names (map (lambda (v) v.name) (rest (all-views)))))
    (let ((at (+ (index-in names name 0) step)))
      (if (and (>= at 0) (< at (len names))) (nth names at) nil))))

(def tab-menu-entries (v)
  (let ((above (neighbour-view v.name -1))
        (below (neighbour-view v.name 1))
        (movable (not (= v.name "main"))))
    (append
      (list (menu-item "Rename Tab…" :key "tab-menu-rename"
              :on-select (lambda (e) (tab-menu-run (lambda () (view-tab-menu v))))))
      (if (and movable (or above below))
        (list (menu-separator :key "tab-menu-sep-move"))
        (list))
      (if (and movable above)
        (list (menu-item "Move Tab Up" :key "tab-menu-up"
                :on-select (lambda (e) (tab-menu-run (lambda () (move-view-tab v.name above false))))))
        (list))
      (if (and movable below)
        (list (menu-item "Move Tab Down" :key "tab-menu-down"
                :on-select (lambda (e) (tab-menu-run (lambda () (move-view-tab v.name below true))))))
        (list))
      (if movable
        (list (menu-separator :key "tab-menu-sep-close")
              (menu-item "Close Tab" :key "tab-menu-close"
                :on-select (lambda (e) (tab-menu-run (lambda () (close-view v.name))))))
        (list)))))

;; A view body written with bare buffer names gets the factory's tiles:
;; each name becomes its seq-layout tile (status line hidden, fixed mixer /
;; device heights) and each split gets the factory gap. A split of three or
;; more panes becomes nested two-pane splits folded from the left, as the
;; factory layout nests them: ((a b) c). (A split's minimum size ignores
;; its own gap, so two fixed-height panes inside one inner split lose a gap
;; of height; the left fold keeps a flexible pane in every inner split.)

;; A split's items as (list pairs options): each pair a ratio and its child,
;; options the :key value pairs (whatever is neither a ratio nor a child).
(def split-parts (items pairs opts)
  (if (= (len items) 0)
    (list pairs opts)
    (let ((x (first items))
          (more (rest items)))
      (if (number? x)
        (split-parts (rest more) (append pairs (list (list x (first more)))) opts)
        (if (or (string? x) (list? x))
          (split-parts more pairs opts)
          (split-parts (rest more) pairs (append opts (list x (first more)))))))))

(def flatten-pairs (pairs)
  (if (= (len pairs) 0)
    (list)
    (append (first pairs) (flatten-pairs (rest pairs)))))

(def ratio-sum (pairs)
  (if (= (len pairs) 0) 0 (+ (first (first pairs)) (ratio-sum (rest pairs)))))

(def drop-last (xs)
  (if (<= (len xs) 1) (list) (cons (first xs) (drop-last (rest xs)))))

(def nest-split (head opts inner-opts pairs)
  (if (<= (len pairs) 2)
    (append (cons head opts) (flatten-pairs pairs))
    (let ((front (drop-last pairs))
          (back (nth pairs (- (len pairs) 1))))
      (append (cons head opts)
              (list (ratio-sum front) (nest-split head inner-opts inner-opts front)
                    (first back) (nth back 1))))))

(def tile-spec (spec)
  (if (string? spec)
    (layout/buffer-tile-spec spec)
    (if (and (list? spec) (not (= (first spec) :buf)))
      (let ((parts (split-parts (rest spec) (list) (list))))
        (let ((pairs (map (lambda (p) (list (first p) (tile-spec (nth p 1)))) (first parts)))
              (opts (nth parts 1))
              (gap (list :gap layout/tile-gap)))
          (nest-split (first spec)
            (if (> (len (filter (lambda (x) (= x :gap)) opts)) 0) opts (append gap opts))
            gap
            pairs)))
      spec)))

;; The tree for a view's body, with the rail when it is showing.
(def view-tree (body)
  (layout/with-views-rail (tile-spec body)))

;; Which views have a tree, and whether it was built with the rail: a plain
;; global (no repaint hangs on it). A view without one is built from its
;; body; one built the other way round is rebuilt.
(def built-views (list))

(def built-rail (name)
  (let ((hit (first (filter (lambda (b) (= (first b) name)) built-views))))
    (if hit (nth hit 1) nil)))

(def mark-built (name)
  (set! built-views (cons (list name (layout/rail-signature))
                          (filter (lambda (b) (not (= (first b) name))) built-views))))

;; A view's new body; it is rebuilt the next time it shows.
(def set-view-body (name body)
  (do
    (set! body-overrides (cons (list name body)
                               (filter (lambda (o) (not (= (first o) name))) body-overrides)))
    (set! built-views (filter (lambda (b) (not (= (first b) name))) built-views))
    ;; The rail's icons and which views it lists follow the bodies.
    (set! rail-revision (+ rail-revision 1))))

;; Show a view, building or rebuilding its tree when needed; main follows
;; set-layout on its own. A name no longer listed (a closed instance) falls
;; back to main.
(def show-view (name)
  (let ((v (find-view name)))
    (do
      (set! rail-revision (+ rail-revision 1))
      (if (or (= name "main") (not v))
        (do (set! current-view-name "main") (select-view "main"))
        (do
          (set! current-view-name name)
          (if (= (built-rail name) (layout/rail-signature))
            (select-view name)
            (do (select-view name (view-tree (view-body v))) (mark-built name))))))))

;; The rail was shown or hidden: rebuild the view showing (main relays out
;; through seq-layout's observer). `rail-seen` is a plain global so writing
;; it does not re-run the observer; the first run only records the value.
(def rail-seen nil)

(observe
  (let ((showing (layout/rail-signature)))
    (do
      (when (and rail-seen (not (= rail-seen showing)) (not (= current-view-name "main")))
        (show-view current-view-name))
      (set! rail-seen showing))))

(def new-view ()
  (let ((n (+ view-counter 1))
        (name (str "view-" (+ view-counter 1))))
    (do
      (set! view-counter n)
      (set! views (append views (list (dict :name name :label (str "View " n) :icon nil
                                            :body new-view-buffer))))
      (show-view name))))

;; Close a view. A kind instance's view closes like its tab did: the
;; instance, its buffer and its state live on (deleting one is a menu
;; action), and it comes back when the instance is opened again.
(def close-view (name)
  (let ((v (find-view name)))
    (when (and v (not (= name "main")))
      (do
        (when (= name current-view-name) (show-view "main"))
        (delete-view name)
        (set! built-views (filter (lambda (b) (not (= (first b) name))) built-views))
        (if v.instance
          (tabs/seq-unregister-step-sequencer-tab v.body)
          (set! views (filter (lambda (w) (not (= w.name name))) views)))))))

(def step-view (delta)
  (let ((all (all-views))
        (count (len (all-views))))
    (when (> count 1)
      (let ((v (nth all (mod (+ (view-index current-view-name) delta count) count))))
        (show-view v.name)))))

(def next-view () (step-view 1))
(def previous-view () (step-view -1))

;; A view from a layout spec (without the rail), e.g. from init.lisp:
;; (eseq.views/add-view "mix" "Mixer + FX" (list :rows 0.5 "*sequencer*" 0.5 "*mixer*"))
(def add-view (name label body)
  (do
    (set! views (append (filter (lambda (v) (not (= v.name name))) views)
                        (list (dict :name name :label label :icon nil :body body))))
    (set! built-views (filter (lambda (b) (not (= (first b) name))) built-views))
    (show-view name)))

;; ── Moving tiles between views ─────────────────────────────────────────
;; A tile dragged (by its header, or a one-buffer view's rail tab) onto a
;; view's tab in the rail joins that view, split beside what it holds; the
;; view it came from loses it unless it was all that view held.

;; `spec` without the pane showing `buffer` (nil when nothing is left); a
;; split left with one pane becomes that pane.
(def spec-without (spec buffer)
  (if (string? spec)
    (if (= spec buffer) nil spec)
    (if (and (list? spec) (= (first spec) :buf))
      (if (= (nth spec 1) buffer) nil spec)
      (if (list? spec)
        (let ((parts (split-parts (rest spec) (list) (list))))
          (let ((kept (filter (lambda (p) (nth p 1))
                              (map (lambda (p) (list (first p) (spec-without (nth p 1) buffer)))
                                   (first parts)))))
            (if (= (len kept) 0)
              nil
              (if (= (len kept) 1)
                (nth (first kept) 1)
                (append (cons (first spec) (nth parts 1)) (flatten-pairs kept))))))
        spec))))


;; A view whose last tile moved out goes away: a kind instance's merges
;; (its tab comes back when the tile leaves the view it went to), a made
;; view is deleted.
(def drop-emptied-view (name)
  (let ((v (find-view name)))
    (when (and v (not (= name "main")))
      (do
        (delete-view name)
        (set! built-views (filter (lambda (b) (not (= (first b) name))) built-views))
        (set! body-overrides (filter (lambda (o) (not (= (first o) name))) body-overrides))
        (if v.instance
          (set! merged-views (cons name (filter (lambda (n) (not (= n name))) merged-views)))
          (set! views (filter (lambda (w) (not (= w.name name))) views)))
        (set! rail-revision (+ rail-revision 1))))))

;; The view showing gives `buffer` up: the pane leaves its spec, or, when
;; it was all the view held, the view goes. Main's factory layout keeps it.
(def release-from-current-view (buffer)
  (let ((source (find-view current-view-name))
        (name current-view-name))
    (when (and source (not (= name "main")))
      (let ((left (spec-without (view-body source) buffer)))
        (if left
          (set-view-body name left)
          (drop-emptied-view name))))))

;; `buffer` moves into view `name`, split beside what it holds, and `name`
;; shows.
(def move-buffer-to-view (buffer name)
  (let ((target (find-view name))
        (from current-view-name))
    (when (and target buffer (not (= name "main")) (not (= name from))
               (not (spec-has? (view-body target) buffer)))
      (do
        (set-view-body name (list :cols 0.5 (view-body target) 0.5 buffer))
        (show-view name)
        (let ((current name))
          (do
            (set! current-view-name from)
            (release-from-current-view buffer)
            (set! current-view-name current)))))))

;; A tile dropped on the New view tab gets a view of its own.
(def move-buffer-to-new-view (buffer)
  (let ((n (+ view-counter 1))
        (from current-view-name))
    (do
      (set! view-counter n)
      (set! views (append views (list (dict :name (str "view-" n) :label (str "View " n)
                                            :icon nil :body buffer))))
      (show-view (str "view-" n))
      (set! current-view-name from)
      (release-from-current-view buffer)
      (set! current-view-name (str "view-" n)))))

(def dropped-buffer (event) (get (get event :payload) :buffer))

;; ── Kind tile headers ──────────────────────────────────────────────────
;; A kind instance's tile gets a Rex-style header: its chip and title, then
;; expand and close. It is an ordinary buffer header (`set-buffer-header`,
;; the step strip's footer twin) on the instance's buffer, so it shows in
;; whichever view holds that buffer. Each instance needs its own title, and
;; `effect-buffer` takes a literal name, so the observer below renders one
;; header buffer per instance (`render-widget-to-buffer`) whenever what it
;; shows changes. The bar between the title and the buttons is the handle a
;; tile drag will start from.

(defwidget header-expand-icon
  :width 1 :height 1
  :state (expanded)
  :shader
  ;; Two corner brackets pointing out (in: expanded, pointing back in).
  (let ((fg (rgba 0.62 0.63 0.67 1))
        (o (if (= expanded 1) 0.12 0.62))
        (i (if (= expanded 1) 0.62 0.12)))
    (sdf/layer
      (sdf/fill (- (sdf/line (- 0 o) (- 0 o) (- 0 i) (- 0 i)) 0.07) fg)
      (sdf/fill (- (sdf/line (- 0 o) (- 0 o) (- 0 o) (- 0 0.25)) 0.07) fg)
      (sdf/fill (- (sdf/line (- 0 o) (- 0 o) (- 0 0.25) (- 0 o)) 0.07) fg)
      (sdf/fill (- (sdf/line o o i i) 0.07) fg)
      (sdf/fill (- (sdf/line o o o 0.25) 0.07) fg)
      (sdf/fill (- (sdf/line o o 0.25 o) 0.07) fg))))

(defwidget header-close-icon
  :width 1 :height 1
  :state (active)
  :shader
  (let ((fg (rgba 0.62 0.63 0.67 1)))
    (sdf/layer
      (sdf/fill (- (sdf/line -0.5 -0.5 0.5 0.5) 0.07) fg)
      (sdf/fill (- (sdf/line -0.5 0.5 0.5 -0.5) 0.07) fg))))

(defcustom kind-header-rows 1.9
  :type :number :min 1.4 :max 3 :step 0.1
  :doc "Height (cells) of a kind instance tile's header.")

;; The view expanded to one of its tiles, as (list view-name buffer), or nil.
(defstate expanded-tile nil)

(def tile-expanded? (buffer)
  (and expanded-tile (= (first expanded-tile) current-view-name) (= (nth expanded-tile 1) buffer)))

;; Expand a tile to the whole view (the rail stays), or put the view back.
(def toggle-expand-tile (buffer)
  (let ((v (find-view current-view-name)))
    (when (and v (not (= current-view-name "main")))
      (if (tile-expanded? buffer)
        (do (set! expanded-tile nil)
            (select-view current-view-name (view-tree (view-body v))))
        (do (set! expanded-tile (list current-view-name buffer))
            (select-view current-view-name (view-tree buffer)))))))

;; Close a tile: a view that holds only it closes; otherwise the tile leaves
;; the view (its spec loses that pane).
(def close-tile (buffer)
  (let ((v (find-view current-view-name)))
    (when v
      (if (or (= (view-body v) buffer) (= current-view-name "main"))
        (close-view current-view-name)
        (let ((left (spec-without (view-body v) buffer)))
          (do
            (when left (set-view-body current-view-name left))
            (close-window-for buffer)))))))

(def header-buffer-name (v) (str "*header · " v.name "*"))

;; What a tile drag carries: the buffer, and the tab that follows the
;; pointer while it moves.
(def header-drag-payload (v)
  (dict :buffer v.body :label (view-label v)
        :icon (instance-icon v.instance) :icon-fill (instance-icon-fill v.instance)))

(def kind-header (v)
  (h-stack :key (str "kind-header-" v.name) :width :fill :height :fill :align :center
    :gap 0.6 :padding-left 0.2 :padding-right 1.4
    ;; The title is a handle too (grab it to move the tile, as in Rex).
    (tab :key (str "kind-header-title-" v.name) :label (view-label v)
      :icon (instance-icon v.instance) :icon-fill (instance-icon-fill v.instance)
      :width (+ 7 (* 0.95 (len (view-label v)))) :height kind-header-rows
      :on-right-click (lambda (e) (view-tab-menu v))
      :drag-type "tile" :drag-payload (header-drag-payload v))
    ;; Only the title is a handle (as in Rex); the bar is just space.
    (box :key (str "kind-header-gap-" v.name) :width 0 :flex 1 :height 1)
    (header-expand-icon :width 1.4 :height 1.4
      :expanded (if (tile-expanded? v.body) 1 0)
      :on-click |x y r| (toggle-expand-tile v.body))
    (header-close-icon :width 1.4 :height 1.4 :active 0
      :on-click |x y r| (close-tile v.body))
    ;; Clear of the card's rounded corner.
    (box :width 1.2 :height 1)))

;; Buffers that got a header, so turning the rail off can take them away.
(def headed-buffers (list))

(observe
  (let ((instances (all-instance-views))
        (renamed label-overrides))
    (do
      (for-each (lambda (b) (when (not (> (len (filter (lambda (v) (= v.body b)) instances)) 0))
                              (set-buffer-header b nil)))
                headed-buffers)
      (for-each (lambda (v)
                  (do
                    (render-widget-to-buffer (header-buffer-name v) (kind-header v))
                    (set-buffer-header v.body (header-buffer-name v) :rows kind-header-rows)
                    ;; `/` opens the command palette from the header too.
                    (set-buffer-mode-for (header-buffer-name v) "eseq.sequencer-keys/view-keys")))
                instances)
      (set! headed-buffers (map (lambda (v) v.body) instances)))))

;; ── The rail ────────────────────────────────────────────────────────────

;; The front chip is the view's own icon (a kind instance: its kind's), else
;; its first buffer's; the rest of what it holds stacks behind.
(def view-tab (v)
  (let ((icons (view-icons v))
        (front (if v.instance
                 (dict :icon (instance-icon v.instance) :fill (instance-icon-fill v.instance) :border nil)
                 (if v.icon
                   (first (filter (lambda (e) (= e.icon v.icon)) buffer-icons))
                   (first icons)))))
    (view-tab-with v front
      (filter (lambda (e) (not (and front (= e.icon front.icon)))) icons))))

(def view-tab-with (v front behind)
  (tab :key (str "view-tab-" v.name)
    :label (view-label v)
    :on-right-click (lambda (e) (open-tab-menu v e))
    :icon (if front front.icon v.icon)
    :icon-fill (if front front.fill nil)
    :icon-border (if front front.border nil)
    :icon-stack (map (lambda (e) (dict :icon e.icon :fill e.fill)) behind)
    :selected (= v.name current-view-name)
    :on-select (lambda () (show-view v.name))
    :on-close (if (= v.name "main") nil (lambda () (close-view v.name)))
    ;; Drag a tab up or down the rail to reorder it (Main stays first).
    :drag-type (if (= v.name "main") nil "view-tab")
    :drag-payload (if (= v.name "main") nil (dict :view v.name))
    ;; Drop a tab here to reorder; drop a tile (by its header) here to move
    ;; it into this view (main's layout is the factory's, so it takes none).
    :drop-types (if (= v.name "main") (list "view-tab") (list "view-tab" "tile"))
    :on-drop (lambda (event) (drop-on-view-tab v event))))

(def drop-on-view-tab (v event)
  (if (= (get event :drag-type) "view-tab")
    (move-view-tab (get (get event :payload) :view) v.name (> (get event :v) 0.5))
    (when (not (= v.name "main"))
      (move-buffer-to-view (dropped-buffer event) v.name))))

(def views-rail-body ()
  (do
   rail-revision
   ;; The browser's padding (*samples*' root), so the shared tab row sits
   ;; exactly where it does there and does not jump when the list swaps.
   (v-stack :key "views-rail" :width :fill :height :fill :gap 0.4 :padding 0.15
    ;; The rail's tabs: the eye (this list), then the browser's.
    (eseq.browser/rail-tab-row)
    (v-stack :key "views-rail-list" :width :fill :gap 0.6 :padding 0.25
      (v-stack :key "views-rail-tabs" :width :fill :gap 0.25
        (each (all-views) |v| (view-tab v)))
      (tab :key "views-rail-new" :label "New view" :on-select new-view
        :drop-types (list "tile")
        :on-drop (lambda (event) (move-buffer-to-new-view (dropped-buffer event)))))
    (context-menu :key "views-tab-menu"
      :is-open (if tab-menu-view true false)
      :anchor-col tab-menu-col
      :anchor-row tab-menu-row
      :on-close (lambda () (close-tab-menu))
      (each (let ((v (if tab-menu-view (find-view tab-menu-view) nil)))
              (if v (tab-menu-entries v) (list)))
            |entry| entry)))))

(effect-buffer "*views*"
  (views-rail-body))

;; A tile switched buffer, split, closed or moved: the tabs' icons follow.
(add-hook "view-tiles-changed" "eseq.views/rail"
  (lambda () (set! rail-revision (+ rail-revision 1))))

;; Clicking the rail focuses it: `/` still opens the command palette.
(set-buffer-mode-for "*views*" "eseq.sequencer-keys/view-keys")

(bind-key "s-t" "eseq.views/new-view")
(bind-key "s-]" "eseq.views/next-view")
(bind-key "s-[" "eseq.views/previous-view")

