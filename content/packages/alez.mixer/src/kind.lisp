;; The Mixer kind: a mixer panel of your own, beside the factory one.
;;
;; The factory *mixer* shows every track at a fixed height. Each `mixer` made
;; here is a module of the project (its own tab, a tile that drags into any
;; view, saved with the project) with its own settings:
;;
;;   scope   what it shows: every track, or one rack / group and nothing else
;;           (a rack's mixer beside the sequencer that plays it)
;;   show    what fills the room above each strip's controls: its clip
;;           pads, its device chain, both (clips over devices) or nothing
;;   buses   whether the sends and the main bus stand after the strips
;;
;; These belong to the project, not to a scene (a mixer that changed with the
;; scene would make no sense), so they are not the kind's :document, which is
;; per scene: they are kept here per instance and saved with the project's
;; views (see "Settings").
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

(import eseq.kinds :refer (groups selection tracks buses))
(import eseq.effects.effect-panels :as ep)
(import eseq.effects.instrument-panel :as ip)
(import eseq.effects.panel-data :as pd)
(import eseq.effects.param-controls :as pc)
(import eseq.seq-core-state)
(import eseq.mixer :as mixer)
(import eseq.scene-banks :refer (scene-viewed-bank))
(import eseq.views :as views)
(import eseq.view-kit)

(export panel scoped-group in-scope? focus-scope panel-menu
        set-scope! show! toggle-buses! scope-of show-of buses? clips? devices?
        pop-device device-buffer)

(def all-label "All tracks")

;; ── Settings ──
;; One row per mixer that changed something: (instance-id scope show buses).
;; `scope`: the gid of the rack or group it shows, 0 for every track.
;; `show`: what fills the room above the strips' controls, "clips",
;; "devices", "both" or "none". `buses`: 1 with the sends and the main bus, else 0.
(defstate settings (list))

(def default-settings (list 0 "clips" 0))

;; A project saved while these were the kind's :document (scope, clips
;; "on" / "devices" / "off", buses "on" / "off") still carries them in the
;; instance's document slots, though the kind declares none now. A mixer
;; with no row of its own reads them, so it reopens as it was saved; its
;; first change writes a row, which then wins. -1 and "" are "never saved".
(def legacy-settings (self)
  (let ((scope (__instance-doc-read self.id "scope" -1))
        (clips (__instance-doc-read self.id "clips" ""))
        (buses (__instance-doc-read self.id "buses" "")))
    (if (and (= scope -1) (= clips "") (= buses ""))
      default-settings
      (list (if (and (number? scope) (> scope 0)) scope 0)
            (cond ((= clips "devices") "devices")
                  ((= clips "off") "none")
                  (else "clips"))
            (if (= buses "on") 1 0)))))

(def settings-of (self)
  (let ((row (first (filter (lambda (r) (= (first r) self.id)) settings))))
    (if row (rest row) (legacy-settings self))))

(def scope-of (self) (nth (settings-of self) 0))
(def show-of (self) (nth (settings-of self) 1))
(def clips? (self) (or (= (show-of self) "clips") (= (show-of self) "both")))
(def devices? (self) (or (= (show-of self) "devices") (= (show-of self) "both")))
(def buses? (self) (= (nth (settings-of self) 2) 1))

(def set-settings! (self scope show buses)
  (set! settings
    (cons (list self.id scope show buses)
          (filter (lambda (r) (not (= (first r) self.id))) settings))))

(views/def-saved-state "alez.mixer"
  (lambda () settings)
  (lambda (rows)
    (set! settings
      (filter (lambda (r) (and (list? r) (= (len r) 4))) (if (list? rows) rows (list))))))

;; The rack or group instance `self` is scoped to; nil for every track, or
;; when the group is gone.
(def scoped-group (self)
  (if (> (scope-of self) 0)
    (first (filter (lambda (g) (= g.gid (scope-of self))) (groups)))
    nil))

(def scroll-group-of (self)
  (str "mixer-clip-slots-" self.id))

(def style (self)
  (dict :clips (clips? self) :devices (devices? self)
        :scroll-group (scroll-group-of self)
        :pop-device (lambda (d) (pop-device self d))))

;; ── Device tiles ──
;; Double-click a device in a strip's chain and it gets a tile of its own,
;; beside the mixer in the view showing (the mixer's pane splits; the rest of
;; the view keeps its shape). It is a tile like any other: it has a header,
;; drags, resizes and closes, and is saved with its view.
;;
;; Which device a tile shows is kept here, one row per tile:
;; (buffer kind owner did role slot). `kind` and `owner`: "track" and its
;; tid, or "bus" and its bid. An effect's `did` is the host's id for it,
;; which lasts only as long as the session: a reorder keeps it, a project
;; reopened gives every effect a new one. So the rows are saved with the
;; device's place (its role and slot in its chain) and come back with no
;; `did`: the tile finds its device by place, then holds on to its id again.
(defstate tiles (list))

(def device-buffer-prefix "*device ")

(def holder-devices (kind owner)
  (let ((holder (if (= kind "track")
                  (first (filter (lambda (t) (= t.tid owner)) (tracks)))
                  (first (filter (lambda (b) (= b.bid owner)) (buses))))))
    (if holder holder.devices (list))))

(def find-device (kind owner did)
  (first (filter (lambda (d) (= d.did did)) (holder-devices kind owner))))

(def tile-row (buffer)
  (first (filter (lambda (r) (= (first r) buffer)) tiles)))

;; The device tile `buffer` shows, or nil when it is gone.
(def tile-device (buffer)
  (let ((r (tile-row buffer)))
    (if r
      (if (nth r 3)
        (find-device (nth r 1) (nth r 2) (nth r 3))
        (first (filter (lambda (d) (and (= d.role (nth r 4)) (= d.slot (nth r 5))))
                       (holder-devices (nth r 1) (nth r 2)))))
      nil)))

(def device-kind (d) (if d.track "track" "bus"))
(def device-owner (d) (if d.track d.track.tid d.bus.bid))

(def set-tile-row! (row)
  (when (not (= (tile-row (first row)) row))
    (set! tiles (cons row (filter (lambda (r) (not (= (first r) (first row)))) tiles)))))

;; The tile already showing device d, else a name no tile has (a tile that
;; came with the project can carry the id another device has now).
(def free-buffer (d n)
  (let ((buffer (str device-buffer-prefix (device-kind d) " " (device-owner d) " " d.did
                     (if (> n 0) (str "." n) "") " *")))
    (if (tile-row buffer) (free-buffer d (+ n 1)) buffer)))

(def device-buffer (d)
  (let ((showing (first (filter (lambda (r)
                                  (let ((shown (tile-device (first r))))
                                    (and shown (= (nth r 1) (device-kind d))
                                         (= (nth r 2) (device-owner d)) (= shown.did d.did))))
                                tiles))))
    (if showing (first showing) (free-buffer d 0))))

;; The device's own panel, as the device panel draws it.
(def device-tile (buffer)
  (let ((d (tile-device buffer)))
    (box :key (str "device-tile-" buffer)
      :width :fill :height :fill :padding 0.4 :align :top
      (if d
        (if (= d.role "instrument")
          (ip/instrument-panel (pd/instrument-panel-of d.track d))
          (let ((fx (pd/fx-panel-of d)))
            (if (= d.role "midi-fx")
              (ep/midi-fx-panel (get fx :name) (get fx :params) fx)
              (ep/fx-panel (get fx :name) (get fx :params) fx))))
        (label "This device is no longer in the project"
          :font-size 10 :color :dim :bg :transparent))
      ;; A knob's "Clear p-locks" menu opens in the tile it was clicked in.
      (subtree :key (str "device-tile-plock-menu-" buffer) (pc/param-plock-menu-in buffer)))))

;; A device tile's icon: a module's faceplate, as a device pulled out of the
;; rack and stood on its own. One knob with its pointer up top; underneath,
;; what tells the two kinds apart: an effect has its in and out jacks, an
;; instrument its keys.
(defwidget device-tile-fx-icon
  :width 1 :height 1
  :state (selected)
  :shader
  (let ((fg (rgba 1 1 1 1)))
    (sdf/layer
      (sdf/stroke (sdf/rounded-rect 0.74 0.88 0.24) 0.12 fg)
      (sdf/stroke (sdf/translate 0.0 -0.26 (sdf/circle 0.3)) 0.12 fg)
      (sdf/fill (- (sdf/line 0.0 -0.26 0.15 -0.44) 0.07) fg)
      (sdf/fill (sdf/translate -0.32 0.46 (sdf/circle 0.13)) fg)
      (sdf/fill (sdf/translate 0.32 0.46 (sdf/circle 0.13)) fg))))

(defwidget device-tile-instrument-icon
  :width 1 :height 1
  :state (selected)
  :shader
  (let ((fg (rgba 1 1 1 1)))
    (sdf/layer
      (sdf/stroke (sdf/rounded-rect 0.74 0.88 0.24) 0.12 fg)
      (sdf/stroke (sdf/translate 0.0 -0.26 (sdf/circle 0.3)) 0.12 fg)
      (sdf/fill (- (sdf/line 0.0 -0.26 0.15 -0.44) 0.07) fg)
      (sdf/fill (sdf/translate -0.36 0.44 (sdf/rounded-rect 0.1 0.2 0.06)) fg)
      (sdf/fill (sdf/translate 0.0 0.44 (sdf/rounded-rect 0.1 0.2 0.06)) fg)
      (sdf/fill (sdf/translate 0.36 0.44 (sdf/rounded-rect 0.1 0.2 0.06)) fg))))

;; The chip behind the icon on a view's tab: the device slots' blue.
(def device-tile-fill '(0.14 0.42 0.92))

;; Draw tile `buffer`, which has a row. Its device's id is taken into the
;; row here (a row that came with the project has none yet).
(def define-device-panel (buffer)
  (let ((d (tile-device buffer))
        (r (tile-row buffer)))
    (do
      (when d
        (set-tile-row! (list buffer (nth r 1) (nth r 2) d.did d.role d.slot)))
      (views/def-panel buffer (if d d.name "Device") device-tile buffer)
      (views/def-buffer-icon buffer
        (if (and d (= d.role "instrument")) "device-tile-instrument-icon" "device-tile-fx-icon")
        device-tile-fill))))

;; The tile mixer `self` draws in: its own view's buffer; failing that the
;; buffer the click came from, or the one mixer the showing view holds.
(def host-buffer (self)
  (let ((own (views/instance-buffer self.id))
        (clicked (current-buffer-name)))
    (if own
      own
      (if (mixer-buffer? clicked)
        clicked
        (first (filter mixer-buffer? (views/showing-buffers)))))))

(def pop-device (self d)
  (let ((buffer (device-buffer d)))
    (do
      (set-tile-row! (list buffer (device-kind d) (device-owner d) d.did d.role d.slot))
      (define-device-panel buffer)
      (views/pop-out-beside (host-buffer self) buffer))))

;; Saved with each device's place as it is now; a device that is gone keeps
;; the place it had.
(views/def-saved-state "alez.mixer.tiles"
  (lambda ()
    (map (lambda (r)
           (let ((d (tile-device (first r))))
             (list (first r) (nth r 1) (nth r 2)
                   (if d d.role (nth r 4)) (if d d.slot (nth r 5)))))
         tiles))
  (lambda (rows)
    (set! tiles
      (map (lambda (r) (list (nth r 0) (nth r 1) (nth r 2) nil (nth r 3) (nth r 4)))
           (filter (lambda (r) (and (list? r) (= (len r) 5))) (if (list? rows) rows (list)))))))

;; A saved view naming a device tile asks for its panel after a load. A tile
;; from a project saved before the rows were kept has only its name, which
;; carries the id: an instrument's (0) still finds it, an effect's does not
;; (its tile says the device is gone).
(views/def-panel-provider "alez.mixer.devices"
  (lambda (buffer)
    (when (string-starts-with? buffer device-buffer-prefix)
      (do
        (when (not (tile-row buffer))
          (let ((parts (string-split buffer " ")))
            (when (= (len parts) 5)
              (let ((kind (nth parts 1))
                    (owner (read-string (nth parts 2)))
                    (did (read-string (nth parts 3))))
                (when (number? owner)
                  (set-tile-row! (list buffer kind owner nil
                                       (if (= did 0) "instrument" "") -1)))))))
        (when (tile-row buffer)
          (define-device-panel buffer))))))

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

;; All tracks inside group g (and any nested racks), in order.
(def group-tracks (g)
  (append g.tracks
    (reduce (lambda (acc child) (append acc (group-tracks child))) (list) g.racks)))

(def scope-tracks (self)
  (let ((g (scoped-group self)))
    (if g (group-tracks g) nil)))

;; Reveal the current scene's active clips inside mixer panel `self`'s own
;; scroll group (no-op when its clips are hidden or its buffer is unmounted).
(def reveal-clips! (self &optional (buffer nil))
  (when (and self (clips? self))
    (let ((buf (or buffer (views/instance-buffer self.id))))
      (when buf
        (mixer/reveal-scene-clips! buf (scroll-group-of self) (scope-tracks self))))))

(def mixer-buffer? (name)
  (string-starts-with? name "*mixer · "))

(views/def-view-shown-hook "alez.mixer"
  (lambda (shown)
    (for-each
      (lambda (entry)
        (when (mixer-buffer? (get entry :buffer))
          (let ((inst (instance-ref (get entry :instance))))
            (when inst
              (focus-scope inst)
              (reveal-clips! inst (get entry :buffer))))))
      shown)))

(add-hook mixer/scene-scroll-hook "alez.mixer"
  (lambda (scene bank)
    (for-each
      (lambda (v)
        (when (mixer-buffer? v.body)
          (let ((inst (instance-ref v.instance)))
            (when inst
              (reveal-clips! inst v.body)))))
      (views/all-instance-views))))

;; Show group gid alone (0: every track).
(def set-scope! (self gid)
  (set-settings! self gid (show-of self) (if (buses? self) 1 0))
  (focus-scope self)
  (reveal-clips! self))

;; ── Settings menu ──
;; The panel has no toolbar: its settings are a context menu, on a right-click
;; of the panel's own ground and at the end of every strip's menu.

;; Clips and devices are each on or off; `what` flips one.
(def show! (self what)
  (let ((clips (if (= what "clips") (not (clips? self)) (clips? self)))
        (devices (if (= what "devices") (not (devices? self)) (devices? self))))
    (set-settings! self (scope-of self)
      (if clips (if devices "both" "clips") (if devices "devices" "none"))
      (if (buses? self) 1 0))
    (when clips
      (reveal-clips! self))))

(def toggle-buses! (self)
  (set-settings! self (scope-of self) (show-of self) (if (buses? self) 0 1)))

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
                   :checked (= (scope-of self) gid)
                   :on-select (pick (lambda () (set-scope! self gid))))))
             (cons (list 0 all-label) (map (lambda (g) (list g.gid g.name)) (groups)))))
      (menu-separator :key "mixer-menu-sep")
      (menu-item "Clips" :key "mixer-menu-clips"
        :checked (clips? self)
        :on-select (pick (lambda () (show! self "clips"))))
      (menu-item "Devices" :key "mixer-menu-devices"
        :checked (devices? self)
        :on-select (pick (lambda () (show! self "devices"))))
      (menu-item "Buses" :key "mixer-menu-buses"
        :checked (buses? self)
        :on-select (pick (lambda () (toggle-buses! self)))))))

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
  (if (buses? self)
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

;; No :document: nothing about a mixer is per scene (see "Settings").
(def-kind mixer
  :document ()
  :view panel
  :icon "mixer-kind-tab-icon"
  :icon-fill '(0.22 0.74 0.42))
