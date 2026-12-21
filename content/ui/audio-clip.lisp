;; ui/audio-clip.lisp -- the audio clip editor (docs/audio-tracks-spec.md
;; §8.2), Ableton's clip view for an audio region: the region's whole source
;; as a waveform, with the part it plays between start and end markers.
;;
;; It shows in the lower panel's *piano-roll* buffer when the edited track
;; is an audio track, so double-clicking a region and the FX <-> editor
;; toggle reach it exactly as they reach the piano roll. The arrangement
;; binds the region (`bind!`); the region's fields come from the host's
;; `track.audio-regions`.
;;
;; With no region bound it is the Clip View of the track's session clip
;; (docs/audio-session-clips-spec.md §7.1): the clip the host names in
;; `track.audio-session` :shown (the one clip selected across the tracks;
;; "No clip selected" when it is none or another track's), with its start marker, loop brace, warp and pitch, written back
;; with `audio-clip-set!`. Clicking a mixer clip cell (`show-clip!`) shows
;; it here.

(module eseq.audio-clip)
(import eseq.kinds :refer (track song piano-roll browser select-region! clear-region!))

(export audio-clip bind! clear! bound-region editor region-label waveform-action
        session-clip show-clip! set-clip-warp! set-clip-bpm! set-edits-folded!
        window-start window-end set-view-range!
        audio-track? audition-toggle! toggle-reverse! toggle-warp! song-region-copy
        song-region-paste song-region-duplicate song-region-key region-copy-key
        region-paste-key region-paste-mix-key region-lift-key region-duplicate-key
        drop-sample-on-waveform set-paste-cursor! focus-key
        clip-beat beat-seconds clip-sixteenths sixteenths-seconds moved-loop-end
        clip-view-duration clip-view-start shown-markers adopt-clip-view!
        ;; The session sidebar's kit, which the piano roll's clip panel
        ;; shares so the two editors' sidebars look alike.
        fold-header section-body section-label bbs-field warp-dropdown
        session-panel-width session-column)

;; The bound region (track position and region id, -1 for none), the marker
;; window a drag is previewing (nil when none), the range a body drag selects
;; (source seconds, nil when none), and the waveform's view: visible start and
;; duration in source seconds (0 = the whole source).
(def-kind audio-clip
  :key ()
  :state ((track -1)
          (region -1)
          (pending :any :default nil)
          (range :any :default nil)
          (view-start 0.0)
          (view-duration 0)
          ;; The click cursor (source seconds; nil hides it).
          (cursor :any :default nil)
          ;; The session clip the view state above belongs to (-1: a region
          ;; or none), the musical coordinate frame those view seconds were
          ;; captured in (so auto-warp fold / undo keeps the exact same beat
          ;; range on screen with zero scroll jump!), and its start marker
          ;; while a drag previews it.
          (view-clip -1)
          (view-origin 0.0)
          (view-bpm 0.0)
          (view-warped false)
          (start-pending :any :default nil)
          ;; Warp markers ((sec beat) ...) a handle drag is previewing (nil
          ;; when none), and the selected marker's index (-1 for none).
          (warp-pending :any :default nil)
          (warp-selected -1)
          ;; The session panel's folded sections (Ableton's accordions).
          (clip-folded false)
          (warp-folded false)
          (edits-folded true)
          ;; Waveform sculpting controls (docs/audio-clip-sculpting-spec.md).
          (snap-mode "grid")
          (edge-mode "micro-fade")
          (edit-hover-id -1)
          (edit-expanded-id -1)
          (menu-open false)
          (menu-at :any :default nil)
          (menu-time 0.0)
          (menu-in-range false)))

(def bind! (i cid)
  (unless (and (= audio-clip.track i) (= audio-clip.region cid))
    (set! audio-clip.view-start 0.0)
    (set! audio-clip.view-duration 0)
    (set! audio-clip.cursor nil))
  (set! audio-clip.pending nil)
  (set! audio-clip.range nil)
  (set! audio-clip.view-clip -1)
  (set! audio-clip.track i)
  (set! audio-clip.region cid))

(def clear! ()
  (set! audio-clip.pending nil)
  (set! audio-clip.range nil)
  (set! audio-clip.region -1))

;; The bound region of track t (a map from t.audio-regions), or nil.
(def bound-region (t)
  (when (and t (= t.index audio-clip.track))
    (first (filter |r| (= (get r :cid) audio-clip.region) (or t.audio-regions '())))))

(def region-label (r)
  (str (get r :name) (if (get r :loaded) "" " (offline)")))

;; `text` cut to `n` characters with an ellipsis: labels do not clip.
(def truncate-text (text n)
  (if (> (len text) n) (str (substring text 0 (- n 3)) "...") text))

;; The timeline beat where source second `sec` plays in region r (its first
;; pass), clamped to the region.
(def beat-at-second (r sec)
  (let ((beats-per-second (if (> r.span 0) (/ (- r.end r.start) r.span) 0)))
    (max r.start (min r.end (+ r.start (* (- sec r.offset) beats-per-second))))))

;; A session clip's map (track.audio-session) rather than a region's: it has
;; no :cid.
(def session? (r) (= (get r :cid) nil))

;; The marker window — the part of the source the region plays, or its loop
;; while it loops: the drag preview while one is live, else the region's. A
;; session clip's is its loop brace, looping or not (Ableton's loop bar,
;; greyed while off); its start sits in the flag row under it, and a clip
;; that does not loop ends at the brace's end.
(def region-window-start (r)
  (if (session? r)
    r.loop-start
    (if r.loop r.loop-start r.offset)))

(def region-window-end (r)
  (if (session? r)
    r.loop-end
    (if r.loop r.loop-end (+ r.offset r.span))))

;; A body drag selected [start, end) source seconds. The range stays in the
;; clip view either way; when it lies inside the part the region plays, the
;; same stretch of the timeline is selected too, so Cmd+D / Backspace act on
;; it there (Ableton selects in the clip view and the arrangement together).
;; A range outside it is audio not on the timeline: nothing there to select,
;; but Cmd+C still copies it (see `range-copy`).
(def select-range! (r start end)
  (let ((beat-a (beat-at-second r start))
        (beat-b (beat-at-second r end))
        (t (track audio-clip.track)))
    (set! audio-clip.range (dict :start start :end end))
    (if (and t (> beat-b beat-a)
             (>= start (region-window-start r))
             (<= end (region-window-end r)))
      (select-region! t t beat-a beat-b)
      (clear-region!))))

(def window-start (r)
  (let ((p audio-clip.pending))
    (if p (get p :start) (region-window-start r))))

(def window-end (r)
  (let ((p audio-clip.pending))
    (if p (get p :end) (region-window-end r))))

(def set-window! (r start end live)
  (when (> end start)
    (unless (and (= start (region-window-start r)) (= end (region-window-end r)))
      (if (session? r)
        (set-clip-window! r start end)
        (host-command "audio-region-set-window"
          (dict :id r.cid :offset start :length (- end start) :live live))))))

(def commit-window (r start end)
  (set! audio-clip.pending nil)
  (set-window! r start end false))

;; The visible duration: 0 in the state means the whole source.
(def visible-duration (duration)
  (if (= audio-clip.view-duration 0) duration audio-clip.view-duration))

;; Keep the view inside the source, so a scroll never pushes either marker
;; out of reach (unzoomed, the view is the whole source and cannot move).
(def clamp-view-start (start duration)
  (max 0 (min start (max 0 (- duration (visible-duration duration))))))

;; Programmatically set both visible start and duration in source seconds
;; (used by the bottom detail bar's clip overview scrub/zoom).
(def set-view-range! (duration start view-duration)
  (let ((total (max 0.001 duration))
        (dur (max 0.01 (min (max 0.001 duration) view-duration))))
    (set! audio-clip.view-duration (if (>= dur (- total 0.001)) 0 dur))
    (set! audio-clip.view-start (max 0 (min start (max 0 (- total dur)))))))

;; Bar and marker drags preview locally and commit once on release, so a
;; drag is one undo step; a selection made without one commits at once.
(def waveform-action (r event)
  (when (session? r)
    (if (not (= audio-clip.view-clip r.id))
      (adopt-clip-view! r)
      (sync-clip-view-coords! r)))
  (let ((duration r.duration))
    (match event.type
      :set-cursor
      (do
        (set! audio-clip.cursor event.time)
        (set! audio-clip.range nil)
        (set! audio-clip.warp-selected -1))
      ;; A body drag selects a range (never the markers: only the bar moves
      ;; those); the release mirrors it onto the timeline.
      :set-range
      (do
        (set! audio-clip.warp-selected -1)
        (set! audio-clip.range (dict :start (max 0 event.start) :end (min duration event.end))))
      :end-range
      (cond
        ((not (> event.end event.start)) (set! audio-clip.range nil))
        ;; A session clip is not on the timeline: the range stays here.
        ((session? r)
         (set! audio-clip.range (dict :start (max 0 event.start) :end (min duration event.end))))
        (else (select-range! r (max 0 event.start) (min duration event.end))))
      :begin-marker-drag
      (do
        (set! audio-clip.cursor nil)
        (set! audio-clip.pending (dict :start (window-start r) :end (window-end r) :drag true)))
      :set-selection
      (let ((start (max 0 event.start))
            (end (min duration event.end)))
        (if (and audio-clip.pending (get audio-clip.pending :drag))
          (set! audio-clip.pending (dict :start start :end end :drag true))
          (commit-window r start end)))
      :end-marker-drag
      (let ((p audio-clip.pending))
        (if p (commit-window r (get p :start) (get p :end)) nil))
      ;; The start flag drags as the one slice: a drag previews it and the
      ;; release writes it.
      :move-slice
      (do
        (set! audio-clip.cursor nil)
        (set! audio-clip.start-pending (max 0 (min event.time duration))))
      :end-slice-drag
      (let ((p audio-clip.start-pending))
        (set! audio-clip.start-pending nil)
        (when (and (number? p) (session? r)) (set-clip-start! r p)))
      :add-warp-marker
      (do
        (set! audio-clip.cursor nil)
        (add-warp-marker! r event.time event.beat))
      :select-warp-marker
      (do
        (set! audio-clip.cursor nil)
        (set! audio-clip.warp-selected event.index))
      :move-warp-marker (move-warp-marker! r event.index (get event :beat) (get event :source))
      :end-warp-marker-drag (end-warp-marker-drag! r)
      :delete-warp-marker (delete-warp-marker! r event.index)
      :context-menu
      (when (session? r)
        (let ((t (or (get event :time) 0.0))
              (in-r (= (get event :in-range) true)))
          (set! audio-clip.menu-at (get event :at))
          (set! audio-clip.menu-time t)
          (set! audio-clip.menu-in-range in-r)
          (unless in-r
            (set! audio-clip.cursor t)
            (set! audio-clip.range nil)
            (set! audio-clip.warp-selected -1))
          (set! audio-clip.menu-open true)))
      :move-stamp
      (when (session? r)
        (host-command "audio-clip-stamp-update" (dict :at (max 0 (or (get event :time) 0.0)))))
      :trim-stamp-start
      (when (session? r)
        (host-command "audio-clip-stamp-update" (dict :trim-start-sec (max 0 (or (get event :time) 0.0)))))
      :trim-stamp-end
      (when (session? r)
        (host-command "audio-clip-stamp-update" (dict :trim-end-sec (max 0 (or (get event :time) 0.0)))))
      :end-stamp-drag nil
      :commit-stamp
      (when (session? r)
        (host-command "audio-clip-stamp-commit" (dict)))
      :cancel-stamp
      (when (session? r)
        (host-command "audio-clip-stamp-cancel" (dict)))
      :nudge-stamp
      (when (and (session? r) r.stamp)
        (let ((dir (or (get event :dir) 0))
              (fine (= (get event :fine) true)))
          (let ((step (if fine 0.005 (if (warped? r) (/ 15.0 (max 20 r.sample-bpm)) 0.02))))
            (host-command "audio-clip-stamp-update"
              (dict :at (max 0 (+ (get r.stamp :start) (* dir step))))))))
      :nudge-stamp-gain
      (when (and (session? r) r.stamp)
        (let ((dir (or (get event :dir) 0)))
          (host-command "audio-clip-stamp-update"
            (dict :gain-db (+ (or (get r.stamp :gain-db) 0.0) dir)))))
      :scroll-view
      (do
        (set! audio-clip.view-start
          (clamp-clip-view-start r (+ audio-clip.view-start event.delta-time)))
        (when (session? r) (record-clip-view-coords! r)))
      :zoom-view
      (let ((total (view-total r)))
        (let ((current (visible-duration total)))
          (let ((anchor-ratio (/ (- event.anchor-time audio-clip.view-start) current))
                (next (max 0.001 (min total (/ current event.factor)))))
            (set! audio-clip.view-duration next)
            (set! audio-clip.view-start
              (clamp-clip-view-start r (- event.anchor-time (* anchor-ratio next))))
            (when (session? r) (record-clip-view-coords! r)))))
      _ nil)))

;; ── The clip panel (Ableton's Clip / Audio boxes) ──────────────────────────

(def panel-width 29)
;; A session clip's panel is one column (Ableton's), its sections scrolling
;; under the clip's name.
(def session-panel-width 16)
(def session-column 13.4)

(def section-label (key text)
  (label text :key key :font-size 10 :color :dim :bg :transparent))

;; A seconds field: drag or type; a drag is one undo step.
(def seconds-field (key value lo hi on-change)
  (number-picker :key key :width 6.4 :height 1.05 :font-size 10
    :value value :min lo :max hi :decimals 3 :unit " s"
    :on-change on-change))

(def channel-modes (list "stereo" "mono" "left" "right" "swap"))

(def channel-mode-label (mode)
  (match mode
    "mono" "Mono"
    "left" "Left"
    "right" "Right"
    "swap" "Swap"
    _ "Stereo"))

(def next-channel-mode (mode)
  (match mode
    "stereo" "mono"
    "mono" "left"
    "left" "right"
    "right" "swap"
    _ "stereo"))

(def audition-toggle! ()
  (if browser.preview-playing
    (do (host-command "audio-region-audition" (dict :stop true)) true)
    (let ((r (bound-region (track audio-clip.track))))
      (if (= r nil)
        (let ((c (session-clip piano-roll.track)))
          (if (and c audio-clip.range (= audio-clip.view-clip c.id))
            (do
              (host-command "audio-clip-audition-range"
                (dict :track c.track :id c.id
                      :start (get audio-clip.range :start)
                      :end (get audio-clip.range :end)))
              true)
            false))
        (let ((range audio-clip.range))
          (if range
            (host-command "audio-region-audition"
              (dict :id r.cid :start (get range :start) :end (get range :end)))
            (host-command "audio-region-audition" (dict :id r.cid)))
          true)))))

(def toggle-reverse! ()
  (let ((r (bound-region (track audio-clip.track))))
    (if (= r nil)
      (let ((c (session-clip piano-roll.track)))
        (if (and c audio-clip.range (= audio-clip.view-clip c.id))
          (do
            (host-command "audio-clip-reverse-range"
              (dict :track c.track :id c.id
                    :start (get audio-clip.range :start)
                    :end (get audio-clip.range :end)
                    :edge audio-clip.edge-mode))
            true)
          false))
      (do
        (host-command "audio-region-set" (dict :id r.cid :reversed (not r.reversed)))
        true))))

(def toggle-warp! ()
  (let ((r (bound-region (track audio-clip.track)))
        (c (session-clip piano-roll.track)))
    (cond
      ((and (= r nil) c) (do (set-clip-warp! c (if c.warp "off" c.warp-mode)) true))
      ((= r nil) false)
      (else (do
        (host-command "audio-region-set" (dict :id r.cid :warp (not r.warp)))
        true)))))

(def warp-mode-label (mode)
  (match mode
    "complex" "Complex"
    "repitch" "Re-Pitch"
    _ "Beats"))

(def warp-preserve-label (p)
  (match (round p)
    0 "1 Bar"
    1 "1/2"
    2 "1/4"
    3 "1/8"
    4 "1/16"
    5 "1/32"
    _ "Transients"))

(def warp-fill-label (f)
  (match (round f)
    0 "Off"
    2 "Ping-Pong"
    _ "Loop"))

;; The warp controls' dropdowns: their options (labels) in menu order, and
;; each label back to the value it stands for.
(def warp-mode-options '("Beats" "Complex" "Re-Pitch"))

(def warp-mode-for-label (l)
  (match l
    "Complex" "complex"
    "Re-Pitch" "repitch"
    _ "beats"))

;; Transients first, then 1 Bar down to 1/32 (values 6, 0 … 5).
(def warp-preserve-values '(6 0 1 2 3 4 5))

(def warp-preserve-options (map warp-preserve-label warp-preserve-values))

(def warp-preserve-for-label (l)
  (let ((hits (filter (lambda (v) (= (warp-preserve-label v) l)) warp-preserve-values)))
    (if (empty? hits) 6 (first hits))))

(def warp-fill-options '("Off" "Loop" "Ping-Pong"))

(def warp-fill-for-label (l)
  (match l
    "Off" 0
    "Ping-Pong" 2
    _ 1))

;; A labelled warp dropdown: `text` above it, `on-pick` called with the
;; picked label.
(def warp-dropdown (key text width value options on-pick)
  (v-stack :gap 0.1
    (section-label (str key "-label") text)
    (dropdown :key key :width width :height 1.05 :font-size 10
      :badge-color :transparent
      :value value :options options
      :on-change on-pick)))

(def clip-section (r)
  (let ((start (region-window-start r))
        (end (region-window-end r))
        (duration r.duration))
    (v-stack :key "audio-clip-clip" :width 13.4 :gap 0.3
      (section-label "audio-clip-clip-label" "Clip")
      (h-stack :width :fill :gap 0.4
        (v-stack :gap 0.1
          (section-label "audio-clip-start-label" (if r.loop "Position" "Start"))
          (seconds-field "audio-clip-start" start 0 (max 0 (- end 0.001))
            (lambda (v) (set-window! r v end true))))
        (v-stack :gap 0.1
          (section-label "audio-clip-end-label" (if r.loop "Loop end" "End"))
          (seconds-field "audio-clip-end" end (+ start 0.001) duration
            (lambda (v) (set-window! r start v true)))))
      ;; Looping & standalone clip audition.
      (h-stack :width :fill :gap 0.4
        (button "Loop" :key "audio-clip-loop" :width 6.4 :height 1.05 :font-size 10
          :active r.loop
          :active-background-color '(rgba 0.95 0.62 0.25 1)
          :active-color :black
          :on-click (lambda (e) (host-command "audio-region-set" (dict :id r.cid :loop (not r.loop)))))
        (button (if browser.preview-playing "Stop" "Play") :key "audio-clip-audition"
          :width 6.4 :height 1.05 :font-size 10
          :active browser.preview-playing
          :active-background-color '(rgba 0.40 0.78 0.55 1)
          :active-color :black
          :on-click (lambda (e) (audition-toggle!))))
      ;; Warp & Reverse toggles.
      (h-stack :width :fill :gap 0.4
        (button "Warp" :key "audio-clip-warp" :width 6.4 :height 1.05 :font-size 10
          :active r.warp
          :active-background-color '(rgba 0.95 0.62 0.25 1)
          :active-color :black
          :on-click (lambda (e)
            (host-command "audio-region-set" (dict :id r.cid :warp (not r.warp)))))
        (button "Reverse" :key "audio-clip-reverse" :width 6.4 :height 1.05 :font-size 10
          :active r.reversed
          :active-background-color '(rgba 0.95 0.62 0.25 1)
          :active-color :black
          :on-click (lambda (e)
            (host-command "audio-region-set" (dict :id r.cid :reversed (not r.reversed)))))))))

(def warp-section (r)
  (when r.warp
    (v-stack :key "audio-clip-warp-controls" :width :fill :gap 0.3
      (section-label "audio-clip-warp-label" "Warp")
      (h-stack :width :fill :gap 0.35
        (warp-dropdown "audio-clip-warp-mode" "Mode" 7.4
          (warp-mode-label r.warp-mode) warp-mode-options
          (lambda (l)
            (host-command "audio-region-set"
              (dict :id r.cid :warp-mode (warp-mode-for-label l)))))
        (number-picker :key "audio-clip-warp-bpm"
          :width 10.2 :height 1.05 :font-size 10
          :value r.sample-bpm :min 20 :max 400 :decimals 2 :unit " BPM"
          :on-change (lambda (v)
            (host-command "audio-region-set"
              (dict :id r.cid :sample-bpm v :live true))))
        (button "÷2" :key "audio-clip-warp-half" :width 4.6 :height 1.05 :font-size 10
          :on-click (lambda (e)
            (host-command "audio-region-set" (dict :id r.cid :warp-scale 0.5))))
        (button "×2" :key "audio-clip-warp-double" :width 4.6 :height 1.05 :font-size 10
          :on-click (lambda (e)
            (host-command "audio-region-set" (dict :id r.cid :warp-scale 2.0)))))
      (when (= r.warp-mode "beats")
        (h-stack :width :fill :gap 0.35
          (warp-dropdown "audio-clip-warp-preserve" "Preserve" 9.6
            (warp-preserve-label r.warp-preserve) warp-preserve-options
            (lambda (l)
              (host-command "audio-region-set"
                (dict :id r.cid :warp-preserve (warp-preserve-for-label l)))))
          (warp-dropdown "audio-clip-warp-fill" "Loop Mode" 8.8
            (warp-fill-label r.warp-fill) warp-fill-options
            (lambda (l)
              (host-command "audio-region-set"
                (dict :id r.cid :warp-fill (warp-fill-for-label l)))))
          (number-picker :key "audio-clip-warp-decay"
            :width 7.8 :height 1.05 :font-size 10
            :value (* r.warp-decay 100.0) :min 0 :max 100 :decimals 0 :unit "%"
            :on-change (lambda (v)
              (host-command "audio-region-set"
                (dict :id r.cid :warp-decay (/ v 100.0) :live true)))))))))

(def audio-section (r)
  (v-stack :key "audio-clip-audio" :width 12.8 :gap 0.3
    (section-label "audio-clip-audio-label" "Audio")
    ;; The standard device knobs: focus one and type a value, as on any
    ;; instrument or effect panel.
    (h-stack :width :fill :gap 0.4
      (knob-number :key "audio-clip-gain" :label "Gain" :unit "dB" :decimals 1
        :min -36 :max 12 :origin 0 :value r.gain
        :font-size 9.5 :label-font-size 9.0 :text-color :dim :label-color :dim
        :width 6.1 :height 3.25 :knob-size 2.85
        :on-change (lambda (v)
          (host-command "audio-region-set" (dict :id r.cid :gain v :live true))))
      (knob-number :key "audio-clip-pitch" :label "Pitch" :unit "st" :decimals 0
        :min -24 :max 24 :step 1 :origin 0 :value r.pitch
        :font-size 9.5 :label-font-size 9.0 :text-color :dim :label-color :dim
        :width 6.1 :height 3.25 :knob-size 2.85
        :on-change (lambda (v)
          (host-command "audio-region-set" (dict :id r.cid :pitch (round v) :live true)))))
    ;; Polarity invert, non-destructive normalize, and channel mode utilities.
    (h-stack :width :fill :gap 0.35
      (button "Ø" :key "audio-clip-polarity" :width 2.4 :height 1.05 :font-size 10
        :active r.polarity-invert
        :active-background-color '(rgba 0.95 0.62 0.25 1)
        :active-color :black
        :on-click (lambda (e)
          (host-command "audio-region-set"
            (dict :id r.cid :polarity-invert (not r.polarity-invert)))))
      (button "Norm" :key "audio-clip-normalize" :width 4.1 :height 1.05 :font-size 10
        :on-click (lambda (e)
          (host-command "audio-regions-normalize" (dict :id r.cid :target-db -0.3))))
      (button (channel-mode-label r.channel-mode) :key "audio-clip-channel-mode"
        :width 5.4 :height 1.05 :font-size 10
        :active (not (= r.channel-mode "stereo"))
        :active-background-color '(rgba 0.45 0.72 0.92 1)
        :active-color :black
        :on-click (lambda (e)
          (host-command "audio-region-set"
            (dict :id r.cid :channel-mode (next-channel-mode r.channel-mode))))))))

(def clip-panel (r)
  (box :key "audio-clip-panel" :width panel-width :height :fill :padding 0.8
    :background-color :mixer-strip-bg
    (v-stack :width :fill :gap 0.45
      (box :key "audio-clip-name-drag" :width :fill :bg :transparent
        :drag-type "audio-region" :drag-modifier :none
        :drag-payload (dict :region r.cid :label (region-label r))
        (label (region-label r) :truncate true :key "audio-clip-name" :font-size 11 :bg :transparent))
      (h-stack :width :fill :gap 1.0
        (clip-section r)
        (audio-section r))
      (warp-section r))))

(def waveform-view (r)
  (subtree :key (str "audio-clip-waveform-" r.sample)
    (box :flex 1 :width 0 :height :fill :padding 0.2
      (waveform
        :key "audio-clip-waveform"
        :width :fill
        :height :fill
        :header-height 0.9
        :ruler-font-size 9
   ;     :ruler-color :sampler-grid
    ;    :ruler-bg :sampler-control-bg
        :grid-major-color :sampler-grid
        :grid-minor-color :sampler-grid
;        :bg :sampler-control-bg
        :focusable true
        :marker-selection true
        ;; Ableton's clip view: a start/end bar under the ruler with thin
        ;; lines through the waveform, not the sampler's flags.
        :marker-style :bar
        :marker-color '(rgba 0.62 0.82 0.93 1)
        :active-marker-color :widget-knob-filled
        :waveform-color :fg
        :inactive-waveform-color '(rgba 0.32 0.32 0.32 1)
        :buffer (dict :registry-key r.sample)
        :stereo-lanes true
        :gain (pow 10 (/ r.gain 20))
        :view-start (clamp-view-start audio-clip.view-start r.duration)
        :view-duration (visible-duration r.duration)
        ;; The click cursor, hidden while the song plays (the playhead
        ;; is the line then).
        :cursor-time (when (= song.mode "stopped") audio-clip.cursor)
        ;; The playhead follows the song: the widget maps the bound song
        ;; position through the region (and its loop) onto source seconds,
        ;; so this view never reruns per frame. It shows only while the song
        ;; is inside THIS region (a region being viewed while another plays
        ;; shows none) and only while it plays.
        :playhead-beat (if (= song.mode "stopped") nil #'song.position)
        ;; loop-start/-end are 0 when the region does not loop, which the
        ;; widget reads as no loop.
        :playhead-map (dict :start r.start :end r.end :offset r.offset :span r.span
                        :loop-start r.loop-start :loop-end r.loop-end
                        :reversed r.reversed)
        :selection-start (window-start r)
        :selection-end (window-end r)
        :range-start (when audio-clip.range (get audio-clip.range :start))
        :range-end (when audio-clip.range (get audio-clip.range :end))
        :time-ruler (dict :mode :seconds)
        :on-focus-key focus-key
        :on-action |event| (waveform-action r event)))))


;; ── Session clips (Ableton's Clip View for a mixer clip) ───────────────────

;; Track t's session clip the Clip View shows (a map from
;; t.audio-session :clips), or nil.
(def session-clip (t)
  (let ((s (if (= t nil) nil t.audio-session)))
    (if (= s nil)
      nil
      (let ((id (get s :shown)))
        (if (= id nil)
          nil
          (first (filter |c| (= (get c :id) id) (get s :clips))))))))

(def record-clip-view-coords! (c)
  (set! audio-clip.view-warped (warped? c))
  (set! audio-clip.view-origin (if (warped? c) (clip-origin c) 0.0))
  (set! audio-clip.view-bpm (if (warped? c) c.sample-bpm 0.0)))

;; Whether `c`'s musical axis (origin or sample-bpm) changed since the current
;; `view-start`/`view-duration` were recorded (e.g. Warp-as-an-Op auto-fold or
;; Cmd+Z / Esc unfold).
(def clip-view-coords-shifted? (c)
  (and (= audio-clip.view-clip c.id)
       audio-clip.view-warped
       (warped? c)
       (> audio-clip.view-bpm 0)
       (> c.sample-bpm 0)
       (or (> (abs (- (clip-origin c) audio-clip.view-origin)) 1e-6)
           (> (abs (- c.sample-bpm audio-clip.view-bpm)) 1e-3))))

;; Project `audio-clip.view-start` / `audio-clip.view-duration` onto `c`'s
;; current musical axis so the exact same beat range stays pinned on screen!
(def mapped-clip-view-duration (c)
  (let ((total (view-total c)))
    (if (= audio-clip.view-duration 0)
      total
      (if (clip-view-coords-shifted? c)
        (max 0.001 (min total (* audio-clip.view-duration (/ audio-clip.view-bpm c.sample-bpm))))
        (visible-duration total)))))

(def mapped-clip-view-start (c)
  (let ((dur (mapped-clip-view-duration c))
        (lo (view-lo c))
        (total (view-total c)))
    (let ((raw (if (clip-view-coords-shifted? c)
                 (let ((beat (/ (* (- audio-clip.view-start audio-clip.view-origin) audio-clip.view-bpm) 60)))
                   (+ (clip-origin c) (/ (* beat 60) c.sample-bpm)))
                 audio-clip.view-start)))
      (+ lo (max 0 (min (- raw lo) (max 0 (- total dur))))))))

;; Commit any coordinate-frame shift back into `audio-clip` state before the
;; next scroll/zoom/drag acts on `audio-clip.view-start`.
(def sync-clip-view-coords! (c)
  (when (clip-view-coords-shifted? c)
    (let ((s (mapped-clip-view-start c))
          (d (mapped-clip-view-duration c)))
      (set! audio-clip.view-start s)
      (when (> audio-clip.view-duration 0)
        (set! audio-clip.view-duration d))
      (record-clip-view-coords! c))))

;; The view state (zoom, scroll, cursor, range) becomes clip c's, from the
;; whole source, the first time it acts on c.
(def adopt-clip-view! (c)
  (set! audio-clip.view-clip c.id)
  (set! audio-clip.view-start 0.0)
  (set! audio-clip.view-duration 0)
  (record-clip-view-coords! c)
  (set! audio-clip.cursor nil)
  (set! audio-clip.range nil)
  (set! audio-clip.pending nil)
  (set! audio-clip.start-pending nil)
  (set! audio-clip.warp-pending nil)
  (set! audio-clip.warp-selected -1)
  (set! audio-clip.edit-hover-id -1)
  (set! audio-clip.edit-expanded-id -1)
  (set! audio-clip.menu-open false))

;; Clip cell c (a mixer cell of an audio track) shows in the Clip View: any
;; bound region of its track lets go, and the lower panel shows the editor.
;; With `open` false the clip is only selected (the Clip View shows it if it
;; is what the lower panel shows): a launch or a single click never pulls
;; the panel off the FX; a double-click opens it. The host selects the clip
;; itself when the click launches it; `audio-clip-select!` covers a cell
;; that is only shown.
(def show-clip! (c &optional (open true))
  (let ((t c.track))
    (when (audio-track? t)
      (when (= audio-clip.track t.index)
        (set! audio-clip.region -1)
        (set! audio-clip.pending nil)
        (set! audio-clip.range nil))
      (audio-clip-select! t.index c.pid)
      (when (and open (not (eseq.seq-panels/clip-editor-lower-visible?)))
        (eseq.seq-panels/seq-open-piano-roll-bottom-for-track t.index)))))

;; Source seconds of clip c as frames.
(def clip-frames (c sec)
  (round (* (max 0 sec) c.sample-rate)))

;; The view's numbers for clip c: the whole source until the view is c's.
(def clip-view-start (c)
  (if (= audio-clip.view-clip c.id) (mapped-clip-view-start c) (view-lo c)))

(def clip-view-duration (c)
  (if (= audio-clip.view-clip c.id) (mapped-clip-view-duration c) (view-total c)))

;; The marker window [start, end) seconds written back: a looping clip's
;; loop brace, else its start and end.
(def set-clip-window! (c start end)
  (when (> end start)
    (if (or c.looping (< c.start end))
      (audio-clip-set! c.track c.id :loop (list (clip-frames c start) (clip-frames c end)))
      ;; Not looping, the clip plays from its start to the brace's end: a
      ;; brace pulled in past the start brings the start along.
      (audio-clip-set! c.track c.id :start (clip-frames c start)
        :loop (list (clip-frames c start) (clip-frames c end))))))

(def set-clip-start! (c sec)
  (audio-clip-set! c.track c.id :start (clip-frames c (min sec c.duration))))

(def set-clip-looping! (c on)
  (if on
    (audio-clip-set! c.track c.id :looping true)
    ;; Unlooped, the clip plays from its start: keep the start inside.
    (audio-clip-set! c.track c.id :looping false)))

;; Warp on/off and mode: "beats", "repitch" or "off".
(def set-clip-warp! (c mode)
  (audio-clip-set! c.track c.id :warp mode))

(def set-clip-bpm! (c bpm)
  (audio-clip-set! c.track c.id :sample-bpm (max 20 (min 400 bpm))))

(def set-edits-folded! (folded)
  (set! audio-clip.edits-folded folded))

(def clip-label (c)
  (let ((name (get c :name)))
    (if (or (= name nil) (= name "")) (truncate-text (get c :source) 48) name)))

;; ── Clip times: transport time when warped, seconds when not ────────────
;; A warped clip plays to the transport's grid, so its start and loop read
;; in bars, beats and sixteenths, Ableton's "1. 1. 1": a source second is a
;; beat counted from the clip's downbeat anchor at its sample BPM, bar 1
;; starting at the anchor and the bar before it -1, as the ruler counts.
;; Unwarped, they are source seconds.

(def warped? (c) (and c.warp (number? c.warp-anchor) (> c.sample-bpm 0)))

;; Musical grid tempo for clip c: the clip's own sample BPM when warped, or the
;; project tempo when unwarped so disabling Warp keeps the in-time bar/beat
;; ruler and grid snapping without stretching any audio.
(def grid-bpm (c)
  (if (warped? c)
    c.sample-bpm
    (let ((pb (get c :project-bpm)))
      (if (and (number? pb) (> pb 0)) pb (if (and (number? c.sample-bpm) (> c.sample-bpm 0)) c.sample-bpm 0)))))

(def grid-origin (c)
  (if (warped? c) (clip-origin c) 0.0))

(def has-grid? (c) (> (grid-bpm c) 0))

;; Warped clip c's warp markers ((sec beat) ...) when there are enough
;; to bend its beats (two or more), else nil (docs/warp-markers-spec.md).
(def clip-markers (c)
  (when (and (warped? c) (list? c.warp-markers) (>= (len c.warp-markers) 2)) c.warp-markers))

;; Warped clip c's markers, every one (nil unwarped): what the strip edits.
(def all-markers (c)
  (when (warped? c) (if (list? c.warp-markers) c.warp-markers (list))))

;; Where c's beat 0 sits in source seconds on its straight line: the
;; anchor, or with one marker the line through it (as the player has it).
(def clip-origin (c)
  (let ((ms (all-markers c)))
    (if (and ms (= (len ms) 1))
      (- (nth (nth ms 0) 0) (/ (* (nth (nth ms 0) 1) 60) c.sample-bpm))
      c.warp-anchor)))

;; Source second `sec` on the waveform's axis: itself, or warped by markers
;; the beat the markers give it, a beat per sample-BPM beat from the origin
;; (the grid never moves while markers do).
(def clip-axis (c sec)
  (if (clip-markers c) (+ (clip-origin c) (/ (* (clip-beat c sec) 60) c.sample-bpm)) sec))

;; The view's axis for c: from source 0's place (0, or warped by markers
;; possibly before 0) over the clip's length on it.
(def view-lo (c)
  (if (and (session? c) (clip-markers c)) (min 0 (clip-axis c 0)) 0))
(def view-total (c)
  (if (and (session? c) (clip-markers c)) (- (clip-axis c c.duration) (view-lo c)) c.duration))

;; A view start for c kept on its axis.
(def clamp-clip-view-start (c start)
  (let ((lo (view-lo c)))
    (+ lo (clamp-view-start (- start lo) (view-total c)))))

;; Piecewise lookup in markers ms: the beat at source second x, or (inv?)
;; the second at beat x; past the ends, the sample BPM `bpm` again from the
;; end marker (instruments/warp_map.rs plays the same map).
(def marker-lookup (ms x inv? bpm)
  (let ((k (if inv? 1 0)) (v (if inv? 0 1)) (first (nth ms 0)) (last (nth ms (- (len ms) 1))))
    (cond
      ((< x (nth first k)) (marker-past first x k v inv? bpm))
      ((> x (nth last k)) (marker-past last x k v inv? bpm))
      (true (marker-segment ms x k v 0 (- (len ms) 2))))))

;; marker-lookup past end marker m, at the sample BPM.
(def marker-past (m x k v inv? bpm)
  (+ (nth m v) (* (- x (nth m k)) (if inv? (/ 60 bpm) (/ bpm 60)))))

;; marker-lookup from segment i (markers i, i+1) on, reading key k and value
;; v of each marker; segment `last` extends past the final marker.
(def marker-segment (ms x k v i last)
  (if (and (< i last) (<= (nth (nth ms (+ i 1)) k) x))
    (marker-segment ms x k v (+ i 1) last)
    (let ((a (nth ms i)) (b (nth ms (+ i 1))))
      (+ (nth a v)
         (* (- x (nth a k)) (/ (- (nth b v) (nth a v)) (- (nth b k) (nth a k))))))))

;; Clip c's beat (0 = 1.1.1) at source second `sec`, and back:
;; through its warp markers when warped, else its musical grid BPM from its
;; grid origin (sample BPM when warped, project BPM when unwarped).
(def clip-beat (c sec)
  (let ((ms (clip-markers c)))
    (if ms (marker-lookup ms sec false c.sample-bpm) (/ (* (- sec (grid-origin c)) (grid-bpm c)) 60))))
(def beat-seconds (c beat)
  (let ((ms (clip-markers c)))
    (if ms (marker-lookup ms beat true c.sample-bpm) (+ (grid-origin c) (/ (* beat 60) (grid-bpm c))))))

;; ── Warp marker edits (the strip under the loop bar) ───────────────────
;; Markers are ((sec beat) ...) sorted by beat. A drag previews in
;; audio-clip.warp-pending and writes once on release.

;; The least beat kept between neighbouring markers (the host keeps 1/256).
(def marker-gap () (/ 1 128))

;; c with markers ms, its start and loop kept on the beats they were on
;; (Ableton: markers stretch the audio under a loop that stays at its bars).
;; A loop running to the source's end keeps running to it.
(def with-markers (c ms)
  (let ((moved (merge c :warp-markers ms))
        (keep (lambda (sec) (clip-beat c sec))))
    (let ((place (lambda (sec)
                   (if (>= sec (- c.duration 0.0001))
                     sec
                     (max 0 (min c.duration (beat-seconds moved (keep sec))))))))
      (merge moved :start (place c.start) :loop-start (place c.loop-start) :loop-end (place c.loop-end)))))

;; c with the markers a drag is previewing, when it is the viewed clip.
(def shown-markers (c)
  (if (and audio-clip.warp-pending (= audio-clip.view-clip c.id))
    (with-markers c audio-clip.warp-pending)
    c))

;; ms with marker m inserted in beat order.
(def insert-marker (ms m)
  (if (or (empty? ms) (< (nth m 1) (nth (first ms) 1)))
    (cons m ms)
    (cons (first ms) (insert-marker (rest ms) m))))

;; ms without its i-th marker.
(def remove-nth (ms i)
  (map |j| (nth ms (if (< j i) j (+ j 1))) (range (- (len ms) 1))))

;; Pin the view to the numbers it shows for c, while c still has its
;; committed markers: a marker edit changes the clip's length in beats, and
;; a whole-clip view would refit to it (Ableton's never moves). A drag
;; pins at its first move, before warp-pending is set.
(def pin-view! (c)
  (when (and (not audio-clip.warp-pending) (= audio-clip.view-clip c.id))
    (let ((start (clip-view-start c))
          (duration (clip-view-duration c)))
      (set! audio-clip.view-start start)
      (set! audio-clip.view-duration duration)
      (record-clip-view-coords! c))))

;; Write markers ms to clip c (source frames on the wire), keeping its
;; start and loop on their beats and the view where it is. A drag pinned
;; the view at its first move (c then carries the preview).
(def write-markers! (c ms)
  (let ((moved (with-markers c ms)))
    (pin-view! c)
    (audio-clip-set! c.track c.id
      :warp-marker-frames (map |m| (list (clip-frames c (nth m 0)) (nth m 1)) ms)
      :start (clip-frames c moved.start)
      :loop (list (clip-frames c moved.loop-start)
                  (if (>= moved.loop-end (- c.duration 0.0001)) 0 (clip-frames c moved.loop-end)))
      :looping c.looping)))

;; A marker at source second `sec` and beat `beat` (where the warp puts
;; that second, so nothing moves). The first marker brings one at 1.1.1
;; (on the anchor) with it, or at the source's end when it is itself at
;; 1.1.1, so a lone marker never re-anchors the clip.
(def add-warp-marker! (c sec beat)
  (let ((ms (or (all-markers c) (list)))
        (gap (marker-gap)))
    (when (and (>= sec 0) (<= sec c.duration)
               (empty? (filter |m| (< (abs (- (nth m 1) beat)) gap) ms)))
      (let ((ms (if (> (len ms) 0)
                  ms
                  (if (< (abs beat) gap)
                    (list (list c.duration (clip-beat c c.duration)))
                    (list (list (clip-origin c) 0))))))
        (write-markers! c (insert-marker ms (list sec beat)))
        (set! audio-clip.warp-selected
          (len (filter |m| (< (nth m 1) beat) ms)))))))

;; Marker i of c's markers moved to `beat` (its audio stays), or with
;; `sec` its audio slid under a fixed beat, kept between its neighbours.
(def move-warp-marker! (c i beat sec)
  (let ((ms (all-markers c))
        (gap (marker-gap)))
    (when (and ms (< i (len ms)))
      (let ((m (nth ms i))
            (prev (when (> i 0) (nth ms (- i 1))))
            (next (when (< (+ i 1) (len ms)) (nth ms (+ i 1))))
            (frame-gap (/ 2 c.sample-rate)))
        (let ((b (if (number? beat)
                   (max (if prev (+ (nth prev 1) gap) -9999) (min (if next (- (nth next 1) gap) 9999) beat))
                   (nth m 1)))
              (s (if (number? sec)
                   (max (if prev (+ (nth prev 0) frame-gap) 0)
                        (min (if next (- (nth next 0) frame-gap) c.duration) sec))
                   (nth m 0))))
          (pin-view! c)
          (set! audio-clip.warp-selected i)
          (set! audio-clip.warp-pending (set-nth ms i (list s b))))))))

(def end-warp-marker-drag! (c)
  (let ((ms audio-clip.warp-pending))
    ;; Write before clearing: a set warp-pending tells write-markers! the
    ;; drag already pinned the view.
    (when ms (write-markers! c ms))
    (set! audio-clip.warp-pending nil)))

(def delete-warp-marker! (c i)
  (let ((ms (all-markers c)))
    (when (and ms (< i (len ms)))
      (set! audio-clip.warp-pending nil)
      (set! audio-clip.warp-selected -1)
      (write-markers! c (remove-nth ms i)))))

;; Source second `sec` in sixteenths from 1.1.1, and back.
(def clip-sixteenths (c sec) (round (* 4 (clip-beat c sec))))

;; Exact sixteenths x fall between two (Ableton reddens the field's
;; sixteenth then): more than 1/1000 of one off the nearest, well past a
;; frame's rounding.
(def off-sixteenth? (x) (> (abs (- x (round x))) 0.001))
(def sixteenths-seconds (c n) (beat-seconds c (/ n 4)))

;; n's floor quotient and remainder by d (a negative n counts down).
(def floor-div (n d) (floor (/ n d)))
(def floor-rem (n d) (- n (* d (floor-div n d))))

;; Sixteenths n as its three segments: a position (bar.beat.sixteenth from
;; 1.1.1, with no bar 0: the bar before 1 is -1) or a length
;; (bars.beats.sixteenths from 0.0.0).
(def bbs-parts (n length?)
  (let ((bar (floor-div n 16))
        (beat (floor-div (floor-rem n 16) 4))
        (six (floor-rem n 4)))
    (if length?
      (list bar beat six)
      (list (if (>= bar 0) (+ bar 1) bar) (+ beat 1) (+ six 1)))))

;; The sixteenths segments bar.beat.six name: bbs-parts' inverse.
(def bbs-total (bar beat six length?)
  (if length?
    (+ (* bar 16) (* beat 4) six)
    (+ (* (if (> bar 0) (- bar 1) bar) 16) (* (- beat 1) 4) (- six 1))))

;; One segment: whole numbers in lo..hi, dragged or typed; (on-set v).
;; red? colours it red.
(def bbs-segment (key value lo hi on-set red?)
  (number-picker :key key :width 2.1 :height 1.05 :font-size 10 :noui true
    :value value :min lo :max hi :decimals 0 :drag :relative :drag-step 1
    :text-color (if red? :red nil)
    :on-change on-set))

;; A transport-time field: sixteenths `n` as three segments, each dragged
;; or typed on its own; (on-change n') gets the new sixteenths. Beats and
;; sixteenths stay in their bar (1-4, a length's 0-3); only the bar is
;; open, and a position's skips 0. off? reddens the sixteenth: the true
;; value is between sixteenths, which n rounds to.
(def bbs-field (key n length? off? on-change)
  (let ((parts (bbs-parts n length?))
        (lo (if length? 0 1)))
    (let ((bar (nth parts 0)) (beat (nth parts 1)) (six (nth parts 2))
          (dot (lambda () (label "." :font-size 10 :color :dim :bg :transparent))))
      (box :key key :width 6.4 :height 1.05 :corner-radius 4
        :background-color '(rgba 0 0 0 0.35)
        (h-stack :width :fill :height :fill :gap 0 :align :center
          (bbs-segment (str key "-bar") bar (if length? 0 -999) 999
            (lambda (v)
              (let ((v (if (and (not length?) (= v 0)) (if (< bar 0) 1 -1) v)))
                (on-change (bbs-total v beat six length?))))
            false)
          (dot)
          (bbs-segment (str key "-beat") beat lo (+ lo 3)
            (lambda (v) (on-change (bbs-total bar v six length?)))
            false)
          (dot)
          (bbs-segment (str key "-sixteenth") six lo (+ lo 3)
            (lambda (v) (on-change (bbs-total bar beat v length?)))
            off?))))))

;; Clip c's position field at source second `sec`: (on-set sec') gets the
;; new source second, kept in lo..hi.
(def clip-position-field (c key sec lo hi on-set)
  (let ((set (lambda (s) (on-set (max lo (min hi s))))))
    (if (has-grid? c)
      (bbs-field key (clip-sixteenths c sec) false (off-sixteenth? (* 4 (clip-beat c sec)))
        (lambda (n) (set (sixteenths-seconds c n))))
      (seconds-field key sec lo hi set))))

;; Where loop [start, end) of clip c ends once its start moves to `sec`:
;; the same beats on when warped (markers can make them other seconds),
;; else the same seconds.
(def moved-loop-end (c sec start end)
  (if (warped? c)
    (beat-seconds c (+ (clip-beat c sec) (- (clip-beat c end) (clip-beat c start))))
    (+ sec (- end start))))

;; Clip c's length field for `len` seconds from source second `from`, at
;; most hi; (on-set len') gets seconds. With a musical grid, it counts the beats
;; the span plays (even when unwarped, at project BPM), and a length set is that
;; many whole sixteenths from `from` itself, so it is never red after, even
;; from a start between sixteenths.
(def clip-length-field (c key from len hi on-set)
  (if (has-grid? c)
    (let ((b0 (clip-beat c from))
          (exact (* 4 (- (clip-beat c (+ from len)) (clip-beat c from)))))
      (bbs-field key (round exact) true (off-sixteenth? exact)
        (lambda (n) (on-set (min hi (- (beat-seconds c (+ b0 (/ (max 1 n) 4))) from))))))
    (seconds-field key len 0.001 hi on-set)))

;; A session panel section's header, Ableton's: its name, and an arrow
;; that points down while open; a click folds or opens it.
(def fold-header (key text folded? on-toggle)
  (box :key key :width :fill :height 1.0
    :background-color '(rgba 1 1 1 0.06)
    :on-click |x y r| (on-toggle)
    (h-stack :width :fill :height :fill :gap 0 :align :center
      (box :width 0.8 :height 0)
      (label text :font-size 10 :color :dim :bg :transparent)
      (box :flex 1 :height 0)
      (label (if folded? "▶" "▼") :font-size 8 :color :dim :bg :transparent)
      (box :width 0.8 :height 0))))

;; A session panel section's fields, inset from the panel's sides (the
;; headers and the scroll run edge to edge).
(def section-body (child)
  (h-stack :width :fill :gap 0
    (box :width 0.8 :height 0)
    child
    (box :width 0.8 :height 0)))

;; The Clip section, Ableton's: Start, then End (unlooped) or the loop's
;; Position and Length. Moving the loop's Position keeps its length.
(def session-clip-section (c)
  (let ((loop-start c.loop-start)
        (loop-end c.loop-end)
        (loop-len (- c.loop-end c.loop-start))
        (field-col (lambda (key text field)
                     (v-stack :gap 0.1 (section-label key text) field))))
    (v-stack :key "audio-clip-clip" :width :fill :gap 0.3
      (fold-header "audio-clip-clip-label" "Clip" audio-clip.clip-folded
        (lambda () (set! audio-clip.clip-folded (not audio-clip.clip-folded))))
      (unless audio-clip.clip-folded
       (section-body
        (v-stack :width :fill :gap 0.3
          (h-stack :width :fill :gap 0.4
            (field-col "audio-clip-start-label" "Start"
              (clip-position-field c "audio-clip-start" c.start 0 (max 0 (- c.duration 0.001))
                (lambda (sec) (set-clip-start! c sec))))
            (unless c.looping
              (field-col "audio-clip-end-label" "End"
                (clip-position-field c "audio-clip-end" loop-end (+ c.start 0.001) c.duration
                  ;; The loop bar keeps its start unless the new end passes it.
                  (lambda (sec) (set-clip-window! c (if (< loop-start sec) loop-start c.start) sec))))))
          (button "↺  Loop" :key "audio-clip-loop" :width session-column :height 1.05 :font-size 10
            :active c.looping
            :active-background-color '(rgba 0.95 0.62 0.25 1)
            :active-color :black
            :on-click (lambda (e) (set-clip-looping! c (not c.looping))))
          (when c.looping
            (h-stack :width :fill :gap 0.4
              (field-col "audio-clip-loop-start-label" "Position"
                (clip-position-field c "audio-clip-loop-start" loop-start
                  0 (max 0 (- c.duration loop-len))
                  (lambda (sec) (set-clip-window! c sec (min c.duration (moved-loop-end c sec loop-start loop-end))))))
              (field-col "audio-clip-loop-length-label" "Length"
                (clip-length-field c "audio-clip-loop-length" loop-start loop-len (- c.duration loop-start)
                  (lambda (len) (set-clip-window! c loop-start (+ loop-start len)))))))))))))

;; Warp: the toggle, then the mode, the clip's sample BPM with ÷2 / ×2.
;; Warp off plays the source at its own rate, so only the toggle shows.
(def session-warp-section (c)
  (v-stack :key "audio-clip-warp-section" :width :fill :gap 0.3
    (fold-header "audio-clip-warp-label" "Warp" audio-clip.warp-folded
      (lambda () (set! audio-clip.warp-folded (not audio-clip.warp-folded))))
    (unless audio-clip.warp-folded
     (section-body
      (v-stack :width :fill :gap 0.3
        (button "Warp" :key "audio-clip-warp" :width session-column :height 1.05 :font-size 10
          :active c.warp
          :active-background-color '(rgba 0.95 0.62 0.25 1)
          :active-color :black
          :on-click (lambda (e) (set-clip-warp! c (if c.warp "off" c.warp-mode))))
        (when c.warp
         (v-stack :key "audio-clip-warp-controls" :width :fill :gap 0.3
           (warp-dropdown "audio-clip-warp-mode" "Mode" session-column
             (warp-mode-label c.warp-mode) warp-mode-options
             (lambda (l) (set-clip-warp! c (warp-mode-for-label l))))
           (v-stack :gap 0.1
             (section-label "audio-clip-warp-bpm-label" "BPM")
             (h-stack :width :fill :gap 0.3
               (number-picker :key "audio-clip-warp-bpm"
                 :width 6.8 :height 1.05 :font-size 10
                 :value c.sample-bpm :min 20 :max 400 :decimals 2
                 :on-change (lambda (v) (set-clip-bpm! c v)))
               (button "÷2" :key "audio-clip-warp-half" :width 3.0 :height 1.05 :font-size 10
                 :on-click (lambda (e) (set-clip-bpm! c (* c.sample-bpm 0.5))))
               (button "×2" :key "audio-clip-warp-double" :width 3.0 :height 1.05 :font-size 10
                 :on-click (lambda (e) (set-clip-bpm! c (* c.sample-bpm 2.0))))))
           ;; Beats mode's grain (1/32 … 1 bar, transients), segment fill and
           ;; transient decay, as an arrangement region's.
           (when (and (= c.warp-mode "beats") (number? c.warp-preserve))
             (v-stack :width :fill :gap 0.3
               (warp-dropdown "audio-clip-warp-preserve" "Preserve" session-column
                 (warp-preserve-label c.warp-preserve) warp-preserve-options
                 (lambda (l) (audio-clip-set! c.track c.id :preserve (warp-preserve-for-label l))))
               (h-stack :width :fill :gap 0.3
                 (warp-dropdown "audio-clip-warp-fill" "Loop Mode" 8.6
                   (warp-fill-label (if (number? c.warp-fill) c.warp-fill 0)) warp-fill-options
                   (lambda (l) (audio-clip-set! c.track c.id :fill (warp-fill-for-label l))))
                 (v-stack :gap 0.1
                   (section-label "audio-clip-warp-decay-label" "Decay")
                   (number-picker :key "audio-clip-warp-decay"
                     :width 4.5 :height 1.05 :font-size 10
                     :value (* (if (number? c.warp-decay) c.warp-decay 0) 100.0) :min 0 :max 100 :decimals 0 :unit "%"
                     :on-change (lambda (v) (audio-clip-set! c.track c.id :decay (/ v 100.0)))))))))))))))

;; ── Session clip sculpting: Edits drawer, reserved toolbar, context menu ──

(def active-session-range (c)
  (when (and c audio-clip.range (= audio-clip.view-clip c.id))
    audio-clip.range))

(def snap-mode-options '("Grid" "Transients" "Free"))

(def snap-mode-label (mode)
  (match mode
    "transients" "Transients"
    "free" "Free"
    _ "Grid"))

(def snap-mode-for-label (label)
  (match label
    "Transients" "transients"
    "Free" "free"
    _ "grid"))

(def next-edge-mode (mode)
  (match mode
    "micro-fade" "zero-cross"
    "zero-cross" "hard-cut"
    _ "micro-fade"))

(def edge-mode-label (mode)
  (match mode
    "zero-cross" "Zero-Cross"
    "hard-cut" "Hard Cut"
    _ "Micro-Fade"))

(def clip-edit-highlight (c)
  (when (and c (>= audio-clip.edit-hover-id 0) (list? c.edits))
    (let ((hit (first (filter |e| (= (get e :id) audio-clip.edit-hover-id) c.edits))))
      (when (and hit (> (get hit :end) (get hit :start)))
        (dict :start (get hit :start) :end (get hit :end))))))

(def session-edit-row (c e)
  (let ((eid (get e :id))
      (kind (get e :kind))
      (bypassed (= (get e :bypassed) true))
      (expanded (= audio-clip.edit-expanded-id eid)))
    (v-stack :key (str "audio-clip-edit-row-" eid) :width :fill :gap 0.2
      (box :width :fill :height 1.15 :corner-radius 3
        :background-color (if expanded '(rgba 0.25 0.65 0.90 0.22) '(rgba 1 1 1 0.05))
        :on-hover (lambda (entering)
          (set! audio-clip.edit-hover-id (if entering eid -1)))
        (h-stack :width :fill :height :fill :gap 0.25 :align :center
          (button (if bypassed "○" "●")
            :key (str "audio-clip-edit-bypass-" eid)
            :width 1.4 :height 0.7 :font-size 9
            :color (if bypassed :dim '(rgba 0.95 0.68 0.25 1))
            :on-click (lambda (ev)
              (host-command "audio-clip-edit-bypass"
                (dict :track c.track :id c.id :edit-id eid))))
          (box :width 0 :flex 1 :height :fill
            :on-click (lambda (ev)
              (cond
                ((or (= kind "paste-mix") (= kind "paste-overwrite"))
                  (set! audio-clip.edit-hover-id -1)
                  (host-command "audio-clip-stamp-begin"
                    (dict :track c.track :id c.id :at (or (get e :start) 0.0) :edit-id eid)))
                ((= kind "warp")
                  (set! audio-clip.edit-expanded-id (if expanded -1 eid)))
                (else nil)))
            (label (get e :label) :truncate true :width :fill :height :fill :v-align :center
              :font-size 9.5 :bg :transparent
              :color (if bypassed :dim :fg)))
          (button "×"
            :key (str "audio-clip-edit-del-" eid)
            :width 1.4 :height 1.0 :font-size 9.5
            :on-click (lambda (ev)
              (when (= audio-clip.edit-expanded-id eid)
                (set! audio-clip.edit-expanded-id -1))
              (host-command "audio-clip-edit-delete"
                (dict :track c.track :id c.id :edit-id eid))))
          (box :width 1)
          ))
      ;; Inline historical Warp parameter editor: tweaking Decay/Preserve/Mode/BPM
      ;; re-evaluates all subsequent edits on top automatically.
      (when (and expanded (= kind "warp"))
        (box :key (str "audio-clip-edit-warp-box-" eid) :width :fill :padding 0.3 :corner-radius 3
          :background-color '(rgba 0 0 0 0.25)
          (v-stack :width :fill :gap 0.25
            (warp-dropdown (str "audio-clip-edit-warp-mode-" eid) "Mode" 12.2
              (warp-mode-label (get e :warp-mode)) warp-mode-options
              (lambda (l)
                (host-command "audio-clip-edit-update-warp"
                  (dict :track c.track :id c.id :edit-id eid :warp (warp-mode-for-label l)))))
            (when (= (get e :warp-mode) "beats")
              (h-stack :width :fill :gap 0.3 :align :center
                (label "Decay" :font-size 9 :color :dim :bg :transparent)
                (number-picker :key (str "audio-clip-edit-warp-decay-" eid)
                  :width 4.8 :height 1.0 :font-size 9.5
                  :value (* (or (get e :warp-decay) 0.0) 100.0) :min 0 :max 100 :decimals 0 :unit "%"
                  :on-change (lambda (v)
                    (host-command "audio-clip-edit-update-warp"
                      (dict :track c.track :id c.id :edit-id eid :decay (/ v 100.0)))))))))))))

;; Collapsible Edits drawer (collapsed by default: fast tape on top,
;; non-destructive stack underneath).
(def session-edits-section (c)
  (let ((edits (if (list? c.edits) c.edits (list)))
        (n (if (number? c.edit-count) (round c.edit-count) 0)))
    (v-stack :key "audio-clip-edits-section" :width :fill :gap 0.3
      (fold-header "audio-clip-edits-label"
        (if (> n 0) (str "Edits (" n ")") "Edits")
        audio-clip.edits-folded
        (lambda () (set! audio-clip.edits-folded (not audio-clip.edits-folded))))
      (unless audio-clip.edits-folded
        (section-body
          (v-stack :width :fill :gap 0.25
            (if (empty? edits)
              (label "No edits yet" :key "audio-clip-edits-empty" :font-size 9.5 :color :dim :bg :transparent)
              (v-stack :width :fill :gap 0.2
                (each edits |e| (session-edit-row c e))))
            (when (> n 0)
              (h-stack :width :fill :gap 0.3
                (button "Undo" :key "audio-clip-edits-undo" :width 3.9 :height 1.0 :font-size 9.0
                  :on-click (lambda (ev) (host-command "audio-clip-undo" (dict))))
                (button "Resample → Next" :key "audio-clip-edits-bake" :width 9.2 :height 1.0 :font-size 8.5
                  :on-click (lambda (ev)
                    (host-command "audio-clip-bake" (dict :track c.track :id c.id :with-fx true))))))))))))

(def session-audio-section (c)
  (section-body
   (v-stack :key "audio-clip-audio" :width session-column :gap 0.3
    (section-label "audio-clip-audio-label" "Audio")
    (h-stack :width :fill :gap 0.4
      (knob-number :key "audio-clip-gain" :label "Gain" :unit "dB" :decimals 1
        :min -36 :max 12 :origin 0 :value c.gain
        :font-size 9.5 :label-font-size 9.0 :text-color :dim :label-color :dim
        :width 6.1 :height 3.25 :knob-size 2.85
        :on-change (lambda (v) (audio-clip-set! c.track c.id :gain-db v)))
      (knob-number :key "audio-clip-pitch" :label "Transp" :unit "st" :decimals 0
        :min -24 :max 24 :step 1 :origin 0 :value c.transpose
        :font-size 9.5 :label-font-size 9.0 :text-color :dim :label-color :dim
        :width 6.1 :height 3.25 :knob-size 2.85
        :on-change (lambda (v) (audio-clip-set! c.track c.id :transpose (round v))))))))

(def stamp-section-header (key text)
  (box :key key :width :fill :height 0.85
    :background-color '(rgba 1 1 1 0.06)
    (h-stack :width :fill :height :fill :gap 0 :align :center
      (box :width 0.8 :height 0)
      (label text :font-size 9.5 :color :dim :bg :transparent))))

;; Conditional left-panel inspector shown while a Wet-Stamp Paste-Mix or Edit
;; Selection is active, keeping all slice parameters tidy in the 16-col sidebar
;; instead of overflowing the waveform toolbar.
(def session-stamp-panel (c st)
  (let ((is-lift (= (get st :is-lift) true))
        (st-warp (or (get st :warp-mode) "off"))
        (st-bpm (or (get st :slice-bpm) (grid-bpm c) 120.0))
        (full-dur (max 0.02 (or (get st :full-dur-sec) 1.0)))
        (in-s (max 0.0 (or (get st :in-sec) 0.0)))
        (len-s (max 0.01 (or (get st :length-sec) 0.25)))
        (field-col (lambda (key text field)
                     (v-stack :gap 0.06 (section-label key text) field))))
    (box :key "audio-clip-panel" :width session-panel-width :height :fill
      :background-color :mixer-strip-bg
      (v-stack :key "audio-clip-stamp-panel" :width :fill :height :fill :gap 0
        ;; Aligns flush with the 1.55-row waveform toolbar.
        (box :key "audio-clip-stamp-header" :width :fill :height 1.55
          :background-color '(rgba 0.10 0.30 0.36 0.65)
          (h-stack :width :fill :height :fill :gap 0 :align :center
            (box :width 0.8 :height 0)
            (label (if is-lift "EDIT SELECTION" "PASTE MIX")
              :key "audio-clip-stamp-mode-label" :font-size 9.5
              :color '(rgba 0.35 0.92 1.0 1) :bg :transparent)))
        (scroll :key "audio-clip-stamp-scroll" :width :fill :flex 1 :edge-fade false :scrollbar :auto
          (v-stack :width :fill :gap 0.28
            (v-stack :width :fill :gap 0
              (box :width :fill :height 0.16)
              (section-body
                (label (or (get st :label) "Slice")
                  :key "audio-clip-stamp-label" :truncate true :width 14
                  :font-size 10 :color :fg :bg :transparent)))
            (v-stack :width :fill :gap 0.2
              (stamp-section-header "audio-clip-stamp-slice-header" "Slice")
              (section-body
                (v-stack :width :fill :gap 0.2
                  (h-stack :width :fill :gap 0.4
                    (field-col "audio-clip-stamp-gain-label" "Gain"
                      (number-picker :key "audio-clip-stamp-gain" :width 7.2 :height 1.05 :font-size 9.5
                        :value (or (get st :gain-db) 0.0) :min -36 :max 12 :decimals 1 :unit " dB"
                        :on-change (lambda (v) (host-command "audio-clip-stamp-update" (dict :gain-db v)))))
                    (field-col "audio-clip-stamp-pan-label" "Pan"
                      (number-picker :key "audio-clip-stamp-pan" :width 5.8 :height 1.05 :font-size 9.5
                        :value (or (get st :pan) 0.0) :min -1 :max 1 :decimals 0
                        :value-scale 100 :value-labels '((0 "C")) :unit "%"
                        :on-change (lambda (v) (host-command "audio-clip-stamp-update" (dict :pan v))))))
                  (h-stack :width :fill :gap 0.4
                    (field-col "audio-clip-stamp-pitch-label" "Pitch"
                      (number-picker :key "audio-clip-stamp-pitch" :width 6.5 :height 1.05 :font-size 9.5
                        :value (or (get st :transpose) 0.0) :min -24 :max 24 :decimals 0 :unit " st"
                        :on-change (lambda (v) (host-command "audio-clip-stamp-update" (dict :transpose (round v))))))
                    (field-col "audio-clip-stamp-fade-label" "Fade"
                      (number-picker :key "audio-clip-stamp-fade" :width 6.5 :height 1.05 :font-size 9.5
                        :value (or (get st :fade-ms) 3.0) :min 0 :max 50 :decimals 0 :unit " ms"
                        :on-change (lambda (v) (host-command "audio-clip-stamp-update" (dict :fade-ms v))))))
                  (h-stack :width :fill :gap 0.4
                    (field-col "audio-clip-stamp-in-label" "In"
                      (number-picker :key "audio-clip-stamp-in" :width 6.5 :height 1.05 :font-size 9.5
                        :value in-s :min 0 :max (max 0 (- full-dur len-s)) :decimals 2 :unit " s"
                        :drag :relative :drag-step 0.2
                        :on-change (lambda (v) (host-command "audio-clip-stamp-update" (dict :in-sec v)))))
                    (field-col "audio-clip-stamp-len-label" "Length"
                      (number-picker :key "audio-clip-stamp-len" :width 6.5 :height 1.05 :font-size 9.5
                        :value len-s :min 0.01 :max (max 0.01 (- full-dur in-s)) :decimals 2 :unit " s"
                        :drag :relative :drag-step 0.1
                        :on-change (lambda (v) (host-command "audio-clip-stamp-update" (dict :length-sec v)))))))))
            (v-stack :width :fill :gap 0.2
              (stamp-section-header "audio-clip-stamp-warp-header" "Warp")
              (section-body
                (v-stack :width :fill :gap 0.2
                  (warp-dropdown "audio-clip-stamp-warp" "Mode" session-column
                    (slice-warp-label st-warp) slice-warp-options
                    (lambda (l)
                      (host-command "audio-clip-stamp-update" (dict :warp-mode (slice-warp-for-label l)))))
                  (when (not (= st-warp "off"))
                    (v-stack :key "audio-clip-stamp-bpm-group" :width :fill :gap 0.06
                      (section-label "audio-clip-stamp-bpm-label" "BPM")
                      (h-stack :width :fill :gap 0.3
                        (number-picker :key "audio-clip-stamp-bpm"
                          :width 6.8 :height 1.05 :font-size 9.5
                          :value st-bpm :min 20 :max 400 :decimals 1
                          :on-change (lambda (v) (host-command "audio-clip-stamp-update" (dict :slice-bpm v))))
                        (button "÷2" :key "audio-clip-stamp-bpm-half" :width 3.0 :height 1.05 :font-size 9.5
                          :on-click (lambda (ev)
                            (host-command "audio-clip-stamp-update" (dict :slice-bpm (max 20 (* st-bpm 0.5))))))
                        (button "×2" :key "audio-clip-stamp-bpm-double" :width 3.0 :height 1.05 :font-size 9.5
                          :on-click (lambda (ev)
                            (host-command "audio-clip-stamp-update" (dict :slice-bpm (min 400 (* st-bpm 2.0))))))))))))
            (box :width :fill :height 0.25)))))))

(def session-clip-panel (c)
  (let ((st c.stamp))
    (if st
      (session-stamp-panel c st)
      (box :key "audio-clip-panel" :width session-panel-width :height :fill
        :background-color :fx-panel-bg
        (v-stack :width :fill :height :fill :gap 0.15
          (v-stack :width :fill :gap 0
            (box :width :fill :height 0.16)
            (section-body
              (box :key "audio-clip-name-drag" :width 14 :bg :transparent
                :drag-type "audio-clip" :drag-modifier :none
                :drag-payload (dict :track c.track :id c.id :label (clip-label c))
                (label (clip-label c) :truncate true
                  :width 14
                  :key "audio-clip-name" :font-size 11 :bg :transparent))))
          (scroll :key "audio-clip-panel-scroll" :width :fill :flex 1 :edge-fade false :scrollbar :auto
            (v-stack :width :fill :gap 0.5
              (session-clip-section c)
              (session-warp-section c)
              (session-edits-section c)
              (session-audio-section c))))))))

(def dropped-sample-label (payload path)
  (let ((lbl (or (get payload :label) (get payload :name))))
    (if (and (string? lbl) (> (len lbl) 0))
      lbl
      (let ((parts (string-split path "/")))
        (first (string-split (nth parts (- (len parts) 1)) "."))))))

;; Drop a browser sample directly onto the Clip View waveform -> enter live
;; Wet-Stamp Paste-Mix at the horizontal drop coordinate!
(def drop-sample-on-waveform (c event)
  (let ((payload (get event :payload)))
    (let ((path (when (map? payload) (get payload :path))))
      (if (not (string? path))
        (status "Drop a sample file, not a folder")
        (let ((u (max 0 (min 1 (or (get event :u) 0.25))))
              (vs (clip-view-start c))
              (vd (clip-view-duration c)))
          (let ((axis-sec (+ vs (* u vd))))
            (let ((at-sec (if (clip-markers c)
                            (beat-seconds c (/ (* (- axis-sec (clip-origin c)) c.sample-bpm) 60))
                            axis-sec)))
              (set! audio-clip.range nil)
              (host-command "audio-clip-stamp-drop-sample"
                (dict :track c.track :id c.id
                      :path path
                      :name (dropped-sample-label payload path)
                      :at (max 0 at-sec))))))))))

(def lift-session-range! (c range)
  (when (and c range)
    (let ((s (get range :start)) (e (get range :end)))
      (set! audio-clip.range nil)
      (host-command "audio-clip-lift-range"
        (dict :track c.track :id c.id :start s :end e :edge audio-clip.edge-mode)))))

(def slice-warp-options '("Off" "Beats" "Complex" "Repitch"))

(def slice-warp-label (mode)
  (match mode
    "beats" "Beats"
    "complex" "Complex"
    "repitch" "Repitch"
    _ "Off"))

(def slice-warp-for-label (label)
  (match label
    "Beats" "beats"
    "Complex" "complex"
    "Repitch" "repitch"
    _ "off"))

(def session-snap-control ()
  (h-stack :gap 0.3 :align :center
    (label "Snap" :font-size 9.5 :color :dim :bg :transparent)
    (dropdown :key "audio-clip-snap-mode" :width 9.3 :height 0.9 :font-size 9.5
      :value (snap-mode-label audio-clip.snap-mode)
      :options snap-mode-options
      :badge-color :transparent
      :on-change (lambda (l) (set! audio-clip.snap-mode (snap-mode-for-label l))))))

;; Always-reserved 1-row toolbar above the waveform (zero layout shift):
;; quiet by default (contextual range actions on the left when a range is
;; selected, Snap dropdown on the right). While a slice edit / Paste Mix is
;; active, all numeric parameters live in the left side panel and this toolbar
;; stays compact: Commit / Cancel, icon-based quick toggles, truncated slice
;; label, and Snap on the right.
(def session-waveform-toolbar (c)
  (let ((st c.stamp)
        (range (active-session-range c)))
    (box :key "audio-clip-toolbar" :width :fill :height 1.1
      :background-color (if st '(rgba 0.10 0.30 0.36 0.65) '(rgba 1 1 1 0.03))
      (if st
        (let ((rev? (= (get st :reversed) true)))
          (h-stack :key "audio-clip-stamp-bar" :width :fill :height :fill :gap 0.35 :align :center
            (box :width 0.3 :height 0)
            (button "Commit" :icon :check :key "audio-clip-stamp-commit" :width 8.8 :height 1.05 :font-size 9.5
              :active true
              :active-background-color '(rgba 0.22 0.82 0.95 1)
              :active-color :black
              :on-click (lambda (ev) (host-command "audio-clip-stamp-commit" (dict))))
            (button "Cancel" :key "audio-clip-stamp-cancel" :width 5.4 :height 1.05 :font-size 9.5
              :on-click (lambda (ev) (host-command "audio-clip-stamp-cancel" (dict))))
            (box :width 0.35 :height 0)
            (button "" :icon :reverse :key "audio-clip-stamp-rev" :width 2.4 :height 1.05
              :active rev?
              :active-background-color '(rgba 0.20 0.78 0.92 1)
              :active-color :black
              :on-click (lambda (ev)
                (host-command "audio-clip-stamp-update" (dict :reversed (not rev?)))))
            (button "" :icon :duplicate :key "audio-clip-stamp-copy" :width 2.4 :height 1.05
              :on-click (lambda (ev)
                (host-command "audio-clip-stamp-copy" (dict))))
            (box :width 0.35 :height 0)
            (button "To Track" :icon :export :key "audio-clip-stamp-to-track" :width 9.4 :height 1.05 :font-size 9.5
              :on-click (lambda (ev)
                (host-command "audio-clip-stamp-to-track" (dict))))
            (box :flex 1 :height 0)
            (session-snap-control)
            (box :width 0.3 :height 0)))
        (h-stack :key "audio-clip-default-bar" :width :fill :height :fill :gap 0.45 :align :center
          (box :width 0.3 :height 0)
          (when range
            (h-stack :key "audio-clip-range-actions" :gap 0.35 :align :center
              (button "Edit Selection" :key "audio-clip-range-lift" :width 9.8 :height 1.05 :font-size 9.5
                :active true
                :active-background-color '(rgba 0.20 0.78 0.92 0.85)
                :active-color :black
                :on-click (lambda (ev) (lift-session-range! c range)))
              (button "" :icon :reverse :key "audio-clip-range-rev" :width 2.4 :height 1.05
                :on-click (lambda (ev)
                  (host-command "audio-clip-reverse-range"
                    (dict :track c.track :id c.id
                          :start (get range :start) :end (get range :end)
                          :edge audio-clip.edge-mode))))
              (button "" :icon :silence :key "audio-clip-range-silence" :width 2.4 :height 1.05
                :on-click (lambda (ev)
                  (host-command "audio-clip-silence-range"
                    (dict :track c.track :id c.id
                          :start (get range :start) :end (get range :end)
                          :edge audio-clip.edge-mode))))
              (button "" :icon :duplicate :key "audio-clip-range-dup" :width 2.4 :height 1.05
                :on-click (lambda (ev) (duplicate-session-clip! c range)))))
          (box :flex 1 :height 0)
          (session-snap-control)
          (box :width 0.3 :height 0))))))

;; Right-click context menu on the session clip waveform body.
(def session-waveform-context-menu (c)
  (subtree :key "audio-clip-waveform-menu"
    (context-menu :is-open audio-clip.menu-open
      :anchor audio-clip.menu-at
      :width 19
      :on-close (lambda () (set! audio-clip.menu-open false))
      (if (or (not audio-clip.menu-open) (= c nil))
        (list)
        (let ((range (active-session-range c))
              (has-cb (= c.has-slice-clipboard true))
              (close-then (lambda (f)
                            (lambda (ev)
                              (set! audio-clip.menu-open false)
                              (f)))))
          (let ((paste-at (if range (get range :start) audio-clip.menu-time)))
            (if range
              (let ((s (get range :start)) (e (get range :end)))
                (list
                  (menu-item "Edit Selection…" :key "ac-menu-lift"
                    :on-select (close-then (lambda () (lift-session-range! c range))))
                  (menu-item "Duplicate Selection" :key "ac-menu-duplicate"
                    :on-select (close-then (lambda () (duplicate-session-clip! c range))))
                  (menu-separator :key "ac-menu-sep-0")
                  (menu-item "Reverse" :key "ac-menu-reverse"
                    :on-select (close-then (lambda ()
                      (host-command "audio-clip-reverse-range"
                        (dict :track c.track :id c.id :start s :end e :edge audio-clip.edge-mode)))))
                  (menu-item "Fade In" :key "ac-menu-fade-in"
                    :on-select (close-then (lambda ()
                      (host-command "audio-clip-fade-range"
                        (dict :track c.track :id c.id :start s :end e :direction "in")))))
                  (menu-item "Fade Out" :key "ac-menu-fade-out"
                    :on-select (close-then (lambda ()
                      (host-command "audio-clip-fade-range"
                        (dict :track c.track :id c.id :start s :end e :direction "out")))))
                  (menu-item "Normalize" :key "ac-menu-normalize"
                    :on-select (close-then (lambda ()
                      (host-command "audio-clip-normalize-range"
                        (dict :track c.track :id c.id :start s :end e)))))
                  (menu-item "Silence" :key "ac-menu-silence"
                    :on-select (close-then (lambda ()
                      (host-command "audio-clip-silence-range"
                        (dict :track c.track :id c.id :start s :end e :edge audio-clip.edge-mode)))))
                  (menu-separator :key "ac-menu-sep-1")
                  (menu-item "Copy Slice" :key "ac-menu-copy-slice"
                    :on-select (close-then (lambda ()
                      (host-command "audio-clip-copy-slice"
                        (dict :track c.track :id c.id :start s :end e)))))
                  (menu-item "Paste Mix" :key "ac-menu-paste-mix"
                    :disabled (not has-cb)
                    :on-select (close-then (lambda ()
                      (set! audio-clip.range nil)
                      (host-command "audio-clip-stamp-begin"
                        (dict :track c.track :id c.id :at paste-at :overwrite false)))))
                  (menu-item "Paste Overwrite" :key "ac-menu-paste-over"
                    :disabled (not has-cb)
                    :on-select (close-then (lambda ()
                      (host-command "audio-clip-paste-overwrite"
                        (dict :track c.track :id c.id :at paste-at)))))
                  (menu-separator :key "ac-menu-sep-2")
                  (menu-item "Extract to Next Slot" :key "ac-menu-extract"
                    :on-select (close-then (lambda ()
                      (host-command "audio-clip-extract-selection"
                        (dict :track c.track :id c.id :start s :end e)))))
                  (menu-item (str "Edge: " (edge-mode-label audio-clip.edge-mode)) :key "ac-menu-edge"
                    :on-select (close-then (lambda ()
                      (set! audio-clip.edge-mode (next-edge-mode audio-clip.edge-mode)))))))
              (list
                (menu-item "Paste Mix Here" :key "ac-menu-paste-mix-cursor"
                  :disabled (not has-cb)
                  :on-select (close-then (lambda ()
                    (host-command "audio-clip-stamp-begin"
                      (dict :track c.track :id c.id :at paste-at :overwrite false)))))
                (menu-item "Paste Overwrite Here" :key "ac-menu-paste-over-cursor"
                  :disabled (not has-cb)
                  :on-select (close-then (lambda ()
                    (host-command "audio-clip-paste-overwrite"
                      (dict :track c.track :id c.id :at paste-at)))))
                (menu-separator :key "ac-menu-sep-cursor")
                (menu-item "Duplicate Loop (×2)" :key "ac-menu-double-loop"
                  :on-select (close-then (lambda () (duplicate-session-clip! c nil))))
                (menu-item "Resample to Next Slot" :key "ac-menu-bake-fx"
                  :on-select (close-then (lambda ()
                    (host-command "audio-clip-bake"
                      (dict :track c.track :id c.id :with-fx true)))))
                (menu-item "Resample Dry to Next Slot" :key "ac-menu-bake-dry"
                  :on-select (close-then (lambda ()
                    (host-command "audio-clip-bake"
                      (dict :track c.track :id c.id :with-fx false)))))))))))))

;; The clip's whole source: the loop brace as the marker bar, the start (and,
;; not looping, the end) as flags in the row under it, and the playhead
;; bound live to the track's session position while this clip plays.
(def session-waveform-view (t)
  (subtree :key "audio-clip-session-waveform"
    ;; The view keeps the committed markers' axis, so a drag's preview never
    ;; rezooms it under the pointer.
    (let ((committed (session-clip t))
        (c (shown-markers (session-clip t))))
      (v-stack :flex 1 :width 0 :height :fill :gap 0
        (session-waveform-toolbar committed)
        (box :key "audio-clip-waveform-drop"
          :flex 1 :shrink 1 :width :fill :height :fill :padding 0.2
          :drop-types (list "sample")
          :drop-hover-background-color '(rgba 0.16 0.78 0.92 0.10)
          :drop-hover-border-color '(rgba 0.30 0.88 1.0 0.85)
          :on-drop (lambda (event) (drop-sample-on-waveform committed event))
          (waveform
            :key "audio-clip-waveform"
            :width :fill
            :height :fill
            :header-height 0.9
            :ruler-font-size 9
            :grid-major-color :sampler-grid
            :grid-minor-color :sampler-grid
            :focusable true
            :marker-selection true
            :marker-style :bar
            ;; Ableton's four ruler rows: numbers (beat-shaded, like the
            ;; body), the loop bar, the start/end flags, then the warp marker
            ;; and onset strip in its own shade.
            :marker-color (if c.looping :clip-loop-bar :clip-loop-bar-off)
            :active-marker-color (if c.looping :clip-loop-bar :clip-loop-bar-off)
            :beat-shade :clip-beat-shade
            :strip-bg :clip-marker-strip-bg
            :strip-border :clip-marker-strip-border
            :flag-row true
            :flag-color (if c.looping :clip-flag :clip-flag-unlooped)
            ;; (number? …): a drag to 0 s is still a drag (0 is falsy).
            :start-flag (if (number? audio-clip.start-pending) audio-clip.start-pending c.start)
            ;; A clip that does not loop ends at the brace's end.
            :end-flag (when (not c.looping) (window-end c))
            :bg :buffer-bg
            :waveform-color :fg
            :inactive-waveform-color '(rgba 0.32 0.32 0.32 1)
            :buffer (dict :registry-key c.sample)
            :stereo-lanes true
            :gain (pow 10 (/ c.gain 20))
            :view-start (clip-view-start committed)
            :view-duration (clip-view-duration committed)
            ;; The click/paste cursor stays visible while playing so you always
            ;; see where Cmd+Shift+V / Paste Mix will land.
            :cursor-time (when (= audio-clip.view-clip c.id) audio-clip.cursor)
            :playhead-time #'t.shown-session-position
            :playhead-slice false
            :selection-start (window-start c)
            :selection-end (window-end c)
            :range-start (when (and audio-clip.range (= audio-clip.view-clip c.id)) (get audio-clip.range :start))
            :range-end (when (and audio-clip.range (= audio-clip.view-clip c.id)) (get audio-clip.range :end))
            :stamp-overlay committed.stamp
            :edit-highlight (clip-edit-highlight committed)
            ;; The source's onsets as ticks in the strip under the loop
            ;; bar (always reserved, so the body never moves when they land).
            :transients (or c.onsets (list))
            :grid-subdivide (if (has-grid? c) 4 1)
            :snap-to-grid (and (has-grid? c) (= audio-clip.snap-mode "grid"))
            :snap-mode (if (has-grid? c) audio-clip.snap-mode (if (= audio-clip.snap-mode "transients") "transients" "free"))
            ;; Musical bar/beat ruler stays available even with Warp off (using
            ;; project BPM) so unwarped clips keep full in-time grid & snapping
            ;; without stretching audio; warped clips count their own sample BPM.
            :time-ruler (if (has-grid? c)
              (dict :mode :tempo :bpm (grid-bpm c) :origin (grid-origin c))
              (dict :mode :seconds))
            ;; Warped, the strip edits warp markers; two or more stretch the
            ;; audio onto the even beat grid.
            :warp-markers (all-markers c)
            :selected-warp-marker (if (= audio-clip.view-clip c.id) audio-clip.warp-selected -1)
            :on-focus-key focus-key
            :on-action |event| (waveform-action c event)))))))

(def clip-placeholder (key text)
  (box :key key :width :fill :height :fill :h-align :center :v-align :center
    (label text :key (str key "-label") :font-size 11 :color :dim :bg :transparent)))

;; Track t's Clip View: its shown session clip once its source has decoded.
(def session-editor (t)
  (let ((c (session-clip t)))
    (cond
      ((= c nil)
       (clip-placeholder "audio-clip-empty" "No clip selected"))
      ((not c.loaded)
       (clip-placeholder "audio-clip-loading"
         (if c.loading (str "Loading " (clip-label c) "...") (str (clip-label c) " (offline)"))))
      (else
       (h-stack :key "audio-clip-editor" :width :fill :height :fill :gap 0
         (session-clip-panel c)
         (session-waveform-view t)
         (session-waveform-context-menu c))))))

;; ── Keys ───────────────────────────────────────────────────────────────────
;; The arrangement region's copy / paste / duplicate, shared with the
;; arrangement lanes. Each returns whether it handled the key.

(def audio-track? (t)
  (and (not (= t nil)) (= t.instrument-type "audio")))

(def song-region-copy ()
  (if (= song.region nil) false (do (seq-song-region-copy) true)))

;; Cmd+C in the clip editor: when a Wet Stamp is active, copies that live
;; edited stamp (including its pitch, reverse, gain, fade, and In/Len trim)
;; to the Slice Clipboard; for a session clip with an active range, copies
;; that audio slice; for an arrangement region, copies that stretch of the
;; source; otherwise falls back to region copy.
(def range-copy ()
  (let ((range audio-clip.range)
        (c (session-clip piano-roll.track)))
    (cond
      ((and c c.stamp (< audio-clip.region 0))
       (do
         (host-command "audio-clip-stamp-copy" (dict))
         true))
      ((and range (>= audio-clip.region 0))
       (do
         (host-command "song-region-copy"
           (dict :audio-region audio-clip.region
                 :source-start (get range :start) :source-end (get range :end)))
         true))
      ((and c range (= audio-clip.view-clip c.id))
       (do
         (host-command "audio-clip-copy-slice"
           (dict :track c.track :id c.id
                 :start (get range :start) :end (get range :end)))
         true))
      (else (song-region-copy)))))

(def set-paste-cursor! (clip-id sec)
  (set! audio-clip.range nil)
  (set! audio-clip.view-clip clip-id)
  (set! audio-clip.cursor sec)
  (when (and (> audio-clip.view-duration 0)
             (> sec (+ audio-clip.view-start audio-clip.view-duration)))
    (set! audio-clip.view-start (max 0.0 (- sec (* 0.75 audio-clip.view-duration))))))

(def session-paste-at (c)
  (let ((range (active-session-range c))
        (vs (clip-view-start c))
        (vd (clip-view-duration c)))
    (cond
      (range (get range :start))
      ((and (number? audio-clip.cursor)
            (= audio-clip.view-clip c.id)
            (>= audio-clip.cursor vs)
            (<= audio-clip.cursor (+ vs vd 1e-6)))
       audio-clip.cursor)
      ((and (= audio-clip.view-clip c.id) (> audio-clip.view-duration 0))
       (+ vs (* 0.25 vd)))
      (else c.loop-start))))

(def range-paste-mix ()
  (let ((c (session-clip piano-roll.track)))
    (if (and c (< audio-clip.region 0) (= c.has-slice-clipboard true))
      (do
        (let ((at (session-paste-at c)))
          (set! audio-clip.range nil)
          (host-command "audio-clip-stamp-begin"
            (dict :track c.track :id c.id :at at :overwrite false)))
        true)
      false)))

(def duplicate-session-clip! (c range)
  (when c
    (if range
      (do
        (set! audio-clip.range nil)
        (host-command "audio-clip-duplicate-range"
          (dict :track c.track :id c.id
                :start (get range :start) :end (get range :end)
                :edge audio-clip.edge-mode)))
      (do
        (set! audio-clip.view-start 0.0)
        (set! audio-clip.view-duration 0)
        (host-command "audio-clip-duplicate-range"
          (dict :track c.track :id c.id :edge audio-clip.edge-mode))))))

(def range-duplicate! ()
  (let ((c (session-clip piano-roll.track)))
    (if (and c (< audio-clip.region 0))
      (do (duplicate-session-clip! c (active-session-range c)) true)
      (song-region-duplicate))))

(def range-lift! ()
  (let ((c (session-clip piano-roll.track)))
    (let ((range (active-session-range c)))
      (if (and c range (< audio-clip.region 0))
        (do (lift-session-range! c range) true)
        false))))

(def range-paste ()
  (let ((c (session-clip piano-roll.track)))
    (if (and c (< audio-clip.region 0) (= c.has-slice-clipboard true))
      (do
        (host-command "audio-clip-paste-overwrite"
          (dict :track c.track :id c.id :at (session-paste-at c)))
        true)
      (song-region-paste))))

(def range-silence! ()
  (let ((c (session-clip piano-roll.track)))
    (let ((range (active-session-range c)))
      (if (and c range (< audio-clip.warp-selected 0))
        (do
          (host-command "audio-clip-silence-range"
            (dict :track c.track :id c.id
                  :start (get range :start) :end (get range :end)
                  :edge audio-clip.edge-mode))
          true)
        false))))

(def clip-edit-undo! ()
  (let ((c (session-clip piano-roll.track)))
    (if (and c (< audio-clip.region 0))
      (do (host-command "audio-clip-undo" (dict)) true)
      false)))

(def clip-edit-redo! ()
  (let ((c (session-clip piano-roll.track)))
    (if (and c (< audio-clip.region 0))
      (do (host-command "audio-clip-redo" (dict)) true)
      false)))

(def song-region-paste ()
  (seq-song-region-paste)
  true)

(def song-region-duplicate ()
  (if (= song.region nil) false (do (seq-song-region-duplicate) true)))

;; The region keys as a focused widget's :on-focus-key receives them: Edit >
;; Copy/Paste reach a focused widget first, and one that refuses them hands
;; them on. Cmd on macOS, Ctrl elsewhere.
(def song-region-key (key)
  (match key
    "s-c" (song-region-copy)
    "C-c" (song-region-copy)
    "s-v" (song-region-paste)
    "C-v" (song-region-paste)
    "s-d" (song-region-duplicate)
    "C-d" (song-region-duplicate)
    _ false))

;; The editor shares the *piano-roll* buffer. Its keymap adds the region keys
;; while an audio track is being edited, so a range dragged across the
;; waveform (which selects the same timeline stretch) copies, pastes and
;; duplicates with Cmd+C / Cmd+V / Cmd+D. Otherwise each returns false and
;; the key falls through to the piano roll as before.
(def editing-audio? () (audio-track? piano-roll.track))
(def region-copy-key () (if (editing-audio?) (range-copy) false))
(def region-paste-key () (if (editing-audio?) (range-paste) false))
(def region-paste-mix-key () (if (editing-audio?) (range-paste-mix) false))
(def region-lift-key () (if (editing-audio?) (range-lift!) false))
(def region-duplicate-key () (if (editing-audio?) (range-duplicate!) false))
(def focus-key (key text)
  (cond
    ((not (editing-audio?)) false)
    ((or (= key "s-c") (= key "C-c")) (range-copy))
    ((or (= key "s-x") (= key "C-x")) (range-lift!))
    ((or (= key "S-s-v") (= key "C-S-v")) (range-paste-mix))
    ((or (= key "s-v") (= key "C-v")) (range-paste))
    ((or (= key "s-z") (= key "C-z")) (clip-edit-undo!))
    ((or (= key "S-s-z") (= key "C-S-z")) (clip-edit-redo!))
    ((or (= key "s-d") (= key "C-d")) (range-duplicate!))
    ((or (= key "BS") (= key "Delete") (= key "DEL") (= key "BSP") (= key "backspace")) (range-silence!))
    ((= key "r") (toggle-reverse!))
    ((= key "w") (toggle-warp!))
    ((= key "SPC") (audition-toggle!))
    (else (song-region-key key))))

(define-mode "audio-clip-mode" :read-only true :live-keys true
  :inherit "eseq.sequencer-keys/sequencer-keys")
(mode-bind-key "audio-clip-mode" "s-c" "region-copy-key")
(mode-bind-key "audio-clip-mode" "C-S-c" "region-copy-key")
(mode-bind-key "audio-clip-mode" "s-x" "region-lift-key")
(mode-bind-key "audio-clip-mode" "C-x" "region-lift-key")
(mode-bind-key "audio-clip-mode" "s-v" "region-paste-key")
(mode-bind-key "audio-clip-mode" "S-s-v" "region-paste-mix-key")
(mode-bind-key "audio-clip-mode" "C-S-v" "region-paste-mix-key")
(mode-bind-key "audio-clip-mode" "s-d" "region-duplicate-key")
(mode-bind-key "audio-clip-mode" "C-d" "region-duplicate-key")

;; The editor for track t: its bound region, else its session clip.
(def editor (t)
  (let ((r (bound-region t)))
    (if (= r nil)
      (session-editor t)
      (h-stack :key "audio-clip-editor" :width :fill :height :fill :gap 0
        (subtree :key "audio-clip-panel-tree" (clip-panel r))
        (waveform-view r)))))
