;; Tessera — Phase-Coherent Neural Resynthesis Transformer with Live Playable KV Cache.
;; Laid out as four clean modular columns:
;;   1. TESSERA + TONE + AMP ADSR: Sound A/B across 106 CarsonBeats sounds, Morph, Tune, Bright;
;;      acoustic controls (Base Note, Air, Stretch, Width, Vel, Level); 4-stage Amp ADSR editor.
;;   2. KV MEMORY + TIME & EVOLVE + KV ATTENTION: Mode (Note Reset / Phrase Carry), Cache Freeze,
;;      Focus, Recall, Scatter, KV Rate; Wander, Warp, Speed, Position, Evolve, EV Rate; 48-slot
;;      StreamingLLM attention bars with KV Bias overlay.
;;   3. FILTERS + FLT ENV: Dual stereo ZDF SVFs (F1 & F2, LP/BP/HP/Notch, Serial/Parallel) with
;;      combined dual-band interactive response-curve-editor + dedicated 4-stage Filter ADSR.
;;   4. MOD MATRIX: 5 modular patch slots routing Layer 3 Attention Heads 1..4, generated acoustic
;;      curves (Harmonics, Air/Noise, Inharm, Stereo, Pitch Dev), Filter Env, or Amp Env to F1/F2
;;      Cutoff (±7.5 oct), Res, Drive, Bright, Stretch, Pitch (±12 st), or Amp.

(def ts-accent () (eseq.effects.custom-ui-lego/ui-accent-cyan))
(def ts-text () :fg)
(def ts-dim () :dim)
(def ts-surf () :instrument-group-bg)
(def ts-bord () :border-inactive)

(def ts-mem-options ()
  '("Note Reset" "Phrase Carry"))

(def ts-freeze-options ()
  '("Live" "Frozen"))

(def ts-filter-mode-options ()
  '("LP" "BP" "HP" "Notch"))

(def ts-filter-route-options ()
  '("Serial" "Parallel"))

(def ts-mtx-src-options ()
  '("Off" "Head 1" "Head 2" "Head 3" "Head 4" "Harmonics" "Air" "Inharm" "Stereo" "Pitch" "Filter Env" "Amp Env"))

(def ts-mtx-dst-options ()
  '("F1 Cut" "F1 Res" "F2 Cut" "F2 Res" "F1+F2 Cut" "F1-F2 Cut" "Drive" "Bright" "Stretch" "Pitch" "Amp"))

;; BEGIN GENERATED SOUND LIST (tools/tessera/gen_dsp.py)
(def ts-sound-options ()
  '(
    "Accent - Guitar Stab (B3)"
    "Bass - Fizzle (C1)"
    "Bass - GTR 2 (C2)"
    "Bass - GTR 3 (C2)"
    "Bass - GTR (C1)"
    "Bass - Low (C1)"
    "Bass - Pace (C1)"
    "Bass - Safe (C1)"
    "Bass - Short (C1)"
    "Bass - Synthy (C2)"
    "Bass - War (C1)"
    "Bell - Agogos (C5)"
    "Bell - Celeste 2 (C4)"
    "Bell - Celeste (C5)"
    "Bell - First (C5)"
    "Bell - Goblin (C6)"
    "Bell - Kalimba 2 (C4)"
    "Bell - Kalimba 3 (C5)"
    "Bell - Kalimba 4 (C4)"
    "Bell - Kalimba 5 (C5)"
    "Bell - Kalimba 6 (C5)"
    "Bell - Kalimba 7 (C4)"
    "Bell - Kalimba 8 (C5)"
    "Bell - Kalimba 9 (C4)"
    "Bell - Kalimba (C5)"
    "Bell - Layer (C6)"
    "Bell - Short (C4)"
    "Guitar - Acoustic 2 (C4)"
    "Guitar - Acoustic 3 (C4)"
    "Guitar - Acoustic 4 (C4)"
    "Guitar - Acoustic (C3)"
    "Guitar - Classical 2 (C4)"
    "Guitar - Classical (C3)"
    "Guitar - Electric (distortion).w (C5)"
    "Guitar - Electric 2 (C5)"
    "Guitar - Electric 3 (C5)"
    "Guitar - Electric (C5)"
    "Guitar - Fender (C4)"
    "Guitar - Muted (C3)"
    "Guitar - Steel (C4)"
    "Key - Icey (C4)"
    "Key - Light (C5)"
    "Key - Lowkey (C5)"
    "Key - Rhodes 2 (C4)"
    "Key - Rhodes 3 (C5)"
    "Key - Rhodes 4 (C4)"
    "Key - Rhodes 5 (C5)"
    "Key - Rhodes (C4)"
    "Key - Smart (C4)"
    "Key - Upright (C4)"
    "Key - Weather (C4)"
    "Key - Wing (C4)"
    "Key - Wurli (C4)"
    "Lead - Deadpool (C5)"
    "Lead - Elite (C5)"
    "Lead - Lost (C5)"
    "Lead - Point (C5)"
    "Lead - Pray (C6)"
    "Lead - Shade (C4)"
    "Lead - Sine (C4)"
    "Lead - Smoke (C4)"
    "Lead - Wanted (C4)"
    "Lead - Whistle 2 (C6)"
    "Lead - Whistle (C6)"
    "Lead - Wow (C5)"
    "Mallet - Marimba 2 (C4)"
    "Mallet - Marimba 3 (C4)"
    "Mallet - Marimba 4 (C5)"
    "Mallet - Marimba 5 (C5)"
    "Mallet - Marimba (C4)"
    "Mallet - Vibraphone (C4)"
    "Pad - Art (C4)"
    "Pad - Future (C4)"
    "Pad - Glacier (C5)"
    "Pad - Nickle (C3)"
    "Pad - Time (C3)"
    "Pad - Wing (C4)"
    "Pad - Woke (C4)"
    "Pluck - Boss (C5)"
    "Pluck - Cancel (C4)"
    "Pluck - Cash (C5)"
    "Pluck - Control (C4)"
    "Pluck - Gimmick (C5)"
    "Pluck - Maverick (C5)"
    "Pluck - Rello (C4)"
    "Pluck - Ship (C4)"
    "Pluck - Star (C4)"
    "Pluck - Story (C4)"
    "Pluck - UFO (C5)"
    "Pluck - Virtual (C4)"
    "Pluck - Wavy (C5)"
    "Pluck - Weather (C5)"
    "Sitar 2 (C5)"
    "Sitar 3 (C5)"
    "Sitar (C5)"
    "Sub Bass - Clean (C1)"
    "Sub Bass - Diss (C1)"
    "Sub Bass - Legend (C1)"
    "Sub Bass - Reeces (C1)"
    "Sub Bass - Star (C1)"
    "SubBass - Dist (C1)"
    "SubBass - Glo (C1)"
    "SubBass - Leaf (C1)"
    "SubBass - Moog 2 (C1)"
    "SubBass - Moog (C1)"
    "SubBass - Reece (C1)"))
;; END GENERATED SOUND LIST

(def ts-wide-w () 31.2)
(def ts-mid-w () 31.8)
(def ts-flt-w () 26.8)
(def ts-mtx-w () 21.8)
(def ts-row-h () 3.65)
(def ts-gap () (eseq.effects.custom-ui-lego/ui-lego-gap))
(def ts-tone-h () 1.80)
(def ts-kv-attn-h () 2.30)
(def ts-total-h () (+ (ts-row-h) (ts-row-h) (ts-kv-attn-h) (ts-gap) (ts-gap)))
(def ts-adsr-h () (+ (ts-total-h) (- 0 (ts-row-h)) (- 0 (ts-tone-h)) (- 0 (ts-gap)) (- 0 (ts-gap))))
(def ts-flt-h () (+ (ts-total-h) (- 0 (ts-adsr-h)) (- 0 (ts-gap))))

;; ---- Filter helpers ----

(def ts-pnum (name fallback)
  (let ((p (eseq.effects.custom-ui-runtime/custom-ui-current-param name)))
    (if p (eseq.effects.custom-ui-runtime/custom-ui-param-value p) fallback)))

(def ts-mode-str (idx)
  (if (= idx 1) "bandpass"
    (if (= idx 2) "highpass"
      (if (= idx 3) "notch" "lowpass"))))

;; ---- Panel Sections ----

(def ts-sound-block ()
  (eseq.effects.custom-ui-lego/ui-lego-panel-x-s 0 (ts-wide-w) (ts-row-h) (ts-surf) (ts-bord) false
    (h-stack :width :fill :height :fill :gap 0.24 :align :center :padding 0.08
      (v-stack :width 13.0 :gap 0.20 :align :start
        (eseq.effects.custom-ui-lego/ui-lego-header-s 0 "TESSERA" 7.0 (ts-accent))
        (eseq.effects.custom-ui-lego/ui-lego-micro-option-s 0 "sound.sound_a" "sound a" 12.6 (ts-sound-options) (ts-text))
        (eseq.effects.custom-ui-lego/ui-lego-micro-option-s 0 "sound.sound_b" "sound b" 12.6 (ts-sound-options) (ts-text)))
      (h-stack :gap 0.24 :align :center
        (eseq.effects.custom-ui-lego/ui-lego-knob-full-s 0 "sound.morph" "morph" 5.2 (ts-accent) 2)
        (eseq.effects.custom-ui-lego/ui-lego-knob-full-s 0 "sound.tune" "tune" 5.2 (ts-accent) 1)
        (eseq.effects.custom-ui-lego/ui-lego-knob-full-s 0 "sound.bright" "bright" 5.2 (ts-accent) 2)))))

(def ts-tone-block ()
  (eseq.effects.custom-ui-lego/ui-lego-panel-x-s 1 (ts-wide-w) (ts-tone-h) (ts-surf) (ts-bord) false
    (box :width :fill :height :fill :v-align :center :padding 0.10
      (h-stack :gap 0.18 :align :center
        (eseq.effects.custom-ui-lego/ui-lego-header-s 1 "TONE" 3.8 (ts-accent))
        (eseq.effects.custom-ui-lego/ui-lego-micro-base-note-s 1 4.1 (ts-text))
        (eseq.effects.custom-ui-lego/ui-lego-micro-num-s 1 "tone.noise_amt" "air" 4.0 2 false (ts-text))
        (eseq.effects.custom-ui-lego/ui-lego-micro-num-s 1 "tone.stretch" "stretch" 4.2 2 false (ts-text))
        (eseq.effects.custom-ui-lego/ui-lego-micro-num-s 1 "tone.width" "width" 4.0 2 false (ts-text))
        (eseq.effects.custom-ui-lego/ui-lego-micro-num-s 1 "tone.vel_sens" "vel" 4.0 2 false (ts-text))
        (eseq.effects.custom-ui-lego/ui-lego-micro-num-s 1 "tone.level" "level" 4.0 2 false (ts-text))))))

(def ts-kv-block ()
  (eseq.effects.custom-ui-lego/ui-lego-panel-x-s 2 (ts-mid-w) (ts-row-h) (ts-surf) (ts-bord) false
    (h-stack :width :fill :height :fill :gap 0.18 :align :center :padding 0.08
      (v-stack :width 9.6 :gap 0.20 :align :start
        (eseq.effects.custom-ui-lego/ui-lego-header-s 2 "KV MEMORY" 7.4 (ts-accent))
        (eseq.effects.custom-ui-lego/ui-lego-micro-option-s 2 "memory.memory_mode" "mode" 9.2 (ts-mem-options) (ts-text))
        (eseq.effects.custom-ui-lego/ui-lego-micro-option-s 2 "memory.freeze" "cache" 9.2 (ts-freeze-options) (ts-text)))
      (h-stack :gap 0.12 :align :center
        (eseq.effects.custom-ui-lego/ui-lego-knob-full-s 2 "memory.focus" "focus" 4.9 (ts-accent) 2)
        (eseq.effects.custom-ui-lego/ui-lego-knob-full-s 2 "memory.recall" "recall" 4.9 (ts-accent) 2)
        (eseq.effects.custom-ui-lego/ui-lego-knob-full-s 2 "memory.scatter" "scatter" 4.9 (ts-accent) 2)
        (eseq.effects.custom-ui-lego/ui-lego-knob-full-s 2 "memory.rate" "kv rate" 4.9 (ts-accent) 1)))))

(def ts-evolve-block ()
  (eseq.effects.custom-ui-lego/ui-lego-panel-x-s 3 (ts-mid-w) (ts-row-h) (ts-surf) (ts-bord) false
    (h-stack :width :fill :height :fill :gap 0.18 :align :center :padding 0.08
      (v-stack :width 9.6 :gap 0.20 :align :start
        (eseq.effects.custom-ui-lego/ui-lego-header-s 3 "TIME & EVOLVE" 9.0 (ts-accent))
        (h-stack :gap 0.20 :align :center
          (eseq.effects.custom-ui-lego/ui-lego-micro-num-s 3 "timeline.wander" "wander" 4.4 2 false (ts-text))
          (eseq.effects.custom-ui-lego/ui-lego-micro-num-s 3 "memory.warp" "warp" 4.4 2 "x" (ts-text)))
        (label "speed<0 = reverse" :font-size 6.7 :color (ts-dim) :bg :transparent))
      (h-stack :gap 0.12 :align :center
        (eseq.effects.custom-ui-lego/ui-lego-knob-full-s 3 "timeline.speed" "speed" 4.9 (ts-accent) 2)
        (eseq.effects.custom-ui-lego/ui-lego-knob-full-s 3 "timeline.position" "pos" 4.9 (ts-accent) 2)
        (eseq.effects.custom-ui-lego/ui-lego-knob-full-s 3 "memory.evolve" "evolve" 4.9 (ts-accent) 2)
        (eseq.effects.custom-ui-lego/ui-lego-knob-full-s 3 "memory.ev_rate" "ev rate" 4.9 (ts-accent) 1)))))

(def ts-adsr-block ()
  (let ((scope (eseq.effects.custom-ui-runtime/custom-ui-current-scope))
        (aw (- (ts-wide-w) 0.9))
        (eh (- (ts-adsr-h) 2.05)))
    (eseq.effects.custom-ui-lego/ui-lego-panel-x-s 6 (ts-wide-w) (ts-adsr-h) (ts-surf) (ts-bord) false
      (v-stack :width :fill :height :fill :gap 0.12 :align :start :padding 0.12
        (h-stack :width :fill :gap 0.18 :align :center
          (eseq.effects.custom-ui-lego/ui-lego-header-s 6 "AMP ADSR" 6.8 (ts-accent))
          (eseq.effects.custom-ui-lego/ui-lego-micro-num-stage-s 6 :attack "env.amp_attack_ms" "atk" 5.6 0 "ms" (ts-accent))
          (eseq.effects.custom-ui-lego/ui-lego-micro-num-stage-s 6 :decay "env.amp_decay_ms" "dec" 5.6 0 "ms" (ts-accent))
          (eseq.effects.custom-ui-lego/ui-lego-micro-num-stage-s 6 :sustain "env.amp_sustain" "sus" 5.0 2 false (ts-accent))
          (eseq.effects.custom-ui-lego/ui-lego-micro-num-stage-s 6 :release "env.amp_release_ms" "rel" 5.6 0 "ms" (ts-accent)))
        (box :width aw :height eh :corner-radius 6 :padding 0.06 :background-color :curve-editor-bg
          (adsr-editor
            :attack (eseq.effects.custom-ui-controls/ui-param-bound-value "env.amp_attack_ms" 1)
            :decay (eseq.effects.custom-ui-controls/ui-param-bound-value "env.amp_decay_ms" 300)
            :sustain (eseq.effects.custom-ui-controls/ui-param-bound-value "env.amp_sustain" 1.0)
            :release (eseq.effects.custom-ui-controls/ui-param-bound-value "env.amp_release_ms" 350)
            :width (- aw 0.12)
            :height (- eh 0.12)
            :background-color :curve-editor-bg
            :curve-color (ts-accent)
            :on-change (lambda (env)
              (do
                (eseq.effects.custom-ui-sections/custom-ui-select-section-in-scope scope 6)
                (eseq.effects.custom-ui-sections/custom-ui-set-active-adsr scope 6 (get env :active))
                (eseq.effects.custom-ui-runtime/custom-ui-set-adsr-in-scope scope
                  "env.amp_attack_ms" "env.amp_decay_ms" "env.amp_sustain" "env.amp_release_ms" env)))))))))

(def ts-attn-block ()
  (let ((scope (eseq.effects.custom-ui-runtime/custom-ui-current-scope))
        (aw (- (ts-mid-w) 0.9))
        (ah (- (ts-kv-attn-h) 1.15)))
    (eseq.effects.custom-ui-lego/ui-lego-panel-x-s 4 (ts-mid-w) (ts-kv-attn-h) (ts-surf) (ts-bord) false
      (v-stack :width :fill :height :fill :gap 0.08 :align :start :padding 0.08
        (h-stack :width :fill :gap 0.24 :align :center
          (eseq.effects.custom-ui-lego/ui-lego-header-s 4 "KV ATTENTION" 8.8 (ts-accent))
          (label "48 slots · bias" :font-size 7.0 :color (ts-dim) :bg :transparent))
        (probe-view
          :source (eseq.effects.custom-ui-runtime/custom-ui-source-in-scope scope)
          :probe "kv_attn"
          :overlay-probe "kv_bias"
          :view :bars
          :split-at 4
          :split-color (ts-accent)
          :color (ts-accent)
          :overlay-color (ts-text)
          :min-max 0.32
          :placeholder-bins 48
          :split-label "Sinks"
          :tail-label "Now →"
          :show-split-percent true
          :background-color :curve-editor-bg
          :border-color (ts-bord)
          :width aw
          :height ah)))))

(def ts-filter-block ()
  (let ((scope (eseq.effects.custom-ui-runtime/custom-ui-current-scope))
        (c1-p (eseq.effects.custom-ui-runtime/custom-ui-current-param "filter.f1_cutoff"))
        (r1-p (eseq.effects.custom-ui-runtime/custom-ui-current-param "filter.f1_res"))
        (c2-p (eseq.effects.custom-ui-runtime/custom-ui-current-param "filter.f2_cutoff"))
        (r2-p (eseq.effects.custom-ui-runtime/custom-ui-current-param "filter.f2_res"))
        (fw (- (ts-flt-w) 0.9))
        (m1 (round (ts-pnum "filter.f1_mode" 0)))
        (m2 (round (ts-pnum "filter.f2_mode" 2))))
    (eseq.effects.custom-ui-lego/ui-lego-panel-x-s 5 (ts-flt-w) (ts-flt-h) (ts-surf) (ts-bord) false
      (v-stack :width :fill :height :fill :gap 0.08 :align :start :padding 0.08
        (h-stack :width :fill :gap 0.16 :align :center
          (eseq.effects.custom-ui-lego/ui-lego-header-s 5 "F1" 2.0 (ts-accent))
          (eseq.effects.custom-ui-lego/ui-lego-micro-option-s 5 "filter.f1_mode" "mode" 5.8 (ts-filter-mode-options) (ts-text))
          (eseq.effects.custom-ui-lego/ui-lego-micro-num-s 5 "filter.f1_cutoff" "cutoff" 5.6 0 "Hz" (ts-text))
          (eseq.effects.custom-ui-lego/ui-lego-micro-num-s 5 "filter.f1_res" "res" 4.0 2 false (ts-text))
          (eseq.effects.custom-ui-lego/ui-lego-micro-option-s 5 "filter.route" "route" 6.4 (ts-filter-route-options) (ts-text)))
        (if (and c1-p r1-p c2-p r2-p)
          (subtree :key (str "ts-flt-curve-" m1 "-" m2)
            (response-curve-editor
              :mode :filter
              :bands (list
                (dict :id 0 :type (ts-mode-str m1)
                  :freq (eseq.effects.custom-ui-runtime/custom-ui-param-binding c1-p)
                  :freq-min (eseq.effects.custom-ui-runtime/custom-ui-param-control-min c1-p)
                  :freq-max (eseq.effects.custom-ui-runtime/custom-ui-param-control-max c1-p)
                  :gain 0 :gain-min -12 :gain-max 12
                  :q (eseq.effects.custom-ui-runtime/custom-ui-param-binding r1-p)
                  :q-min (eseq.effects.custom-ui-runtime/custom-ui-param-control-min r1-p)
                  :q-max (eseq.effects.custom-ui-runtime/custom-ui-param-control-max r1-p)
                  :q-curve-offset 0.707 :q-curve-scale 7.5 :q-curve-power 2.2
                  :enabled true :selected true)
                (dict :id 1 :type (ts-mode-str m2)
                  :freq (eseq.effects.custom-ui-runtime/custom-ui-param-binding c2-p)
                  :freq-min (eseq.effects.custom-ui-runtime/custom-ui-param-control-min c2-p)
                  :freq-max (eseq.effects.custom-ui-runtime/custom-ui-param-control-max c2-p)
                  :gain 0 :gain-min -12 :gain-max 12
                  :q (eseq.effects.custom-ui-runtime/custom-ui-param-binding r2-p)
                  :q-min (eseq.effects.custom-ui-runtime/custom-ui-param-control-min r2-p)
                  :q-max (eseq.effects.custom-ui-runtime/custom-ui-param-control-max r2-p)
                  :q-curve-offset 0.707 :q-curve-scale 7.5 :q-curve-power 2.2
                  :enabled true :selected false))
              :freq-min 20
              :freq-max 20000
              :gain-min -12
              :gain-max 12
              :q-min 0
              :q-max 1
              :background-color :curve-editor-bg
              :corner-radius 6
              :grid-color :curve-editor-grid
              :stroke-color (ts-accent)
              :stroke-width 3.5
              :point-color (rgba 1.0 0.62 0.25 1.0)
              :width fw
              :height 1.78
              :on-action (lambda (event)
                (if (or (= (get event :type) :change-band)
                        (= (get event :type) :commit-band))
                  (do
                    (eseq.effects.custom-ui-sections/custom-ui-select-section-in-scope scope 5)
                    (if (= (get event :id) 1)
                      (do
                        (eseq.effects.custom-ui-runtime/custom-ui-set-param-in-scope scope c2-p (get event :freq))
                        (eseq.effects.custom-ui-runtime/custom-ui-set-param-in-scope scope r2-p (get event :q)))
                      (do
                        (eseq.effects.custom-ui-runtime/custom-ui-set-param-in-scope scope c1-p (get event :freq))
                        (eseq.effects.custom-ui-runtime/custom-ui-set-param-in-scope scope r1-p (get event :q)))))
                  nil))))
          (box :width fw :height 1.78 :background-color :curve-editor-bg))
        (h-stack :width :fill :gap 0.16 :align :center
          (eseq.effects.custom-ui-lego/ui-lego-header-s 5 "F2" 2.0 (ts-accent))
          (eseq.effects.custom-ui-lego/ui-lego-micro-option-s 5 "filter.f2_mode" "mode" 5.8 (ts-filter-mode-options) (ts-text))
          (eseq.effects.custom-ui-lego/ui-lego-micro-num-s 5 "filter.f2_cutoff" "cutoff" 5.6 0 "Hz" (ts-text))
          (eseq.effects.custom-ui-lego/ui-lego-micro-num-s 5 "filter.f2_res" "res" 4.0 2 false (ts-text))
          (eseq.effects.custom-ui-lego/ui-lego-micro-num-s 5 "filter.keytrack" "kt" 4.2 2 false (ts-text)))))))

(def ts-filter-env-block ()
  (let ((scope (eseq.effects.custom-ui-runtime/custom-ui-current-scope))
        (aw (- (ts-flt-w) 0.9))
        (eh (- (ts-adsr-h) 2.05)))
    (eseq.effects.custom-ui-lego/ui-lego-panel-x-s 7 (ts-flt-w) (ts-adsr-h) (ts-surf) (ts-bord) false
      (v-stack :width :fill :height :fill :gap 0.12 :align :start :padding 0.12
        (h-stack :width :fill :gap 0.14 :align :center
          (eseq.effects.custom-ui-lego/ui-lego-header-s 7 "FLT ENV" 5.4 (ts-accent))
          (eseq.effects.custom-ui-lego/ui-lego-micro-num-stage-s 7 :attack "filter.env_attack_ms" "atk" 4.6 0 "ms" (ts-accent))
          (eseq.effects.custom-ui-lego/ui-lego-micro-num-stage-s 7 :decay "filter.env_decay_ms" "dec" 4.6 0 "ms" (ts-accent))
          (eseq.effects.custom-ui-lego/ui-lego-micro-num-stage-s 7 :sustain "filter.env_sustain" "sus" 4.1 2 false (ts-accent))
          (eseq.effects.custom-ui-lego/ui-lego-micro-num-stage-s 7 :release "filter.env_release_ms" "rel" 4.6 0 "ms" (ts-accent)))
        (box :width aw :height eh :corner-radius 6 :padding 0.06 :background-color :curve-editor-bg
          (adsr-editor
            :attack (eseq.effects.custom-ui-controls/ui-param-bound-value "filter.env_attack_ms" 5)
            :decay (eseq.effects.custom-ui-controls/ui-param-bound-value "filter.env_decay_ms" 350)
            :sustain (eseq.effects.custom-ui-controls/ui-param-bound-value "filter.env_sustain" 0.25)
            :release (eseq.effects.custom-ui-controls/ui-param-bound-value "filter.env_release_ms" 350)
            :width (- aw 0.12)
            :height (- eh 0.12)
            :background-color :curve-editor-bg
            :curve-color (ts-accent)
            :on-change (lambda (env)
              (do
                (eseq.effects.custom-ui-sections/custom-ui-select-section-in-scope scope 7)
                (eseq.effects.custom-ui-sections/custom-ui-set-active-adsr scope 7 (get env :active))
                (eseq.effects.custom-ui-runtime/custom-ui-set-adsr-in-scope scope
                  "filter.env_attack_ms" "filter.env_decay_ms" "filter.env_sustain" "filter.env_release_ms" env)))))))))

(def ts-mtx-row (idx)
  (h-stack :width :fill :gap 0.16 :align :center
    (eseq.effects.custom-ui-lego/ui-lego-micro-option-s 8 (str "matrix.m" idx "_src") "src" 8.2 (ts-mtx-src-options) (ts-text))
    (eseq.effects.custom-ui-lego/ui-lego-micro-option-s 8 (str "matrix.m" idx "_dst") "dst" 7.0 (ts-mtx-dst-options) (ts-text))
    (eseq.effects.custom-ui-lego/ui-lego-micro-num-s 8 (str "matrix.m" idx "_amt") "amt" 4.8 2 false (ts-text))))

(def ts-matrix-block ()
  (eseq.effects.custom-ui-lego/ui-lego-panel-x-s 8 (ts-mtx-w) (ts-total-h) (ts-surf) (ts-bord) false
    (v-stack :width :fill :height :fill :gap 0.06 :align :start :padding 0.08
      (eseq.effects.custom-ui-lego/ui-lego-header-s 8 "MOD MATRIX" 9.2 (ts-accent))
      (ts-mtx-row 1)
      (ts-mtx-row 2)
      (ts-mtx-row 3)
      (ts-mtx-row 4)
      (ts-mtx-row 5))))

(defsynth-ui
  (h-stack :width :fill :gap 0.08 :align :stretch
    (v-stack :width (ts-wide-w) :gap (ts-gap)
      (ts-sound-block)
      (ts-tone-block)
      (ts-adsr-block))
    (v-stack :width (ts-mid-w) :gap (ts-gap)
      (ts-kv-block)
      (ts-evolve-block)
      (ts-attn-block))
    (v-stack :width (ts-flt-w) :gap (ts-gap)
      (ts-filter-block)
      (ts-filter-env-block))
    (ts-matrix-block)))
