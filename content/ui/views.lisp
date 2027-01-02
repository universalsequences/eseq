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
(import eseq.view-kit :refer (open-menu! menu-of))
(import eseq.effects.state :as fx-state)

(export new-view
        panel-tray-count
        panel-tray-rows
        dock-buffer-in-main
        close-tile
        add-view
        add-surface-to-view
        saved-state
        restore-state
        def-surface
        def-panel
        def-panel-provider
        undef-panel
        pop-out
        pop-out-beside
        close-current-tile
        instance-buffer
        all-instance-views
        showing-buffers
        pop-in
        popped-out?
        toggle-view-headers
        set-view-body
        def-buffer-icon
        show-view
        def-view-shown-hook
        def-saved-state
        close-view
        drop-view
        view-listed?
        showing-view?
        next-view
        previous-view
        views
        current-view-name
        instance-sidebar
        set-instance-sidebar
        view-sidebar
        toggle-view-sidebar)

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
  ;; Two faders, drawn heavy so they read at chip size: a track each and a
  ;; wide cap, one high and one low.
  (let ((fg (rgba 1 1 1 1)))
    (sdf/layer
      (sdf/fill (sdf/translate -0.5 0.0 (sdf/rounded-rect 0.11 0.9 0.11)) fg)
      (sdf/fill (sdf/translate 0.5 0.0 (sdf/rounded-rect 0.11 0.9 0.11)) fg)
      (sdf/fill (sdf/translate -0.5 -0.38 (sdf/rounded-rect 0.4 0.21 0.12)) fg)
      (sdf/fill (sdf/translate 0.5 0.38 (sdf/rounded-rect 0.4 0.21 0.12)) fg))))

(defwidget device-chip-icon
  :width 1 :height 1
  :state (selected)
  :shader
  ;; One knob: a heavy ring and its pointer.
  (let ((fg (rgba 1 1 1 1)))
    (sdf/layer
      (sdf/fill (- (abs (sdf/circle 0.72)) 0.15) fg)
      (sdf/fill (- (sdf/line 0.0 0.0 0.3 -0.38) 0.15) fg))))

(defwidget browser-chip-icon
  :width 1 :height 1
  :state (selected)
  :shader
  (let ((fg (rgba 1 1 1 1)))
    (sdf/layer
      (sdf/fill (sdf/translate 0.0 -0.6 (sdf/rounded-rect 0.85 0.16 0.16)) fg)
      (sdf/fill (sdf/translate 0.0 0.0 (sdf/rounded-rect 0.85 0.16 0.16)) fg)
      (sdf/fill (sdf/translate 0.0 0.6 (sdf/rounded-rect 0.85 0.16 0.16)) fg))))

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
      (sdf/fill (sdf/translate -0.35 -0.6 (sdf/rounded-rect 0.5 0.17 0.17)) fg)
      (sdf/fill (sdf/translate 0.15 0.0 (sdf/rounded-rect 0.7 0.17 0.17)) fg)
      (sdf/fill (sdf/translate -0.1 0.6 (sdf/rounded-rect 0.55 0.17 0.17)) fg))))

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
    ;; What its tiles show, once it has them; before that, its spec. The
    ;; sidebar (the rail, the browser) is in every view, so it is not one of
    ;; a view's panels.
    (unique-icons (filter (lambda (e) e)
                    (map any-buffer-icon
                         (filter (lambda (b) (not (rail-buffer? b)))
                                 (if shown shown (spec-buffers spec)))))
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
  :doc "Buffer a new view tab starts with.")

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
;; Whether the menu was asked for in the panel tray (the browser's buffer)
;; or on a view's tab (the views section's): it opens where it was asked.
(defstate tab-menu-in-tray false)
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
                   :body (tabs/seq-step-tab-buffer tab) :instance id
                   :sidebar (instance-sidebar id))))
         (filter tabs/seq-instance-step-tab? tabs/seq-registered-step-tabs))
    (list)))

;; The buffer kind instance `id`'s view draws in; nil when it has none.
(def instance-buffer (id)
  (let ((v (first (filter (lambda (i) (= i.instance id)) (all-instance-views)))))
    (if v v.body nil)))

;; The buffers the showing view's own tiles hold (none in Main).
(def showing-buffers ()
  (let ((v (find-view current-view-name)))
    (if (and v (not (= current-view-name "main"))) (spec-buffers (view-body v)) (list))))

;; ── Surfaces ───────────────────────────────────────────────────────────
;; The panels a view can hold beside kind instances: the app's own
;; (sequencer, mixer, device) and any a package registers with
;; `def-surface` (a visualizer, a controller page). There is one of each: a
;; view shows the same mixer Main does (same selection, same scroll), and
;; holding it takes it from no other view. `fixed`: its height is set (the
;; factory's seq-layout tile, or `height` rows), so it docks under what the
;; view holds; a flexible one splits beside it.
(defstate surfaces
  (list (dict :buffer "*sequencer*" :label "Sequencer" :fixed false :height nil :core true)
        (dict :buffer "*mixer*" :label "Mixer" :fixed true :height nil :core true)
        (dict :buffer "*fx*" :label "Device" :fixed true :height nil :core true)))

;; The registered panels the rail's Panels section lists beside the app's
;; own (its "+" adds them), by buffer.
(defstate listed-panels (list))

(def core-surfaces () surfaces)

(def core-surface (buffer)
  (first (filter (lambda (s) (= s.buffer buffer)) surfaces)))

;; Register `buffer` as a surface views can add (their tab's right-click
;; menu), titled `label`. `height` rows fixes its tile's height; without it
;; the tile is flexible. `icon` (a defwidget) and `fill` give its header and
;; tab chip.
(def def-surface (buffer label &key (height nil) (icon nil) (fill nil))
  (do
    (when icon (def-buffer-icon buffer icon fill))
    (set! surfaces
      (append (filter (lambda (s) (not (= s.buffer buffer))) surfaces)
              (list (dict :buffer buffer :label label
                          :fixed (if height true false) :height height :core false))))))

;; Kind instances whose only tile was moved into another view: their own
;; view is gone while that view still holds the buffer (closing the tile
;; there brings it back).
(defstate merged-views (list))

;; Whether a view other than `name` holds `buffer` now: by its rearranged
;; body where it has one, else the body it was made with. (A made view's
;; first body is not what it holds once tiles have moved in or out of it.)
(def held-elsewhere? (name buffer)
  (let ((rearranged (map first body-overrides)))
    (let ((bodies (append (map (lambda (o) (nth o 1))
                               (filter (lambda (o) (not (= (first o) name))) body-overrides))
                          (filter (lambda (b) b)
                                  (map (lambda (v) v.body)
                                       (filter (lambda (v)
                                                 (not (> (len (filter (lambda (n) (= n v.name)) rearranged)) 0)))
                                               (rest views)))))))
      (> (len (filter (lambda (b) (spec-has? b buffer)) bodies)) 0))))

(def merged? (v)
  (and (> (len (filter (lambda (n) (= n v.name)) merged-views)) 0)
       (held-elsewhere? v.name v.body)))

;; The instance views the rail lists.
(def instance-views ()
  (filter (lambda (v) (not (merged? v))) (all-instance-views)))

;; A panel (the app's own, or a listed registered one) as a view of just it.
(def panel-views ()
  (if layout/views-rail
    (map (lambda (s) (dict :name (str "panel:" s.buffer) :label s.label :icon nil
                           :body s.buffer :panel true))
         (filter (lambda (s) (or s.core (> (len (filter (lambda (b) (= b s.buffer)) listed-panels)) 0)))
                 surfaces))
    (list)))

;; A view that stands for one panel or module: always in the rail's Panels
;; section, never rearranged, and what moves out of it is copied, not taken.
(def standing-view? (v) (if (or v.instance (get v :panel)) true false))

(def named? (names name) (> (len (filter (lambda (n) (= n name)) names)) 0))

;; `vs` in rail order: those dragged into place first, in that order.
(def in-rail-order (vs)
  (append (filter (lambda (v) v)
                  (map (lambda (n) (first (filter (lambda (v) (= v.name n)) vs))) view-order))
          (filter (lambda (v) (not (named? view-order v.name))) vs)))

;; Every view in rail order: main and the views made with New Tab / add-view,
;; as dragged (the Views section), then the panels and the modules (the
;; Panels section).
(def all-views ()
  (cons (first views) (append (in-rail-order (rest views)) (panel-views) (instance-views))))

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

;; Whether a view of that name is listed.
(def view-listed? (name)
  (if (find-view name) true false))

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
    (set! tab-menu-in-tray (standing-view? v))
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
  ;; Among the views made here: the Panels section has its own order.
  (let ((names (map (lambda (v) v.name) (in-rail-order (rest views)))))
    (let ((at (+ (index-in names name 0) step)))
      (if (and (>= at 0) (< at (len names))) (nth names at) nil))))

;; Which views have a tree, and whether it was built with the rail: a plain
;; global (no repaint hangs on it). A view without one is built from its
;; body; one built the other way round is rebuilt.
(def built-views (list))

;; Kind instances' sidebar buffers (def-kind :sidebar, spores-spec §8.1),
;; as (id buffer) pairs the host keeps current. An instance view carries
;; its sidebar, so the rail column shows it in place of the browser.
(defstate instance-sidebars (list))

(def instance-sidebar (id)
  (let ((hit (first (filter (lambda (p) (= (first p) id)) instance-sidebars))))
    (if hit (nth hit 1) nil)))

(def set-instance-sidebar (id buffer)
  (let ((others (filter (lambda (p) (not (= (first p) id))) instance-sidebars)))
    (do
      (set! instance-sidebars (if buffer (cons (list id buffer) others) others))
      ;; Built trees hold the old rail column (the instance's own view, or
      ;; any view holding its buffer): rebuild on next show.
      (set! built-views (list))
      (set! rail-revision (+ rail-revision 1))
      ;; The host binds the sidebar after the instance's tab, often with the
      ;; tab already up (a create opens it): rebuild it in place, or it keeps
      ;; the browser until the tab is left and re-entered.
      (when (not (= current-view-name "main"))
        (show-view current-view-name)))))

;; Views whose rail shows the browser although they have a sidebar of
;; their own (the rail's sidebar toggle), by name.
(defstate sidebar-browser-views (list))

;; Swap the showing view's rail column between its own sidebar and the
;; browser. A view without a sidebar is left alone.
(def toggle-view-sidebar ()
  :doc "Swap the rail between this tab's own sidebar and the browser."
  :command "Toggle Tab Sidebar" :group "View"
  (let ((name current-view-name)
        (v (find-view current-view-name)))
    (when (and v (get v :sidebar))
      (do
        (set! sidebar-browser-views
          (if (named? sidebar-browser-views name)
            (filter (lambda (n) (not (= n name))) sidebar-browser-views)
            (cons name sidebar-browser-views)))
        (set! built-views (filter (lambda (b) (not (= (first b) name))) built-views))
        (show-view name)))))

;; `body` with `buffer` added: a fixed-height panel docks under it, anything
;; else splits beside it.
(def body-with (body buffer)
  (let ((s (core-surface buffer)))
    (if (and s s.fixed)
      (let ((share (if (= buffer "*mixer*") (layout/default-mixer-share) 0.3)))
        (list :rows (- 1.0 share) body share buffer))
      (list :cols 0.5 body 0.5 buffer))))

;; Add a panel or a module's buffer to view `name` (it stays wherever else it
;; is), and show the view.
(def add-surface-to-view (name buffer)
  (let ((v (find-view name)))
    (when (and v buffer (not (= name "main")) (not (standing-view? v)))
      (do
        (keep-arrangement v)
        (when (not (spec-has? (view-body v) buffer))
          (set-view-body name (body-with (view-body v) buffer)))
        (show-view name)))))

;; ── Panels a script pops out ───────────────────────────────────────────
;; A script (a package's kind view, an init.lisp) gives a piece of its UI a
;; tile of its own: it names a buffer, says how to draw it, and pops it out
;; beside what the view showing holds. The tile is then any other: it has
;; a header, drags between views, resizes, expands and closes.
;;
;;   (eseq.views/def-panel "*scope · 3*" "Scope" draw-scope self)
;;   (eseq.views/pop-out "*scope · 3*")
;;   (eseq.views/popped-out? "*scope · 3*")   ; in a view: draw it there or here
;;   (eseq.views/pop-in "*scope · 3*")
;;
;; Where a panel sits is saved with the project (it is in its view's body,
;; `saved-state`), under the buffer's name: name it by something that
;; outlives the session (an instance's id). How it draws is not saved, so
;; the script also registers a provider (`def-panel-provider`) that defines
;; its panels by buffer name: a view opened after a load asks it.

;; Panels defined here, as (buffer label) pairs. A plain global: defining
;; one inside an observer must not re-run that observer.
(def script-panels (list))

;; Draw buffer `buffer` with (f arg ...), live (it re-renders as what it
;; reads changes), and register it as a panel titled `label`. Again with
;; the same label: nothing.
(def def-panel (buffer label f &rest args)
  (let ((had (first (filter (lambda (e) (= (first e) buffer)) script-panels))))
    (when (not (and had (= (nth had 1) label)))
      (do
        (apply bind-view-buffer (append (list buffer f) args))
        (set! script-panels
          (cons (list buffer label)
                (filter (lambda (e) (not (= (first e) buffer))) script-panels)))
        (def-surface buffer label)))))

;; The scripts that can define a panel by its buffer's name, as (name f)
;; pairs: (f buffer) calls `def-panel` when the buffer is one of its own and
;; what it draws is there, and does nothing otherwise. A view about to show
;; asks them for each panel it holds that nothing has defined: that is how
;; a panel saved with a project draws again after a load. `name` names the
;; provider; registering it again replaces it. The providers are listeners
;; of a hook, which the VM keeps: a list held here would empty whenever this
;; file is evaluated again without the packages that registered.
(def panel-provider-hook "eseq.views/panel-provider-hook")

(def def-panel-provider (name f)
  (add-hook panel-provider-hook name f))

;; Stop drawing `buffer` and take it off the panels. Views still holding it
;; keep an empty tile: `pop-in` first.
(def undef-panel (buffer)
  (when (> (len (filter (lambda (e) (= (first e) buffer)) script-panels)) 0)
    (do
      (unbind-view-buffer buffer)
      (set! script-panels (filter (lambda (e) (not (= (first e) buffer))) script-panels))
      (set! surfaces (filter (lambda (s) (not (= s.buffer buffer))) surfaces)))))

;; The made views holding `buffer` (Main and the standing views hold no
;; panel of a script's).
(def views-holding (buffer)
  (filter (lambda (v) (spec-has? (view-body v) buffer)) (rest views)))

;; Whether a view holds `buffer`. Read in a view function, it re-runs it as
;; the panel pops out, closes or moves.
(def popped-out? (buffer)
  (> (len (views-holding buffer)) 0))

;; Give `buffer` a tile in the view showing, `share` of its width, at its
;; right. From Main or a module's own view (their layouts are not edited)
;; it opens a new view instead, beside `beside` (the buffer it came from)
;; when given.
(def pop-out (buffer &key (share 0.3) (beside nil))
  (let ((v (find-view current-view-name)))
    (when (not (popped-out? buffer))
      (if (and v (not (= current-view-name "main")) (not (standing-view? v)))
        (do
          (keep-arrangement v)
          (set-view-body v.name (list :cols (- 1 share) (view-body v) share buffer))
          (show-view v.name))
        (let ((n (+ view-counter 1)))
          (do
            (set! view-counter n)
            (set! views
              (append views
                (list (dict :name (str "view-" n) :label (str "View " n) :icon nil
                            :body (if beside (list :cols (- 1 share) beside share buffer) buffer)))))
            (show-view (str "view-" n))))))))

;; Take `buffer` out of every view holding it (a view holding only it
;; closes).
;; `spec` with the pane showing `host` split in two, side by side: the pane,
;; then `buffer` taking `share` of its width.
(def spec-beside (spec host buffer share)
  (let ((split (lambda (pane) (list :cols (- 1 share) pane share buffer))))
    (if (string? spec)
      (if (= spec host) (split spec) spec)
      (if (and (list? spec) (= (first spec) :buf))
        (if (= (nth spec 1) host) (split spec) spec)
        (if (list? spec)
          (let ((parts (split-parts (rest spec) (list) (list))))
            (append (cons (first spec) (nth parts 1))
                    (flatten-pairs
                      (map (lambda (p) (list (first p) (spec-beside (nth p 1) host buffer share)))
                           (first parts)))))
          spec)))))

;; Pop `buffer` out as a tile beside `host`'s, splitting that pane alone
;; (the rest of the view keeps its shape). Where `host` is not in the
;; showing view, or in Main, as `pop-out`.
(def pop-out-beside (host buffer &key (share 0.4))
  (let ((v (find-view current-view-name)))
    (when (not (popped-out? buffer))
      (if (and v (not (= current-view-name "main")) (spec-has? (view-body v) host))
        (do
          (keep-arrangement v)
          (set-view-body v.name (spec-beside (view-body v) host buffer share))
          (show-view v.name))
        (pop-out buffer :share share :beside host)))))

(def pop-in (buffer)
  (for-each
    (lambda (v)
      (if (= v.name current-view-name)
        (close-tile buffer)
        (let ((left (spec-without (view-body v) buffer)))
          (if left (set-view-body v.name left) (close-view v.name)))))
    (views-holding buffer)))

;; A new view holding `buffer`, titled `label` (nil: "View n").
(def new-view-titled (buffer label)
  (let ((n (+ view-counter 1)))
    (do
      (set! view-counter n)
      (set! views (append views (list (dict :name (str "view-" n) :label (if label label (str "View " n))
                                            :icon nil :body buffer))))
      (show-view (str "view-" n)))))

(def new-view-with (buffer) (new-view-titled buffer nil))

;; Views whose tiles show no header (a finished arrangement: the headers
;; are for moving and closing tiles).
(defstate headerless-views (list))

(def view-headerless? (name)
  (> (len (filter (lambda (n) (= n name)) headerless-views)) 0))

(def toggle-view-headers (name)
  (do
    ;; Main keeps no body: its layout is seq-layout's, and the headers
    ;; follow `bare-view` without a rebuild.
    (when (and (find-view name) (not (= name "main"))) (keep-arrangement (find-view name)))
    (set! headerless-views
      (if (view-headerless? name)
        (filter (lambda (n) (not (= n name))) headerless-views)
        (cons name headerless-views)))
    ;; Core surfaces' tiles change height with their header: rebuild.
    (set! built-views (filter (lambda (b) (not (= (first b) name))) built-views))
    (when (= name current-view-name) (show-view name))))

(def tab-menu-entries (v)
  (let ((above (neighbour-view v.name -1))
        (below (neighbour-view v.name 1))
        (movable (and (not (= v.name "main")) (not (standing-view? v)))))
    (append
      (list (menu-item "Rename Tab…" :key "tab-menu-rename"
              :on-select (lambda (e) (tab-menu-run (lambda () (view-tab-menu v))))))
      ;; Panels are added by dragging them from the tray, and tabs reordered
      ;; by dragging them: the menu keeps only what has no other handle.
      ;; Main too: its docked modules' tiles carry headers.
      (if (or movable (= v.name "main"))
        (list (menu-item (if (view-headerless? v.name) "Show Title Bars" "Hide Title Bars")
                :key "tab-menu-headers"
                :on-select (lambda (e) (tab-menu-run (lambda () (toggle-view-headers v.name))))))
        (list))
      (if movable
        (list (menu-separator :key "tab-menu-sep-close")
              (menu-item "Close Tab" :key "tab-menu-close"
                :on-select (lambda (e) (tab-menu-run (lambda () (close-view v.name))))))
        (list))
      ;; A module leaves the project here, never by closing its panel.
      (if v.instance
        (list (menu-separator :key "tab-menu-sep-delete")
              (menu-item (str "Delete " (view-label v) " from Project") :key "tab-menu-delete-module"
                :on-select (lambda (e) (tab-menu-run
                                         (lambda () (host-command "instance-delete" (dict :id v.instance)))))))
        (list))
      (if (and (get v :panel) (not (get (core-surface v.body) :core)))
        (list (menu-separator :key "tab-menu-sep-unlist")
              (menu-item "Remove from Panels" :key "tab-menu-unlist-panel"
                :on-select (lambda (e) (tab-menu-run (lambda () (unlist-panel v.body))))))
        (list)))))

(def list-panel (buffer)
  (do
    (set! listed-panels (append (filter (lambda (b) (not (= b buffer))) listed-panels) (list buffer)))
    (set! rail-revision (+ rail-revision 1))))

(def unlist-panel (buffer)
  (do
    (when (= current-view-name (str "panel:" buffer)) (show-view "main"))
    (set! listed-panels (filter (lambda (b) (not (= b buffer))) listed-panels))
    (set! rail-revision (+ rail-revision 1))))

;; The strip's "+": the command palette on "New Tab", listing what a tab can
;; open with: every panel (the app's own and the registered ones), every
;; module in the project, and every kind in the Local, Installed and Factory
;; packages (attached or not) that has a view, which makes a new module of it.
;; What is already here to show: every panel (the app's own and the
;; registered ones) and every module in the project.
(def panel-choices ()
  (append
    (map (lambda (s) (dict :label s.label :value s.buffer :detail "Panel")) surfaces)
    (map (lambda (v) (dict :label (view-label v) :value v.body :detail "Module")) (instance-views))))

;; What a new tab's module half can be made of: every kind with a view.
(def module-kind-choices ()
  (map (lambda (kind)
         (dict :label (get kind :name) :value kind
               :detail (str "New · " (if (get kind :module) (get kind :module) "project"))))
       (filter (lambda (kind) (get kind :view?)) (seq-package-kind-choices))))

;; What Add Module lists: every instantiable kind (attached or not, with or
;; without a view), labelled with the module defining it.
(def add-module-choices ()
  (map (lambda (kind)
         (dict :label (get kind :name) :value kind
               :detail (if (get kind :module) (get kind :module) "project")))
       (seq-package-kind-choices)))

(def new-tab-choices ()
  (append (panel-choices) (module-kind-choices)))

;; A panel or a module's buffer opens in a new tab. A kind makes a module
;; (attaching its package first when needed); the module opening shows its
;; own tab (see the opened-module observer).
(def new-tab (choice)
  :doc "Open a new tab with a panel, a module, or a new module of a kind."
  :command "New Tab" :group "View" :prompt "Panel" :choices new-tab-choices
  (if (string? choice)
    (new-view-with choice)
    (host-command "packages-new-instance"
      (dict :module (get choice :module) :kind (get choice :kind) :kind-name (get choice :name)
            :bank-id (eseq.scene-banks/scene-viewed-bank-id)))))

;; New Tab under the two names people look for it by, each listing its half.
(def add-panel (choice)
  :doc "Open a panel, or a module already in the project, in a new tab."
  :command "Add Panel" :group "View" :prompt "Panel" :choices panel-choices
  (new-tab choice))

(def add-module (choice)
  :doc "Add a new module to the project (a jaki, a neural, ...), attaching its package first when needed, and open its tab."
  :command "Add Module" :group "Create" :prompt "Module" :choices add-module-choices
  :icon :package :searchable true
  (new-tab choice))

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

(defcustom kind-header-rows 1.9
  :type :number :min 1.4 :max 3 :step 0.1
  :doc "Height (cells) of a tile's header in a view.")

;; `spec` with `rows` added to its :min-height and :max-height, where set.
(def taller-tile (spec rows)
  (if (= (len spec) 0)
    (list)
    (let ((x (first spec)))
      (if (and (or (= x :min-height) (= x :max-height)) (> (len spec) 1) (number? (nth spec 1)))
        (append (list x (+ (nth spec 1) rows)) (taller-tile (rest (rest spec)) rows))
        (cons x (taller-tile (rest spec) rows))))))

;; `spec` with its :min-height and :max-height set to `rows`.
(def tile-of-height (spec rows)
  (if (= (len spec) 0)
    (list)
    (let ((x (first spec)))
      (if (and (or (= x :min-height) (= x :max-height)) (> (len spec) 1))
        (append (list x rows) (tile-of-height (rest (rest spec)) rows))
        (cons x (tile-of-height (rest spec) rows))))))

;; `header-rows`: what a surface's tile grows by for its header (its height
;; is tuned to its content alone).
(def tile-spec (spec header-rows)
  (if (string? spec)
    (let ((s (core-surface spec))
          (base (layout/buffer-tile-spec spec)))
      (let ((sized (if (and s s.height) (tile-of-height base s.height) base)))
        (if (and s (> header-rows 0)) (taller-tile sized header-rows) sized)))
    (if (and (list? spec) (not (= (first spec) :buf)))
      (let ((parts (split-parts (rest spec) (list) (list))))
        (let ((pairs (map (lambda (p) (list (first p) (tile-spec (nth p 1) header-rows))) (first parts)))
              (opts (nth parts 1))
              (gap (list :gap layout/tile-gap)))
          (nest-split (first spec)
            (if (> (len (filter (lambda (x) (= x :gap)) opts)) 0) opts (append gap opts))
            gap
            pairs)))
      spec)))

;; A view's own sidebar: the buffer its rail column shows in place of the
;; browser (a view's :sidebar, e.g. the patch tab's macros, or a kind
;; instance's :sidebar), or nil, also while the rail toggle shows the
;; browser instead.
(def view-sidebar (name)
  (let ((v (find-view name)))
    (if (and v (not (named? sidebar-browser-views name)))
      (or (get v :sidebar) (held-instance-sidebar (view-body v)))
      nil)))

;; The sidebar of a kind instance whose buffer `body` holds, or nil: a view
;; made for an instance (a create opens one; a module dragged to a new tab
;; makes one) carries its sidebar as the instance's own view does.
(def held-instance-sidebar (body)
  (let ((held (spec-buffers body))
        (hit (first (filter (lambda (v) (and v.sidebar (named? held v.body))) (all-instance-views)))))
    (if hit hit.sidebar nil)))

;; The tree for the showing view's body, with the rail when it is showing.
(def view-tree (body)
  (layout/with-views-rail
    (tile-spec body (if (view-headerless? current-view-name) 0 kind-header-rows))
    (view-sidebar current-view-name)))

(def built-rail (name)
  (let ((hit (first (filter (lambda (b) (= (first b) name)) built-views))))
    (if hit (nth hit 1) nil)))

(def mark-built (name)
  (set! built-views (cons (list name (layout/rail-signature))
                          (filter (lambda (b) (not (= (first b) name))) built-views))))

;; The rail's own buffers, and whether a pane of a tree is the rail column
;; (one of them, or the two stacked).
(def rail-buffer? (b)
  (or (= b "*views*") (= b "*samples*")
      (> (len (filter (lambda (v) (= (get v :sidebar) b)) views)) 0)
      (> (len (filter (lambda (p) (= (nth p 1) b)) instance-sidebars)) 0)))

(def rail-pane? (pane)
  (let ((buffers (spec-buffers pane)))
    (and (> (len buffers) 0)
         (= (len (filter rail-buffer? buffers)) (len buffers)))))

;; The view expanded to one of its tiles, as (list view-name buffer), or nil.
(defstate expanded-tile nil)

;; Tiles dragged or resized inside a view only change its tree, so before a
;; rebuild the body is read back from it (`view-arrangement`, less the rail
;; column) or the rebuild would undo them. Not while the view is expanded to
;; one tile: that tree is not its arrangement.
;; A view's tree less the tab strip over it, when it has one.
(def under-view-tabs (tree)
  (if (and (list? tree) (= (first tree) :rows) (= (nth tree 2) "*views*"))
    (nth tree 4)
    tree))

;; Whether two bodies hold the same buffers.
(def same-buffers? (a b)
  (let ((xs (spec-buffers a))
        (ys (spec-buffers b)))
    (and (= (len xs) (len ys))
         (= (len (filter (lambda (x) (> (len (filter (lambda (y) (= y x)) ys)) 0)) xs)) (len xs)))))

;; `strict`: only take the tree's arrangement when it holds the buffers the
;; body does. What the editor reports can lag a tree this file just asked
;; for (a tile moved in from another view, then a rebuild in the same turn):
;; a tree with other buffers is that stale one, and the body is right.
;; Dragging or resizing tiles inside a view never changes which it holds.
(def adopt-arrangement (v strict)
  (when (and (built-rail v.name)
             (not (and expanded-tile (= (first expanded-tile) v.name))))
    (let ((tree (view-arrangement v.name)))
      (let ((body (under-view-tabs
                    (if (and (list? tree) (= (first tree) :cols) (rail-pane? (nth tree 2)))
                      (nth tree 4)
                      tree))))
        (when (and body (not (spec-has? body "*views*"))
                   (or (not strict) (same-buffers? body (view-body v))))
          (set! body-overrides (cons (list v.name body)
                                     (filter (lambda (o) (not (= (first o) v.name))) body-overrides))))))))

(def keep-arrangement (v) (adopt-arrangement v true))

;; A view's new body; it is rebuilt the next time it shows.
(def set-view-body (name body)
  (do
    ;; A new body ends an expansion to one tile (the tile may be gone).
    (when (and expanded-tile (= (first expanded-tile) name)) (set! expanded-tile nil))
    (set! body-overrides (cons (list name body)
                               (filter (lambda (o) (not (= (first o) name))) body-overrides)))
    (set! built-views (filter (lambda (b) (not (= (first b) name))) built-views))
    ;; The rail's icons and which views it lists follow the bodies.
    (set! rail-revision (+ rail-revision 1))))

;; Show a view, building or rebuilding its tree when needed; main follows
;; set-layout on its own. A name no longer listed (a closed instance) falls
;; back to main.
;; What runs when a view comes up, by key (a reload replaces its own): each
;; is called with the kind instances the view holds, as
;; `(dict :instance id :buffer name)`. A panel uses it to act on being
;; shown, e.g. a rack's mixer taking the selection to its rack.
(def view-shown-hook "eseq.views/view-shown-hook")

(def def-view-shown-hook (key f)
  (add-hook view-shown-hook key f))

(def run-view-shown-hooks (v)
  (let ((buffers (spec-buffers (view-body v))))
    (let ((shown (map (lambda (i) (dict :instance i.instance :buffer i.body))
                      (filter (lambda (i) (> (len (filter (lambda (b) (= b i.body)) buffers)) 0))
                              (all-instance-views)))))
      (run-hook view-shown-hook shown))))

(def show-view (name)
  (let ((v (find-view name)))
    (do
      (set! rail-revision (+ rail-revision 1))
      (if (or (= name "main") (not v))
        (do
          (set! current-view-name "main")
          (select-view "main")
          (run-hook view-shown-hook (list)))
        (do
          (set! current-view-name name)
          (if (= (built-rail name) (layout/rail-signature))
            (select-view name)
            (do
              (keep-arrangement v)
              (ensure-buffers (view-body v))
              (select-view name (view-tree (view-body v)))
              (mark-built name)))
          (run-view-shown-hooks v))))))

;; A view's tiles need their buffers to exist and their panels drawn. A
;; saved view can name a script's panel nothing has defined yet (a project
;; just opened): each provider is asked for it. One still without a buffer
;; (its package is not installed here) gets an empty one, so the view opens
;; as arranged with that tile blank instead of falling back to one tile.
(def ensure-buffers (body)
  (do
    (for-each
      (lambda (b)
        (when (= (len (filter (lambda (e) (= (first e) b)) script-panels)) 0)
          (run-hook panel-provider-hook b)))
      (spec-buffers body))
    (let ((have (buffer-list)))
      (for-each
        (lambda (b)
          (when (= (len (filter (lambda (n) (= n b)) have)) 0)
            (set-buffer-text-for b "")))
        (spec-buffers body)))))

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

;; Views can go without being closed here: loading a project drops the kind
;; instances of the last one. One that was showing gives way to main (its
;; tiles would otherwise fall back to whatever buffer is first), and every
;; gone view's tree is forgotten so a later view of the same name starts
;; from its own body.
(observe
  (let ((listed (map (lambda (v) v.name) (all-views))))
    (let ((gone (filter (lambda (b) (not (> (len (filter (lambda (n) (= n (first b))) listed)) 0)))
                  built-views)))
      (when (> (len gone) 0)
        (do
          (when (not (> (len (filter (lambda (n) (= n current-view-name)) listed)) 0))
            (show-view "main"))
          (for-each (lambda (b)
                      (do
                        (delete-view (first b))
                        (set! body-overrides
                          (filter (lambda (o) (not (= (first o) (first b)))) body-overrides))))
                    gone)
          (set! built-views
            (filter (lambda (b) (> (len (filter (lambda (n) (= n (first b))) listed)) 0))
              built-views)))))))

(def new-view ()
  (let ((n (+ view-counter 1))
        (name (str "view-" (+ view-counter 1))))
    (do
      (set! view-counter n)
      (set! views (append views (list (dict :name name :label (str "View " n) :icon nil
                                            :body new-view-buffer))))
      (show-view name))))

;; Whether view `name` is the one showing (for modules that load before
;; this one and reach it late-bound).
(def showing-view? (name) (= current-view-name name))

;; Closing a view from its tab. A view with an :on-close (the patch tab:
;; closing it is the editor's Done, which may ask about unsaved changes)
;; decides for itself; whoever owns it takes it away with `drop-view`.
(def close-view (name)
  (let ((v (find-view name)))
    (let ((on-close (if v (get v :on-close) nil)))
      (if on-close (on-close) (drop-view name)))))

;; Take a view away. A kind instance's view closes like its tab did: the
;; instance, its buffer and its state live on (deleting one is a menu
;; action), and it comes back when the instance is opened again.
(def drop-view (name)
  (let ((v (find-view name)))
    (when (and v (not (= name "main")))
      (do
        ;; A session's own view leaves nothing behind for the project to save.
        (when (get v :transient)
          (set! headerless-views (filter (lambda (n) (not (= n name))) headerless-views)))
        (when (= name current-view-name) (show-view "main"))
        ;; A panel's or module's own view stays listed: it is how the panel is
        ;; reached. (A module leaves the project by Delete, not by closing.)
        (when (not (standing-view? v))
          (do
            (delete-view name)
            (set! built-views (filter (lambda (b) (not (= (first b) name))) built-views))
            (set! views (filter (lambda (w) (not (= w.name name))) views))))))))

(def step-view (delta)
  ;; Next/previous view steps through the views, not the panels' chips.
  (let ((all (filter (lambda (v) (not (standing-view? v))) (all-views)))
        (count (len (filter (lambda (v) (not (standing-view? v))) (all-views)))))
    (when (> count 1)
      (let ((v (nth all (mod (+ (view-index current-view-name) delta count) count))))
        (show-view v.name)))))

(def next-view () (step-view 1))
(def previous-view () (step-view -1))

;; Cmd+1..9: the strip's tab at that place, counted as the strip shows them;
;; nothing when there are fewer.
(def show-tab (n)
  (let ((shown (cons (first views) (in-rail-order (rest views)))))
    (when (<= n (len shown))
      (let ((v (nth shown (- n 1))))
        (show-view v.name)))))

(def show-tab-1 () (show-tab 1))
(def show-tab-2 () (show-tab 2))
(def show-tab-3 () (show-tab 3))
(def show-tab-4 () (show-tab 4))
(def show-tab-5 () (show-tab 5))
(def show-tab-6 () (show-tab 6))
(def show-tab-7 () (show-tab 7))
(def show-tab-8 () (show-tab 8))
(def show-tab-9 () (show-tab 9))

;; A view from a layout spec (without the rail), e.g. from init.lisp:
;; (eseq.views/add-view "mix" "Mixer + FX" (list :rows 0.5 "*sequencer*" 0.5 "*mixer*"))
;; :sidebar names a buffer the rail column shows in place of the browser
;; while this view is up. :transient keeps the view out of the saved project
;; (it belongs to a session, like the patch tab); :on-close replaces what
;; closing its tab does (see `close-view`).
(def add-view (name label body &key (sidebar nil) (transient false) (on-close nil) (headerless false))
  (do
    ;; :headerless starts the view with its tiles' headers off.
    (when (and headerless (not (view-headerless? name)))
      (set! headerless-views (cons name headerless-views)))
    (set! views (append (filter (lambda (v) (not (= v.name name))) views)
                        (list (dict :name name :label label :icon nil :body body
                                    :sidebar sidebar :transient transient
                                    :on-close on-close))))
    ;; The body given here is the view's: not an arrangement kept from a
    ;; view of this name before.
    (set! body-overrides (filter (lambda (o) (not (= (first o) name))) body-overrides))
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
    (when (and source (not (= name "main")) (not (standing-view? source)))
      (keep-arrangement source)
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
               (not (standing-view? target))
               (not (spec-has? (view-body target) buffer)))
      (do
        (keep-arrangement target)
        (set-view-body name (body-with (view-body target) buffer))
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
      (sdf/fill (- (sdf/line (- 0 o) (- 0 o) (- 0 i) (- 0 i)) 0.13) fg)
      (sdf/fill (- (sdf/line (- 0 o) (- 0 o) (- 0 o) (- 0 0.25)) 0.13) fg)
      (sdf/fill (- (sdf/line (- 0 o) (- 0 o) (- 0 0.25) (- 0 o)) 0.13) fg)
      (sdf/fill (- (sdf/line o o i i) 0.13) fg)
      (sdf/fill (- (sdf/line o o o 0.25) 0.13) fg)
      (sdf/fill (- (sdf/line o o 0.25 o) 0.13) fg))))

(defwidget header-close-icon
  :width 1 :height 1
  :state (active)
  :shader
  (let ((fg (rgba 0.62 0.63 0.67 1)))
    (sdf/layer
      (sdf/fill (- (sdf/line -0.5 -0.5 0.5 0.5) 0.13) fg)
      (sdf/fill (- (sdf/line -0.5 0.5 0.5 -0.5) 0.13) fg))))

(def tile-expanded? (buffer)
  (and expanded-tile (= (first expanded-tile) current-view-name) (= (nth expanded-tile 1) buffer)))

;; Expand a tile to the whole view (the rail stays), or put the view back.
(def toggle-expand-tile (buffer)
  (let ((v (find-view current-view-name)))
    (when (and v (not (= current-view-name "main")))
      (if (tile-expanded? buffer)
        (do (set! expanded-tile nil)
            (select-view current-view-name (view-tree (view-body v))))
        (do (keep-arrangement v)
            (set! expanded-tile (list current-view-name buffer))
            (select-view current-view-name (view-tree buffer)))))))

;; Close a tile: a view that holds only it closes; otherwise the tile leaves
;; the view (its spec loses that pane).
(def close-tile (buffer)
  (let ((v (find-view current-view-name)))
    (when v
      (when (not (= current-view-name "main")) (keep-arrangement v))
      (if (= current-view-name "main")
        ;; Main's layout is the factory's: a panel docked into its column
        ;; leaves the dock; any other tile there is only taken away.
        (if (layout/main-docked? buffer)
          (layout/undock-from-main! buffer)
          (close-window-for buffer))
      (if (= (view-body v) buffer)
        (close-view current-view-name)
        (let ((left (spec-without (view-body v) buffer)))
          (do
            (when left (set-view-body current-view-name left))
            (close-window-for buffer)
            ;; The tiles were edited in place and still match the body: the
            ;; view stays built, so a panel dropped on it next is adopted
            ;; (and its arrangement read back) like before the close.
            (when left (mark-built current-view-name)))))))))

;; Close the tile the keyboard is in, as its header's close button does. Only
;; a tile of the showing view's own body: never the sidebar or the rail, and
;; nothing in Main (its layout is the factory's).
(def close-current-tile ()
  :doc "Close the selected tile in this view."
  :command "Close Tile" :group "View"
  (let ((v (find-view current-view-name))
        (buffer (current-buffer-name)))
    (when (and v (if (= current-view-name "main")
                     (layout/main-docked? buffer)
                     (spec-has? (view-body v) buffer)))
      (close-tile buffer))))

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
      :icon (instance-icon v.instance) :icon-fill bare-icon-fill
      :width (+ 7 (* 0.95 (len (view-label v)))) :height kind-header-rows
      :on-right-click (lambda (e) (view-tab-menu v))
      :drag-type "tile" :drag-payload (header-drag-payload v))
    ;; Only the title is a handle (as in Rex); the bar is just space.
    (box :key (str "kind-header-gap-" v.name) :width 0 :flex 1 :height 1)
    (header-expand-icon :width 1.4 :height 1.4
      :expanded (if (tile-expanded? v.body) 1 0)
      :on-click |x y r| (toggle-expand-tile v.body))
    ;; Not in the module's own view: there is nothing to take it out of.
    (if (= current-view-name v.name)
      (box :width 1.4 :height 1.4)
      (header-close-icon :width 1.4 :height 1.4 :active 0
        :on-click |x y r| (close-tile v.body)))
    ;; Clear of the card's rounded corner.
    (box :width 1.2 :height 1)))

;; A core surface's header in a view: the same bar, with its buffer's icon.
(def surface-header-name (s) (str "*header · surface " s.buffer "*"))

(def surface-header (s)
  (let ((icon (buffer-icon s.buffer)))
    (h-stack :key (str "surface-header-" s.buffer) :width :fill :height :fill :align :center
      :gap 0.6 :padding-left 0.2 :padding-right 1.4
      (tab :key (str "surface-header-title-" s.buffer) :label s.label
        :icon (if icon icon.icon nil) :icon-fill bare-icon-fill
        :width (+ 7 (* 0.95 (len s.label))) :height kind-header-rows
        :drag-type "tile"
        :drag-payload (dict :buffer s.buffer :label s.label
                            :icon (if icon icon.icon nil) :icon-fill (if icon icon.fill nil)))
      (box :key (str "surface-header-gap-" s.buffer) :width 0 :flex 1 :height 1)
      (header-expand-icon :width 1.4 :height 1.4
        :expanded (if (tile-expanded? s.buffer) 1 0)
        :on-click |x y r| (toggle-expand-tile s.buffer))
      (if (= current-view-name (str "panel:" s.buffer))
        (box :width 1.4 :height 1.4)
        (header-close-icon :width 1.4 :height 1.4 :active 0
          :on-click |x y r| (close-tile s.buffer)))
      (box :width 1.2 :height 1))))

;; The showing view, when it is one of ours (not Main) and shows headers.
(def headed-view ()
  (let ((v (find-view current-view-name)))
    (if (and v (not (= current-view-name "main")) (not (view-headerless? current-view-name)))
      v
      nil)))

;; The view showing with its headers hidden, else nil.
(def bare-view ()
  (let ((v (find-view current-view-name)))
    (if (and v (view-headerless? current-view-name)) v nil)))

;; Whether the bare view `bare` holds `buffer`: Main by its dock.
(def bare-holds? (bare buffer)
  (if (= bare.name "main")
    (layout/main-docked? buffer)
    (spec-has? (view-body bare) buffer)))

;; Buffers that got a header, so they can be taken away again.
(def headed-buffers (list))

;; Headers belong to buffers, not tiles, so they follow the showing view:
;; kind instances keep theirs (off only in a view that hides its headers);
;; a core surface has one only while a view of ours shows it, never in Main.
(observe
  (let ((bare (bare-view))
        (headed (headed-view))
        (renamed label-overrides)
        (moved body-overrides))
    (let ((instances (filter (lambda (v) (not (and bare (bare-holds? bare v.body))))
                       (all-instance-views)))
          (surfaces (if headed
                      (filter (lambda (s) (spec-has? (view-body headed) s.buffer)) (core-surfaces))
                      (list))))
      (let ((wanted (append (map (lambda (v) v.body) instances)
                            (map (lambda (s) s.buffer) surfaces))))
        (do
          (for-each (lambda (b) (when (not (> (len (filter (lambda (w) (= w b)) wanted)) 0))
                                  (set-buffer-header b nil)))
                    headed-buffers)
          (for-each (lambda (v)
                      (do
                        (render-widget-to-buffer (header-buffer-name v) (kind-header v))
                        (set-buffer-header v.body (header-buffer-name v) :rows kind-header-rows)
                        ;; `/` opens the command palette from the header too.
                        (set-buffer-mode-for (header-buffer-name v) "eseq.sequencer-keys/view-keys")))
                    instances)
          (for-each (lambda (s)
                      (do
                        (render-widget-to-buffer (surface-header-name s) (surface-header s))
                        (set-buffer-header s.buffer (surface-header-name s) :rows kind-header-rows)
                        (set-buffer-mode-for (surface-header-name s) "eseq.sequencer-keys/view-keys")))
                    surfaces)
          (set! headed-buffers wanted))))))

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

;; No chip behind a glyph: the tray and the panels' headers draw the icon
;; alone, in the foreground color, as a toolbar does.
(def bare-icon-fill '(0 0 0 0))

(def view-tab-with (v front behind)
  (tab :key (str "view-tab-" v.name)
    :label (view-label v)
    :width :fill
    ;; The strip's tabs are taller than a row of the Packages tab's list.
    :height (if (standing-view? v) 1.28 view-tab-rows)
    :on-right-click (lambda (e) (open-tab-menu v e))
    :icon (if front front.icon v.icon)
    :icon-fill (if front front.fill nil)
    :icon-border (if front front.border nil)
    :icon-stack (map (lambda (e) (dict :icon e.icon :fill e.fill)) behind)
    ;; A panel's chip only drags (onto a view, to add it there): it does not
    ;; open, so it is never the selected one.
    :selected (and (not (standing-view? v)) (= v.name current-view-name))
    :on-select (if (standing-view? v) (lambda () nil) (lambda () (show-view v.name)))
    :on-close (if (or (= v.name "main") (standing-view? v)) nil (lambda () (close-view v.name)))
    ;; A view's tab drags up or down the rail to reorder it (Main stays
    ;; first). A panel's or module's row drags as its tile: onto a view's
    ;; tab (or New view) to add it there.
    :drag-type (if (= v.name "main") nil (if (standing-view? v) "tile" "view-tab"))
    :drag-payload (if (= v.name "main")
                    nil
                    (if (standing-view? v)
                      (dict :buffer v.body :label (view-label v) :copy true
                            :icon (if front front.icon nil) :icon-fill (if front front.fill nil))
                      (dict :view v.name)))
    ;; Drop a tab here to reorder; drop a tile (its header, or a Panels row)
    ;; here to put it in this view. Main docks it in its column to the right
    ;; of the step sequencer (its layout is the factory's); a panel's own
    ;; view holds only it, so it takes none.
    :drop-types (if (= v.name "main")
                  (list "view-tab" "tile")
                  (if (standing-view? v) (list) (list "view-tab" "tile")))
    :on-drop (lambda (event) (drop-on-view-tab v event))))

(def drop-on-view-tab (v event)
  (if (= (get event :drag-type) "view-tab")
    ;; The tabs run left to right: dropped on a tab's right half, after it.
    (move-view-tab (get (get event :payload) :view) v.name
      (> (if (get event :u) (get event :u) (get event :v)) 0.5))
    (if (= v.name "main")
      (dock-buffer-in-main (dropped-buffer event) (get (get event :payload) :copy))
      (when (not (standing-view? v))
        ;; A Panels row is copied in; a tile's header moves the tile.
        (if (get (get event :payload) :copy)
          (add-surface-to-view v.name (dropped-buffer event))
          (move-buffer-to-view (dropped-buffer event) v.name))))))

;; `buffer` docks into Main's column beside the step sequencer and Main
;; shows. A tile's header moves it there (the view it came from gives it
;; up); a Panels row (`copy`) leaves it where else it is.
(def dock-buffer-in-main (buffer copy)
  (when buffer
    (let ((from current-view-name))
      (do
        (when (and (not copy) (not (= from "main")))
          (release-from-current-view buffer))
        (layout/dock-in-main! buffer)
        (show-view "main")))))

;; ── Saving with the project ────────────────────────────────────────────
;; The host calls `saved-state` when it saves a project and `restore-state`
;; with what that returned (or nil: a new project, or a file from before
;; views were saved) when one opens. The state is a list of plain values
;; (strings, numbers, keywords, lists: it is printed and read back), headed
;; by a version: the views made here with their bodies as arranged, their
;; rail order, the titles given, the views that hide their headers, the
;; listed panels and the view counter.
;; ── What packages keep with the project ───────────────────────────────
;; Settings that belong to the project as a whole, not to a scene (a kind's
;; :document is per scene): a mixer panel's scope, say. A package registers
;; a key with `save`, returning a printable value (lists, numbers, strings:
;; a printed boolean reads back as a symbol), and `restore`, given that
;; value back when a project opens (nil: a project that saved none, or a
;; new one). Registering again (a reload) replaces the pair; a package
;; loaded after the project is handed what the project carried.
;; The pairs are listeners of two hooks, which the VM keeps: a list held
;; here would empty whenever this file is evaluated again without the
;; packages that registered, and a project saved after that would lose
;; their settings.
(def save-extras-hook "eseq.views/save-extras-hook")
(def restore-extras-hook "eseq.views/restore-extras-hook")

;; What the open project carried, by key. A state: it outlives a reload of
;; this file.
(defstate opened-extras (list))

;; The (key value) pairs a save is gathering.
(def gathered-extras (list))

(def extra-value (key)
  (let ((hit (first (filter (lambda (e) (and (list? e) (= (first e) key))) opened-extras))))
    (if hit (nth hit 1) nil)))

(def def-saved-state (key save restore)
  (do
    (add-hook save-extras-hook key
      (lambda () (set! gathered-extras (cons (list key (save)) gathered-extras))))
    (add-hook restore-extras-hook key (lambda () (restore (extra-value key))))
    ;; Registered after the project opened. Not with nil: a reload of the
    ;; package must not reset what it holds.
    (when (extra-value key) (restore (extra-value key)))))

;; Which of the transport's record buttons was last used (Record's own
;; command repeats it); a project without it records into patterns.
(def-saved-state "eseq.transport.record-target"
  (lambda () transport.record-target)
  (lambda (target) (set! transport.record-target (if (= target "take") "take" "pattern"))))

;; Arrangement overdub (the transport's +); a project without it replaces.
(def-saved-state "eseq.transport.take-overdub"
  (lambda () transport.take-overdub)
  (lambda (on) (set! transport.take-overdub (= on true))))

;; The mixer strips' clip area height the project set by dragging their
;; divider (eseq.mixer); nil: the customize knob's.
(def-saved-state "eseq.mixer.clip-area-height"
  (lambda () eseq.seq-core-state/mixer-project-clip-area-height)
  (lambda (h) (set! eseq.seq-core-state/mixer-project-clip-area-height (if (number? h) h nil))))

;; The mixer strips' meter-section height the project set by dragging the
;; internal clips+sends / meter separator (eseq.mixer); nil: the default knob.
(def-saved-state "eseq.mixer.meter-height"
  (lambda () eseq.seq-core-state/mixer-project-meter-height)
  (lambda (h) (set! eseq.seq-core-state/mixer-project-meter-height (if (number? h) h nil))))

;; What the *mixer* shows (its right-click menu, eseq.mixer); nil: the
;; project set nothing, so clips follow the customize knob and devices are off.
;; Kept as 1 / 0: the views state is printed into the project and read back
;; as a quoted literal, where true and false come back as plain symbols
;; (which is how the first files that saved these hold them: still read).
(def saved-flag (v)
  (cond ((= v 1) true)
        ((= v 0) false)
        ((= (str v) "'true") true)
        ((= (str v) "'false") false)
        (else nil)))

(def-saved-state "eseq.mixer.show-clips"
  (lambda () (let ((v eseq.seq-core-state/mixer-project-show-clips))
               (cond ((= v nil) nil) (v 1) (else 0))))
  (lambda (v) (set! eseq.seq-core-state/mixer-project-show-clips (saved-flag v))))

(def-saved-state "eseq.mixer.show-devices"
  (lambda () (if eseq.seq-core-state/mixer-project-show-devices 1 0))
  (lambda (v) (set! eseq.seq-core-state/mixer-project-show-devices (= (saved-flag v) true))))

;; The *mixer* strips' device-list height under their clips (eseq.mixer's
;; draggable line); nil: the customize knob's.
(def-saved-state "eseq.mixer.devices-height"
  (lambda () eseq.seq-core-state/mixer-project-devices-height)
  (lambda (h) (set! eseq.seq-core-state/mixer-project-devices-height (if (number? h) h nil))))

(def gather-extras ()
  (do
    (set! gathered-extras (list))
    (run-hook save-extras-hook)
    gathered-extras))

(def transient-view? (name)
  (> (len (filter (lambda (v) (and (= v.name name) (get v :transient))) views)) 0))

;; The views a project keeps: not Main, not a session's own (:transient).
(def saved-views ()
  (filter (lambda (v) (not (get v :transient))) (rest views)))

(def saved-state ()
  (do
    ;; Tiles dragged since a view was built are only in its tree.
    (for-each (lambda (v) (keep-arrangement v)) (saved-views))
    (list 1
      (map (lambda (v) (list v.name v.label (view-body v))) (saved-views))
      view-order
      label-overrides
      ;; Not a session's own view's (the patch tab starts headerless).
      (filter (lambda (n) (not (transient-view? n))) headerless-views)
      listed-panels
      view-counter
      ;; Each rack panel's layout (folded slot list, macros, device).
      (fx-state/saved-rack-panel-views)
      ;; Each package's own project settings, as (key value) pairs.
      (gather-extras)
      ;; The panels docked into Main, each where it was arranged.
      (layout/saved-main-dock))))

(def saved-list (x) (if (list? x) x (list)))

(def restore-state (state)
  (do
    (when (not (= current-view-name "main")) (show-view "main"))
    ;; The last project's trees and arrangements go with it.
    (for-each (lambda (b) (when (not (= (first b) "main")) (delete-view (first b)))) built-views)
    (set! built-views (list))
    (set! expanded-tile nil)
    (set! body-overrides (list))
    (set! merged-views (list))
    (let ((ok (and state (list? state) (>= (len state) 7) (= (first state) 1))))
      (do
        (set! views
          (cons (first views)
                (if ok
                  (map (lambda (e) (dict :name (nth e 0) :label (nth e 1) :icon nil :body (nth e 2)))
                       (saved-list (nth state 1)))
                  (list))))
        ;; An empty list may read back as nil.
        (set! view-order (if ok (saved-list (nth state 2)) (list)))
        (set! label-overrides (if ok (saved-list (nth state 3)) (list)))
        (set! headerless-views (if ok (saved-list (nth state 4)) (list)))
        (set! listed-panels (if ok (saved-list (nth state 5)) (list)))
        (set! view-counter (if (and ok (number? (nth state 6))) (nth state 6) 0))
        ;; Absent in files saved before rack layouts were kept.
        (fx-state/restore-rack-panel-views! (if (and ok (> (len state) 7)) (nth state 7) nil))
        (set! opened-extras (if (and ok (> (len state) 8)) (saved-list (nth state 8)) (list)))
        ;; Absent in files saved before panels could dock into Main.
        (layout/restore-main-docked! (if (and ok (> (len state) 9)) (saved-list (nth state 9)) (list)))
        (layout/refresh-current-layout)
        (run-hook restore-extras-hook)
        (set! rail-revision (+ rail-revision 1))))))

;; ── The view tabs' strip ────────────────────────────────────────────────
;; The tabs are a strip across the top of the content (seq-layout places
;; it), one tab-strip row tall, shown once there is more than Main: a view
;; made here, a module in the project, or a listed panel.
;; 30px against the tile tab strip's 27 at the same scale (measured beside
;; the app this strip is modelled on).
(def view-tab-rows 1.98)
;; The strip's tile is a whole number of rows (tile heights are), just tall
;; enough for the tabs; the gap to the tiles under it is the split's own
;; (`layout/view-tabs-gap`), which can be a fraction of a row.
(def view-strip-top 0.0)
(def view-strip-rows (ceil view-tab-rows))

(def views-section-rows ()
  (if (and (= (len (rest views)) 0) (= (len (instance-views)) 0) (= (len listed-panels) 0))
    0
    view-strip-rows))

(observe
  (let ((rows (if layout/views-rail (views-section-rows) 0)))
    (when (not (= layout/views-rail-rows rows))
      (set! layout/views-rail-rows rows))))

;; A module the host opened (just created, or Open on one): go to the first
;; view that holds it, else give it a view of its own, titled after it.
(def opened-seen 0)

(observe
  (let ((opened tabs/opened-instance))
    (when (and opened layout/views-rail (not (= (nth opened 3) opened-seen)))
      (do
        (set! opened-seen (nth opened 3))
        (let ((buffer (nth opened 2))
              (holder (first (filter (lambda (v) (spec-has? (view-body v) buffer)) (rest views)))))
          (if holder
            (show-view holder.name)
            (new-view-titled buffer (nth opened 1))))))))

;; A tab's width while there are few (240px on the screen it was measured
;; on), and how many tabs it takes before they share the row instead.
(def view-tab-cols 19.0)
(def view-tabs-wide 6)
(def view-strip-pad-rows 0.0)
(def view-strip-pad-cols 0.0)

;; Whether a hairline shows before tab `i` of `shown`: between two tabs
;; neither of which is the selected one (its pill is edge enough).
(def view-divider? (shown i)
  (and (> i 0)
       (not (= (get (nth shown i) :name) current-view-name))
       (not (= (get (nth shown (- i 1)) :name) current-view-name))))

(def views-rail-body ()
  (do
   rail-revision
   (v-stack :key "views-rail" :width :fill :height :fill :gap 0 :padding 0
    (box :width :fill :height view-strip-top)
    ;; One segmented strip, as a tile's own tab strip is drawn: a pill
    ;; holding Main and the views in order, a hairline between two tabs
    ;; neither of which is selected. A few tabs keep a tab's width (the
    ;; pill hugs them, the rest of the row is empty); past `view-tabs-wide`
    ;; they share the row. "+" ends the row: click for an empty view, or
    ;; drop a panel on it for a view holding that panel.
    (let ((shown (cons (first views) (in-rail-order (rest views)))))
      (h-stack :key "views-strip-row" :width :fill :gap 0.4 :align :center
        :padding-left 0.2 :padding-right 0.2
        ;; The pill's margin round the tabs: rows are taller than columns
        ;; are wide, so the two paddings differ to look the same.
        ;; A few tabs are `view-tab-cols` wide each and the pill hugs them;
        ;; from `view-tabs-wide` on they share the row.
        (box :key "views-strip"
          :width (if (< (len shown) view-tabs-wide) (* (len shown) view-tab-cols) 0)
          :flex (if (< (len shown) view-tabs-wide) 0 1)
          :height (+ view-tab-rows view-strip-pad-rows view-strip-pad-rows)
          :corner-radius :pill :padding 0
          :background-color :buffer-tab-bar-bg
          (h-stack :key "views-rail-tabs" :width :fill :height :fill :gap 0 :align :center
            :padding-left view-strip-pad-cols :padding-right view-strip-pad-cols
            (each (range (len shown)) |i|
              (let ((v (nth shown i)))
                (h-stack :key (str "views-strip-cell-" v.name) :width 0 :flex 1 :gap 0 :align :center
                  (box :width 0.1 :height 0.9
                    :background-color (if (view-divider? shown i) :mixer-strip-selected-bg '(rgba 0 0 0 0)))
                  (box :width 0 :flex 1 :height view-tab-rows (view-tab v)))))))
        (if (< (len shown) view-tabs-wide)
          (box :width 0 :flex 1 :height 1)
          (box :width 0 :height 0))
        (box :key "views-rail-new" :debug-name "views-rail-new"
          :width 3.0 :height view-tab-rows :corner-radius 6
          :drop-types (list "tile")
          :drop-hover-border-color :mixer-strip-selected-border
          :on-drop (lambda (event)
                     (if (get (get event :payload) :copy)
                       (new-view-with (dropped-buffer event))
                       (move-buffer-to-new-view (dropped-buffer event))))
          :on-click |x y r| (command-palette "eseq.views/new-tab")
          (label "+" :font-size 13 :width :fill :height :fill :h-align :center :v-align :center
            :color :fg-muted :bg :transparent))))
    (context-menu :key "views-tab-menu"
      :is-open (if (and tab-menu-view (not tab-menu-in-tray)) true false)
      :anchor-col tab-menu-col
      :anchor-row tab-menu-row
      :on-close (lambda () (close-tab-menu))
      (each (let ((v (if tab-menu-view (find-view tab-menu-view) nil)))
              (if v (tab-menu-entries v) (list)))
            |entry| entry)))))

;; The available panels for the browser's Packages tab (the app's own, every
;; module in the project, and the listed registered ones), narrowed by the same
;; search. Drag a row onto a view's tab, or onto a view's tiles, to add that
;; panel there. Exposed as a count + row-renderer pair so the Packages tab can
;; give it a collapsible section header in "All" mode and show it directly in
;; "Panels" mode.
(def panel-tray-items (search)
  (do
   rail-revision
   (let ((wanted (string-downcase search)))
     (filter (lambda (v)
               (or (= search "")
                   (string-contains? (string-downcase (view-label v)) wanted)))
       (append (panel-views) (instance-views))))))

(def panel-tray-count (search)
  (len (panel-tray-items search)))

(def panel-tray-rows (search)
  (let ((rows (panel-tray-items search)))
    (v-stack :key "panel-tray" :width :fill :gap 0.1
      (v-stack :key "views-rail-panels" :width :fill :gap 0.1
        (each rows |v| (view-tab v)))
      (context-menu :key "panel-tray-menu"
        :is-open (if (and tab-menu-view tab-menu-in-tray) true false)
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

;; A panel dropped straight onto a view's tiles is docked by the editor as a
;; bare tile: no fixed height, no header, and the view's body does not know
;; it. When the showing view holds a buffer its body lacks, the body is read
;; back from the tiles and the view rebuilt from it, so the new tile is the
;; panel's own (its height, its header). Main's layout is the factory's: a
;; tile dropped onto it joins Main's dock column instead (and would be gone
;; at the next relayout otherwise). A panel's own view holds only it, so it
;; adopts nothing.
(def instance-tab-buffers ()
  (map (lambda (t) (nth t 1))
       (filter (lambda (t) (and (> (len t) 3) (= (nth t 2) :instance)))
               tabs/seq-registered-step-tabs)))

(def adopt-into-main ()
  (when (and (= current-view-name "main") layout/main-layout-spec)
    (let ((factory (spec-buffers (layout/with-views-rail layout/main-layout-spec)))
          (shown (view-buffers "main"))
          ;; Only what drags in as a tile: a module's or a registered
          ;; panel's buffer (a module is a view with the rail on, a step-tile
          ;; tab without). The app's own surfaces (sequencer, mixer, device)
          ;; are the factory layout's to place: one in the tree that the spec
          ;; lacks is a layout still landing (the mixer coming back as the
          ;; arrangement closes), not a drop.
          (dockable (filter (lambda (b) (not (core-surface b)))
                            (append (map (lambda (v) v.body) (filter standing-view? (all-views)))
                                    (instance-tab-buffers))))
          (tiles (if shown shown (list))))
      (do
        (layout/settle-main-undocked! tiles)
        ;; Adopt only once the tree has caught up with the spec: while a
        ;; factory buffer is missing from the tiles, they are the previous
        ;; layout's and say nothing about what was dropped.
        (when (= (len (filter (lambda (b) (and (not (rail-buffer? b)) (not (named? tiles b)))) factory)) 0)
          (for-each (lambda (b) (layout/dock-in-main! b))
                    (filter (lambda (b)
                              (and (named? dockable b)
                                   (not (named? factory b))
                                   (not (named? layout/main-undocked b))))
                            tiles)))))))

(def adopt-docked-tiles ()
  (adopt-into-main)
  (let ((v (find-view current-view-name)))
    ;; A session's own view (the patch tab) is laid out by its owner: a pane
    ;; opened beside it (the agent, the generated code) is not adopted, which
    ;; would rebuild the tab and drop the pane.
    (when (and v (not (= current-view-name "main")) (not (standing-view? v))
               (not (transient-view? v.name))
               (built-rail v.name)
               (not (and expanded-tile (= (first expanded-tile) v.name))))
      (let ((have (spec-buffers (view-body v)))
            (shown (view-buffers v.name)))
        (when (and shown
                   (> (len (filter (lambda (b)
                                     (and (not (rail-buffer? b))
                                          (not (> (len (filter (lambda (h) (= h b)) have)) 0))))
                                   shown))
                      0))
          (do
            ;; The tree holds a buffer the body lacks: that is the point.
            (adopt-arrangement v false)
            (set! built-views (filter (lambda (b) (not (= (first b) v.name))) built-views))
            (show-view v.name)))))))

(add-hook "view-tiles-changed" "eseq.views/adopt" adopt-docked-tiles)

;; Clicking the rail focuses it: `/` still opens the command palette.
(set-buffer-mode-for "*views*" "eseq.sequencer-keys/view-keys")

(bind-key "s-]" "eseq.views/next-view")
(bind-key "s-[" "eseq.views/previous-view")
;; Cmd+W: close the tile the keyboard is in.
(bind-key "s-w" "eseq.views/close-current-tile")
(bind-key "s-1" "eseq.views/show-tab-1")
(bind-key "s-2" "eseq.views/show-tab-2")
(bind-key "s-3" "eseq.views/show-tab-3")
(bind-key "s-4" "eseq.views/show-tab-4")
(bind-key "s-5" "eseq.views/show-tab-5")
(bind-key "s-6" "eseq.views/show-tab-6")
(bind-key "s-7" "eseq.views/show-tab-7")
(bind-key "s-8" "eseq.views/show-tab-8")
(bind-key "s-9" "eseq.views/show-tab-9")

