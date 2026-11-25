;; The Mixer kind: a mixer panel of your own, beside the factory one.
;;
;; The factory *mixer* shows every track at a fixed height. Each `mixer` made
;; here is a module of the project (its own tab, a tile that drags into any
;; view, saved with the project) with its own settings:
;;
;;   scope   what it shows: every track, or one rack / group and nothing else
;;           (a rack's mixer beside the sequencer that plays it)
;;   clips   what fills the room above each strip's controls: its clip
;;           pads ("on"), its device chain ("devices"), or nothing ("off")
;;   buses   whether the sends and the main bus stand after the strips
;;
;; Its settings are a context menu (right-click the panel, or the end of any
;; strip's menu): there is no toolbar.
;;
;; Its strips fill the tile's height: a tall tile is a tall mixer, the room
;; above the faders going to the clip pads or the devices. The strips are the factory
;; mixer's own (eseq.mixer, drawn with a style), so selection, drops, menus
;; and cables behave as they do there.
;;
;; A mixer scoped to a rack takes the selection to its rack when its view
;; comes up with something outside the rack selected, so the device panel
;; beside it shows the rack. Clicking one of its strips selects that track.

(module alez.mixer.kind)

(import eseq.kinds :refer (groups selection))
(import eseq.seq-core-state)
(import eseq.mixer :as mixer)
(import eseq.scene-banks :refer (scene-viewed-bank))
(import eseq.views :as views)
(import eseq.view-kit)

(export panel scoped-group in-scope? focus-scope panel-menu show!)

(def all-label "All tracks")

;; The rack or group instance `self` is scoped to; nil for every track, or
;; when the group is gone.
(def scoped-group (self)
  (if (> self.scope 0)
    (first (filter (lambda (g) (= g.gid self.scope)) (groups)))
    nil))

(def style (self)
  (dict :clips (= self.clips "on") :devices (= self.clips "devices")))

;; ── Selection ──

;; Whether track t is in group g or a rack inside it.
(def member? (t g)
  (or (> (len (filter (lambda (x) (= x t)) g.tracks)) 0)
      (> (len (filter (lambda (child) (member? t child)) g.racks)) 0)))

;; Whether bus index `bi` is g's bus or that of a rack inside it.
(def group-bus-in? (bi g)
  (or (and g.bus (= g.bus.index bi))
      (> (len (filter (lambda (child) (group-bus-in? bi child)) g.racks)) 0)))

;; Whether what is selected (a bus, else the current track) belongs to g.
(def in-scope? (g)
  (let ((bi eseq.seq-core-state/selected-bus)
        (t selection.track))
    (if (>= bi 0)
      (group-bus-in? bi g)
      (if t (member? t g) false))))

;; Take the selection to instance `self`'s rack when it is elsewhere.
(def focus-scope (self)
  (let ((g (scoped-group self)))
    (when (and g (not (in-scope? g)))
      (mixer/select-group g))))

(def mixer-buffer? (name)
  (string-starts-with? name "*mixer · "))

(views/def-view-shown-hook "alez.mixer"
  (lambda (shown)
    (for-each
      (lambda (entry)
        (when (mixer-buffer? (get entry :buffer))
          (focus-scope (instance-ref (get entry :instance)))))
      shown)))

;; Show group gid alone (0: every track).
(def set-scope! (self gid)
  (set! self.scope gid)
  (focus-scope self))

;; ── Settings menu ──
;; The panel has no toolbar: its settings are a context menu, on a right-click
;; of the panel's own ground and at the end of every strip's menu.

(def flip (value) (if (= value "on") "off" "on"))

;; The strips' filling slot shows one thing: choosing what it shows clears it.
(def show! (self what) (set! self.clips (if (= self.clips what) "off" what)))

;; The panel menu, and the mixer it was opened on (each mixer mounts it and
;; shows it only for itself).
(def-kind panel-menu
  :key ()
  :state ((open false)
          (at :point :default nil)
          (owner :any :default nil)))

(def open-panel-menu (self event)
  (set! panel-menu.owner self)
  (eseq.view-kit/open-menu! panel-menu event))

;; `close`: run before a choice acts (the menu the items sit in).
(def settings-items (self close)
  (let ((pick (lambda (act) (lambda (event) (close) (act)))))
    (list
      (apply menu-item "Show"
        :key "mixer-menu-scope"
        (map (lambda (choice)
               (let ((gid (first choice)))
                 (menu-item (nth choice 1)
                   :key (str "mixer-menu-scope-" gid)
                   :checked (= self.scope gid)
                   :on-select (pick (lambda () (set-scope! self gid))))))
             (cons (list 0 all-label) (map (lambda (g) (list g.gid g.name)) (groups)))))
      (menu-separator :key "mixer-menu-sep")
      (menu-item "Clips" :key "mixer-menu-clips"
        :checked (= self.clips "on")
        :on-select (pick (lambda () (show! self "on"))))
      (menu-item "Devices" :key "mixer-menu-devices"
        :checked (= self.clips "devices")
        :on-select (pick (lambda () (show! self "devices"))))
      (menu-item "Buses" :key "mixer-menu-buses"
        :checked (= self.buses "on")
        :on-select (pick (lambda () (set! self.buses (flip self.buses))))))))

(def panel-context-menu (self)
  (apply eseq.view-kit/menu-of panel-menu
    (if (and panel-menu.open (= panel-menu.owner self))
      (settings-items self (lambda () (set! panel-menu.open false)))
      (list))))

;; ── Strips ──

;; What the panel draws, as the factory mixer's render items: the scoped
;; group alone, or everything in the mixer's own order.
(def items (self)
  (let ((g (scoped-group self)))
    (if g
      (list (dict :group g :viewed (scene-viewed-bank)))
      (mixer/render-order))))

(def panel-buses (self)
  (if (= self.buses "on")
    (filter (lambda (b) (not (mixer/group-bus? b))) (mixer/display-buses))
    (list)))

(def strips (self)
  (let ((mx (style self)))
    (h-stack :key "mixer-panel-strips" :gap 1.0 :width :fill :height :fill :align :stretch
      (h-stack :key "mixer-panel-tracks" :gap 0.5 :height :fill :align :stretch
        (each (items self) |item|
          (mixer/render-item item mx)))
      (h-stack :key "mixer-panel-buses-row" :gap 0.5 :height :fill :align :stretch
        (each (panel-buses self) |b|
          (subtree :key (str "mixer-v2-bus-" b.index)
            (mixer/bus-strip b mx)))))))

;; The kind's :view. The root is a box with :height :fill: what an instance
;; view's frame (eseq.instance-frame) stretches to the tile.
(def panel (self)
  (box :key "mixer-panel-root" :width :fill :height :fill :padding 0.3
    :on-right-click (lambda (event) (open-panel-menu self event))
    (v-stack :key "mixer-panel-column" :gap 0 :width :fill :height :fill
      (box :key "mixer-panel-body" :width :fill :flex 1
        (strips self))
      ;; Menus in subtrees of their own: opening one re-renders no strip.
      (subtree :key "mixer-panel-strip-menu"
        (mixer/track-context-menu
          (lambda () (settings-items self (lambda () (set! mixer/strip-menu.open false))))))
      (mixer/clip-pad-context-menu)
      (subtree :key "mixer-panel-menu"
        (panel-context-menu self)))))

(defwidget mixer-kind-tab-icon
  :width 1 :height 1
  :state (selected)
  :shader
  ;; Three faders at different heights.
  (let ((fg (rgba 1 1 1 1)))
    (sdf/layer
      (sdf/fill (sdf/translate -0.6 0.0 (sdf/rounded-rect 0.07 0.85 0.05)) fg)
      (sdf/fill (sdf/translate 0.0 0.0 (sdf/rounded-rect 0.07 0.85 0.05)) fg)
      (sdf/fill (sdf/translate 0.6 0.0 (sdf/rounded-rect 0.07 0.85 0.05)) fg)
      (sdf/fill (sdf/translate -0.6 0.35 (sdf/rounded-rect 0.24 0.14 0.06)) fg)
      (sdf/fill (sdf/translate 0.0 -0.3 (sdf/rounded-rect 0.24 0.14 0.06)) fg)
      (sdf/fill (sdf/translate 0.6 0.1 (sdf/rounded-rect 0.24 0.14 0.06)) fg))))

;; `scope`: the gid of the rack or group it shows, 0 for every track.
;; `clips`: "on" (clip pads), "devices" or "off"; `buses`: "on" / "off".
;; Saved with the instance.
(def-kind mixer
  :document ((scope 0) (clips "on") (buses "off"))
  :view panel
  :icon "mixer-kind-tab-icon"
  :icon-fill '(0.22 0.74 0.42))
