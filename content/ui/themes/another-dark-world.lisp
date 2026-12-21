;; mac-osx-dark — macOS-inspired dark theme
;; Modeled after Finder/Notes dark mode

(def another-dark-world-theme () 
  (apply-theme (dict
      :compressor-bg                        '(0.02 0.022 0.025 1.0)
      :compressor-output                    '(0.52 0.54 0.56 0.88)
      :compressor-gr                        '(1.0 0.62 0.25 1.0)
      :compressor-threshold                 '(0.45 0.78 0.95 1.0)
      :rack-view-on                         '(1.0 0.58 0.25 1.0)
      :rack-view-off                        '(0.24 0.25 0.26 1.0)
      :rack-view-on-fg                      '(0.1 0.1 0.11 1.0)
      :rack-view-off-fg                     '(0.58 0.59 0.6 1.0)
      :rack-macro-off-fg                    '(0.72 0.73 0.74 1.0)
      :rack-row-selected-border             '(0.48 0.5 0.52 1.0)
      :rack-row-border                      '(0.16 0.17 0.19 1.0)
      :rack-mapping-border                  '(0.18 0.85 0.42 0.9)
      :rack-mapping-bg                      '(0.18 0.85 0.42 1.0)
      :plock-base                           '(0.545 0.545 0.588 1.0)
      :eq8-active-text                      '(1.0 0.8 0.0 1.0)
      :eq8-badge-bg                         '(1.0 0.8 0.0 1.0)
      :filter-table-badge-bg                '(1.0 0.8 0.0 1.0)
      ;; Modulation, editor actions, and effect visualizers.
      :mod-port-selected                    '(1.0 0.18 0.12 1.0)
      :mod-port-pending                     '(0.48 0.86 1.0 1.0)
      :mod-port-output                      '(0.1 0.58 1.0 1.0)
      :mod-port-input                       '(1.0 0.52 0.16 1.0)
      :mod-port-inactive                    '(0.1 0.11 0.13 1.0)
      :mod-port-output-inner                '(0.015 0.035 0.055 1.0)
      :mod-port-input-inner                 '(0.035 0.018 0.006 1.0)
      :mod-port-inactive-inner              '(0.02 0.025 0.03 1.0)
      :mod-cable                            '(0.1 0.58 1.0 0.92)
      :mod-cable-highlight                  '(0.78 0.94 1.0 0.38)
      :mod-cable-selected                   '(1.0 0.16 0.1 0.96)
      :mod-cable-selected-highlight         '(1.0 0.66 0.58 0.42)
      :mod-cable-preview                    '(0.42 0.84 1.0 0.84)
      :mod-cable-preview-highlight          '(0.88 0.98 1.0 0.36)
      :mod-cable-lane-tint                  '(1.0 0.35 0.0 0.0)
      :browser-primary-fg                   '(0.92 0.92 0.94 1.0)
      :adsr-curve                           '(0.443 0.749 0.812 1.0)
      :adsr-bg                              '(0.035 0.038 0.043 1.0)
      :adsr-grid                            '(0.48 0.5 0.52 0.32)
      :adsr-point                           '(1.0 0.55 0.16 1.0)
      :phaser-bg                            '(0.045 0.048 0.052 0.72)
      :phaser-grid                          '(0.36 0.36 0.38 0.3)
      :phaser-left                          '(1.0 0.62 0.25 1.0)
      :phaser-right                         '(0.45 0.78 0.95 1.0)
      :phaser-spectrum-min                  '(0.02 0.025 0.03 0.28)
      :phaser-spectrum-mid                  '(0.12 0.3 0.34 0.18)
      :phaser-spectrum-max                  '(0.35 0.68 0.72 0.3)
      :phaser-spectrum-line                 '(0.42 0.76 0.78 0.28)
      :phaser-spectrum-fill                 '(0.1 0.36 0.38 0.12)
      :phaser-spectrum-bg                   '(0.02 0.025 0.03 1.0)
      :phaser-wave-on-bg                    '(0.45 0.78 0.95 1.0)
      :ott-high                             '(0.93 0.85 0.36 1.0)
      :ott-mid                              '(0.45 0.78 0.95 1.0)
      :ott-low                              '(1.0 0.62 0.25 1.0)
      :ott-control-on                       '(0.94 0.69 0.32 1.0)
      :ott-frequency-fg                     '(0.75 0.75 0.75 1.0)
      :dynamics-knob-track                       '(0.4 0.4 0.4 1.0)
      :multiband-bg                         '(0.045 0.048 0.052 1.0)
      :multiband-grid                       '(0.36 0.36 0.38 0.34)
      :multiband-level                      '(0.36 0.72 0.92 1.0)
      :multiband-gain                       '(1.0 0.62 0.25 1.0)
      :reverb-curve                         '(0.32 0.68 0.96 1.0)
      :reverb-curve-bg                      '(0.055 0.058 0.06 1.0)
      :reverb-curve-grid                    '(0.34 0.34 0.36 0.55)
      :reverb-curve-point                   '(1.0 0.62 0.25 1.0)
      :eq8-band-selected                    '(1.0 0.74 0.22 1.0)
      :eq8-curve                            '(1.0 0.54 0.14 1.0)
      :eq8-selected                         '(1.0 0.78 0.18 1.0)
      :eq8-spectrum                         '(0.08 0.52 0.54 0.3)
      :eq8-spectrum-peak                    '(0.4 0.92 0.86 0.74)
      :eq8-default-bg                       '(0.045 0.048 0.052 1.0)
      :eq8-default-spectrum                 '(0.12 0.58 0.62 0.3)
      :eq8-default-spectrum-peak            '(0.42 0.95 0.88 0.74)
      :eq8-spectrum-min                     '(0.03 0.035 0.04 1.0)
      :eq8-default-curve                    '(1.0 0.58 0.18 1.0)
      :eq8-inactive                         '(0.5 0.52 0.54 0.72)
      :eq8-grid                             '(0.42 0.43 0.45 0.34)
      :filter-table-editor-bg               '(0.03 0.04 0.055 1.0)
      :filter-table-editor-grid             '(0.3 0.32 0.36 0.5)
      :filter-table-wave                    '(1.0 0.62 0.25 1.0)
      :filter-table-wave-inactive           '(0.2 0.43 0.72 0.14)
      :filter-table-wave-bg                 '(0.035 0.045 0.06 1.0)
      :filter-table-response                '(0.78 0.84 0.92 0.96)
      :filter-table-spectrum                '(0.18 0.38 0.64 0.3)
      :filter-table-spectrum-peak           '(0.36 0.62 0.92 0.58)
      :filterbank-control-on                '(0.98 0.78 0.14 1.0)
      :filterbank-readout                   '(0.93 0.88 0.72 1.0)
      ;; Semantic control roles preserve the original UI independently of accent.
      :scene-active-base              '(0.311 0.315 0.353 1.0)
      :scene-hover-base               '(0.372 0.353 0.641 0.72)
      :scene-push-base                '(0.484 0.521 0.639 1.0)
      :scene-queued-base              '(0.01 0.03 0.38 1.0)
      :scene-queued-pulse             '(0.04 0.1 0.3 0.0)
      :scene-bank-indicator           '(0.2 0.52 1.0 1.0)
      :scene-action-base              '(0.0 0.01 0.02 1.0)
      :scene-active-fg                '(1.0 1.0 1.0 1.0)
      :scene-clip-bg                  '(0.52 0.56 0.62 1.0)
      :scene-clip-fg                  '(0.2 0.2 0.2 1.0)
      :clip-label-fg                  '(0.2 0.2 0.2 1.0)
      :icon-fg                        '(0.75 0.75 0.78 1.0)
      :icon-active-fg                 '(1.0 1.0 1.0 1.0)
      :save-icon-fg                   '(0.92 0.92 0.96 1.0)
      :play-active-base               '(0.05 0.28 0.03 1.0)
      :arrangement-return-base        '(0.872 0.879 0.111 1.0)
      :arrangement-return-fg          '(0.068 0.068 0.068 1.0)
      :record-active-base             '(0.12 0.001 0.001 1.0)
      :record-idle-fg                 '(0.65 0.18 0.18 1.0)
      :clock-fg                       '(0.85 0.85 0.85 1.0)
      :transport-led-bg               '(0.074 0.074 0.081 1.0)  ; LED panel: well below the playback container
      :transport-controls-bg          '(0.167 0.167 0.192 1.0)  ; playback buttons: a shade darker than :bg
      :preset-save-bg                 '(0.08 0.08 0.01 1.0)
      :preset-save-active-bg          '(0.0 0.35 0.82 1.0)
      :device-enabled                 '(1.0 0.8 0.12 1.0)
      :device-disabled                '(0.0 0.0 0.0 1.0)
      :sequencer-toggle-off-bg        '(0.08 0.09 0.1 1.0)
      :sequencer-solo-on-bg           '(0.72 0.1 0.1 1.0)
      :sequencer-solo-on-fg            '(0.92 0.92 0.94 1.0)
      :sampler-toggle-off-bg          '(0.221 0.221 0.221 0.5)
      :poly-off-bg                    '(0.1 0.1 0.1 1.0)
      :poly-off-fg                    '(0.92 0.92 0.94 1.0)
      :sampler-dropdown-bg            '(0.1 0.1 0.1 0.3)
      :effect-mode-on-bg               '(1.0 0.62 0.25 1.0)
      :delay-reverb-mode-on-bg        '(0.36 0.8 0.5 1.0)
      :delay-mode-readout-fg          '(0.93 0.88 0.78 1.0)
      :number-slider-fill             '(0.1 0.2 0.6 1.0)
      :sequencer-volume-handle        '(0.9 0.91 0.93 0.64)
      :mixer-volume-handle            '(0.78 0.8 0.83 1.0)
      :arrangement-loop               '(0.92 0.72 0.25 1.0)
      :arrangement-cursor             '(0.32 0.78 0.94 1.0)
      :piano-white-key              '(0.874 0.903 0.931 1.0)
      :piano-key-border               '(0.212 0.212 0.222 1.0)
      :piano-black-key                '(0.02 0.02 0.022 1.0)
      :piano-white-lane               '(0.133 0.133 0.146 1.0)
      :piano-black-lane               '(0.11 0.11 0.115 1.0)
      :timeline-grid-minor            '(0.153 0.153 0.169 1.0)
      :timeline-playhead              '(1.0 0.8 0.0 1.0)
      :search-icon                    '(0.45 0.47 0.5 1.0)
      :text-input-bg                  '(0.19 0.2 0.23 1.0)
      :control-on-bg  '(0.95 0.48 0.18 1.0)
      :control-on-fg  '(0.07 0.07 0.07 1.0)
      :track-tint     '(0.0 0.0 0.0 0.0)
      :variant-tint    '(0.0 0.0 0.0 0.0)
      ;; Main editor
      :bg             '(0.152 0.152 0.182 1.0)     ; #1c1c1e — System dark bg
      :text-buffer-bg '(0.0 0.0 0.0 0.0)
      :fg             '(0.88 0.88 0.89 1.0)     ; #e0e0e3
      :fg-muted       '(0.56 0.56 0.58 1.0)     ; #8e8e93 — System gray
      :dim            '(0.66 0.66 0.68 1.0)     ; Secondary sequencer text
      :dimmer         '(0.48 0.48 0.5 1.0)     ; Between :gray and :dim
      :black          '(0.07 0.07 0.07 1.0)     ;
      :white          '(0.92 0.92 0.94 1.0)     ;
      :bright-black   '(0.363 0.363 0.425 1.0)     ; Subtle separators
      
      ;; Accent colors
      :blue           '(0.0 0.48 1.0 1.0)     ; #007AFF — System blue
      :accent         '(0.0 0.48 1.0 1.0)     ; System blue
      :green          '(0.2 0.78 0.35 1.0)     ; #32C759 — System green
      :red            '(1.0 0.23 0.19 1.0)     ; #FF3B30 — System red
      :yellow         '(1.0 0.8 0.0 1.0)     ; #FFCC00 — System yellow
      :cyan           '(0.35 0.78 0.98 1.0)     ; #5AC8FA — System teal
      :magenta        '(0.69 0.32 0.87 1.0)     ; #AF52DE — System purple
      :purple         '(0.69 0.32 0.87 1.0)     ;
      
      ;; Cursor
      :cursor         '(0.0 0.48 0.95 1.0)     ; System blue
      
      ;; Syntax
      :syn-comment    '(0.42 0.42 0.44 1.0)     ;
      :syn-string     '(0.99 0.42 0.36 1.0)     ; Warm red for strings
      :syn-number     '(0.85 0.65 0.33 1.0)     ; Warm gold
      :syn-keyword    '(0.8 0.5 0.9 1.0)     ; Purple keywords
      :syn-builtin    '(0.0 0.48 0.95 1.0)     ; Blue builtins
      :syn-special    '(0.35 0.78 0.98 1.0)     ; Teal
      :syn-delimiter  '(0.4 0.4 0.42 1.0)     ;
      
      ;; Selection / region
      :bg-region      '(0.0 0.35 0.82 1.0)   ; System selection blue
      :bg-sexp        '(0.13 0.14 0.17 1.0)   ;
      :bg-eval-flash  '(0.0 0.48 0.95 0.15) ;
      :bg-match-paren '(0.0 0.48 0.95 1.0)     ;
      :fg-match-paren '(1.0 1.0 1.0 1.0)     ;
      
      ;; Buffer/panel surfaces
      :buffer-bg        '(0.17 0.17 0.195 1.0)  ; Main rounded buffer surface
      :buffer-tab-bar-bg '(0.14 0.14 0.15 1.0)
      :buffer-tab-selected-bg '(0.298 0.298 0.337 1.0)
      :buffer-tab-selected-border '(0.757 0.757 0.81 1.0)
      :buffer-tab-fg '(0.52 0.52 0.55 1.0)
      :buffer-tab-selected-fg '(0.92 0.92 0.94 1.0)
      :buffer-tab-selected-highlight '(1.0 1.0 1.0 0.16)
      :buffer-tab-selected-shadow '(0.0 0.0 0.0 0.22)
      
      ;; Status bar — Xcode-style dark gray bar with black borders
      :status-fg         '(0.58 0.58 0.6 1.0)   ; Muted text
      :status-bg         '(0.14 0.14 0.15 1.0)   ; Dark gray bar
      :status-edge       '(0.05 0.05 0.06 1.0)   ; Near-black border
      :status-chip-bg    '(0.14 0.14 0.15 1.0)   ; Same as bar
      :status-mode-bg    '(0.18 0.18 0.19 1.0)   ; Slightly lighter chip
      :status-chip-muted '(0.12 0.12 0.13 1.0)   ;
      :status-ui-bg      '(0.14 0.14 0.15 1.0)   ; No blue — match bar
      :status-ui-fg      '(0.58 0.58 0.6 1.0)   ;
      :status-mix-bg     '(0.14 0.14 0.15 1.0)   ;
      :status-mix-fg     '(0.58 0.58 0.6 1.0)   ;
      :status-dirty-bg   '(0.18 0.16 0.12 1.0)   ; Subtle warm for unsaved
      :status-dirty-fg   '(0.8 0.7 0.5 1.0)   ;
      :status-pos-bg     '(0.14 0.14 0.15 1.0)   ;
      :status-accent     '(0.58 0.58 0.6 1.0)   ; Gray accent, not blue
      
      ;; Tile borders
      :border-active   '(0.219 0.217 0.261 1.0)     ; Lighter gray for active tile
      :border-inactive '(0.234 0.229 0.267 1.0)    ; Match buffer background
      
      :list-selected-fg '(0.9 0.9 0.9 1.0)
      ;; Browser tree icons (solid colored silhouettes; the rail keeps white strokes)
      :list-icon-detail     '(0.12 0.13 0.14 1.0)   ; cutouts match the row bg
      :list-icon-folder     '(0.45 0.75 0.98 1.0)   ; Finder's light sky-blue folder
      :list-icon-instrument '(0.642 0.703 0.75 1.0)
      :list-icon-sample     '(0.11 0.86 0.31 1.0)
      :list-icon-kit        '(0.112 0.802 0.896 1.0)
      :list-icon-audio-fx   '(0.17 0.71 0.96 1.0)
      :list-icon-midi-fx    '(0.67 0.17 0.91 1.0)
      :list-icon-preset     '(0.96 0.79 0.1 1.0)
      :list-icon-lfo        '(0.89 0.15 0.53 1.0)
      :list-icon-misc       '(0.56 0.56 0.58 1.0)
      :tree-row-alt-bg '(0.18 0.186 0.22 1.0)   ; Subtle tree zebra stripe
      
      ;; Sequencer panels
      :fx-panel-bg       '(0.241 0.241 0.276 1.0)
      :fx-inner-panel-bg '(0.198 0.195 0.231 1.0)
      :fx-panel-selected-bg '(0.17 0.17 0.17 1.0)
      :fx-panel-header-bg '(0.303 0.303 0.332 1.0)
      :fx-panel-header-selected-bg '(0.77 1.0 0.972 1.0)
      :fx-panel-border   '(0.26 0.26 0.27 1.0)
      :instrument-panel-bg '(0.195 0.195 0.206 1.0)
      :instrument-control-bg '(0.04 0.04 0.045 1.0)
      :instrument-group-bg '(0.251 0.252 0.272 1.0)
      :instrument-group-selected-bg '(0.11 0.115 0.11 1.0)
      :mixer-strip-bg    '(0.231 0.231 0.264 1.0)
      :mixer-strip-selected-bg '(0.352 0.352 0.382 1.0)
      :mixer-strip-muted-bg '(0.095 0.095 0.1 1.0)
      :mixer-strip-border '(0.243 0.243 0.26 1.0)
      :mixer-strip-selected-border '(0.415 0.415 0.468 1.0)
      :mixer-control-bg  '(0.07 0.075 0.08 1.0)
      :mixer-label-bg    '(0.13 0.13 0.14 1.0)
      :mixer-label-muted-bg '(0.09 0.09 0.09 1.0)
      :button-primary-bg '(0.0 0.48 1.0 1.0)
      :button-primary-fg '(0.96 0.96 0.98 1.0)
      :button-secondary-bg '(0.22 0.23 0.25 1.0)
      :button-secondary-fg '(0.94 0.94 0.96 1.0)
      :button-ghost-bg   '(0.16 0.165 0.18 1.0)
      :button-ghost-fg   '(0.94 0.94 0.96 1.0)
      :button-danger-bg  '(1.0 0.23 0.19 1.0)
      :button-danger-fg  '(0.96 0.96 0.98 1.0)
      :button-border     '(0.43 0.43 0.46 0.82)
      :button-highlight  '(1.0 1.0 1.0 0.16)
      :button-shadow     '(0.0 0.0 0.0 0.22)
      :dropdown-bg       '(0.345 0.362 0.395 1.0)
      :dropdown-fg       '(0.94 0.94 0.96 1.0)
      :dropdown-ring     '(0.0 0.48 0.95 1.0)
      :dropdown-chevron  '(0.96 0.96 0.98 1.0)
      :dropdown-badge-bg '(0.0 0.48 0.95 1.0)
      :dropdown-menu-bg  '(0.16 0.165 0.18 1.0)
      :dropdown-menu-border '(0.56 0.56 0.58 1.0)
      :dropdown-hover-bg '(0.0 0.35 0.82 1.0)
      :dropdown-check    '(0.96 0.96 0.98 1.0)
      :dropdown-scrollbar '(1.0 1.0 1.0 0.25)
      
      ;; Widgets
      :widget-focus-bg      '(0.0 0.35 0.82 1.0) ; Selection blue
      :widget-label-fg      '(0.88 0.88 0.89 1.0)   ;
      :widget-slider-filled '(0.0 0.48 0.95 1.0)   ;
      :widget-slider-track  '(0.25 0.25 0.27 1.0)   ;
      :widget-slider-dot    '(0.36 0.36 0.38 1.0)   ;
      :widget-knob-filled   '(0.0 0.48 0.95 1.0)   ;
      :widget-knob-track    '(0.04 0.04 0.04 1.0)   ;
      :widget-knob-mod-dot  '(1.0 0.8 0.35 1.0)
      :sequencer-step-border          '(0.08 0.08 0.09 1.0)
      :sequencer-step-selected-border '(0.9 0.92 0.96 1.0)
      :sequencer-step-off-fill        '(0.211 0.211 0.211 1.0)
      :sequencer-step-off-fill-alt    '(0.332 0.347 0.363 1.0)
      ;:patcher-bg           '(0.08 0.08 0.08)
      :patcher-bg '(0.12 0.13 0.14 1.0)  ; Main rounded buffer surface
      :patcher-grid-minor   '(0.22 0.23 0.25 0.34)
      :patcher-grid-major   '(0.32 0.33 0.36 0.46)
      :patcher-text         '(0.88 0.88 0.89 1.0)
      :patcher-text-muted   '(0.62 0.63 0.66 1.0)
      :patcher-error        '(1.0 0.35 0.39 1.0)
      :patcher-cable        '(0.74 0.76 0.84 0.92)
      :patcher-feedback-cable '(1.0 0.62 0.12 0.88)
      :patcher-tensor-cable '(0.017 0.723 0.957 1.0)      ; Max mc cyan
      :patcher-tensor-cable-alt '(0.295 0.307 0.391 1.0)  ; Max mc slate
      :patcher-marquee-fill '(0.0 0.48 0.95 0.12)
      :patcher-marquee-border '(0.0 0.48 0.95 0.72)
      :patcher-node-bg      '(0.17 0.17 0.18 1.0)
      :patcher-node-border  '(0.32 0.32 0.39 1.0)
      :patcher-node-text    '(0.3 0.98 0.75 1.0)
      :patcher-node-tail-text '(0.92 0.92 0.94 1.0)
      :patcher-io-node-bg   '(0.17 0.17 0.18 1.0)
      :patcher-io-node-border '(0.36 0.36 0.39 1.0)
      :patcher-io-node-text '(0.2 0.78 0.35 1.0)
      :patcher-param-node-bg '(0.16 0.17 0.19 1.0)
      :patcher-param-node-border '(0.0 0.48 0.95 1.0)
      :patcher-param-node-text '(0.45 0.68 1.0 1.0)
      :patcher-macro-node-text '(0.82 0.62 1.0 1.0)
      :patcher-code-node-bg '(0.22 0.12 0.13 1.0)
      :patcher-code-node-border '(1.0 0.35 0.39 1.0)
      :patcher-code-node-text '(0.58 0.54 0.58 1.0)
      :patcher-node-hover-border '(0.58 0.58 0.62 1.0)
      :patcher-node-selected-border '(0.0 0.48 0.95 1.0)
      :patcher-port-input   '(1.0 0.8 0.0 1.0)
      :patcher-port-output  '(1.0 0.58 0.12 1.0)
      :patcher-edit-selection '(0.0 0.48 0.95 0.35)
      :patcher-edit-cursor  '(1.0 1.0 1.0 1.0)
      ;; Flat (Zed-style) completion menu, shared by the code editor and the
      ;; patcher node editor -- one `comp-*` palette drives both surfaces.
      :comp-unselected-bg '(0.15 0.15 0.16 1.0)
      :comp-selected-bg '(0.2 0.21 0.24 1.0)
      :comp-border '(0.23 0.24 0.25 1.0)
      :comp-fg '(0.3 0.98 0.75 1.0)
      :comp-selected-fg '(0.46 1.0 0.82 1.0)
      :comp-category-fg '(0.45 0.47 0.51 1.0)
      :comp-doc-bg '(0.09 0.09 0.11 1.0)
      :comp-doc-border '(0.23 0.24 0.25 1.0)
      :comp-doc-fg '(0.66 0.67 0.72 1.0)
      :comp-doc-title-fg '(0.46 1.0 0.82 1.0)
      ;; Port tooltips
      :patcher-tooltip-bg '(0.09 0.09 0.11 1.0)
      :patcher-tooltip-border '(0.18 0.19 0.21 1.0)
      :patcher-tooltip-text '(0.82 0.84 0.87 1.0)
      :patcher-node-tail-text-hover '(1.0 0.8 0.0 1.0)
      ;; Agentic bubbles (cmd+k). The card is drawn flat (AGENTIC_CARD_FLATNESS),
      ;; so unlike the node colours these land close to as authored. The card's
      ;; own alpha is max(border, bg), so dim its border in RGB rather than by
      ;; lowering alpha -- that constraint is the card only; box and chip
      ;; borders go through a shader that mixes alpha properly.
      :patcher-agentic-card-bg '(0.165 0.16 0.152 0.975)
      :patcher-agentic-card-border '(0.11 0.11 0.11 0.975)
      :patcher-agentic-card-border-active '(0.21 0.21 0.21 0.975)
      :patcher-agentic-card-error-bg '(0.2 0.12 0.12 0.975)
      :patcher-agentic-box-bg '(0.235 0.23 0.23 1.0)
      :patcher-agentic-box-border '(0.27 0.27 0.28 1.0)
      :patcher-agentic-header-text '(0.82 0.83 0.86 1.0)
      :patcher-agentic-body-text '(0.98 0.98 0.99 1.0)
      :patcher-agentic-placeholder-text '(0.78 0.79 0.72 1.0)
      :patcher-agentic-chip-bg '(0.52 0.53 0.56 0.42)
      :patcher-agentic-chip-border '(0.32 0.33 0.36 0.88)
      :patcher-agentic-chip-text '(0.82 0.83 0.86 1.0)
      :patcher-agentic-send-bg '(0.12 0.13 0.16 0.8)
      :patcher-agentic-send-glyph '(0.92 0.92 0.94 1.0)
      :patcher-agentic-spinner '(0.22 0.83 0.66 1.0)
      :patcher-back-button-bg '(0.14 0.14 0.15 1.0)
      :patcher-back-button-hover-bg '(0.16 0.2 0.28 1.0)
      :patcher-back-button-border '(0.36 0.36 0.39 1.0)
      :patcher-back-button-hover-border '(0.0 0.48 0.95 1.0)
      :patcher-back-button-text '(0.62 0.63 0.66 1.0)
      :patcher-back-button-hover-text '(0.88 0.93 1.0 1.0)
      :sampler-grid                   '(0.182 0.182 0.182 1.0)
      :timeline-ruler-bg              '(0.098 0.098 0.107 1.0)
      :clip-beat-shade                '(0.65 0.65 0.65 0.035)
      :clip-loop-bar                  '(0.997 0.584 0.098 1.0)
      :clip-flag                      '(0.641 0.641 0.703 1.0)
      :process-lane-accent            '(0.941 0.631 0.239 1.0)
      :process-map-arm-bg             '(0.502 0.341 0.122 1.0)
      :track-palette-0                '(0.0 0.0 0.0 0.0)
      :track-palette-1                '(0.0 0.0 0.0 0.0)
      :track-palette-2                '(0.0 0.0 0.0 0.0)
      :track-palette-3                '(0.0 0.0 0.0 0.0)
      :track-palette-4                '(0.0 0.0 0.0 0.0)
      :track-palette-5                '(0.0 0.0 0.0 0.0)
      :track-palette-6                '(0.0 0.0 0.0 0.0)
      :track-palette-7                '(0.0 0.0 0.0 0.0)
      :bright-red                     '(1.0 0.42 0.42 1.0)
      :bright-yellow                  '(0.831 1.0 0.251 1.0)
      :toast-bg                       '(0.11 0.114 0.129 1.0)
      :toast-fg                       '(0.847 0.863 0.91 1.0)
      :toast-border                   '(0.204 0.216 0.243 1.0)
      :toast-success                  '(0.298 0.878 0.447 1.0)
      :toast-error                    '(1.0 0.361 0.361 1.0)
      :dropdown-border                '(1.0 1.0 1.0 0.11)
      :dropdown-badge-border          '(1.0 1.0 1.0 0.161)
      :inspect-overlay-fill           '(0.18 0.549 1.0 0.18)
      :inspect-overlay-border         '(0.349 0.749 1.0 0.949)
      :widget-plock-accent            '(0.2 0.62 0.722 1.0)
      :widget-toggle-on               '(0.0 0.478 1.0 1.0)
      :widget-toggle-off              '(0.435 0.478 0.561 1.0)
      :widget-toggle-knob-on          '(1.0 1.0 1.0 1.0)
      :widget-toggle-knob-off         '(0.945 0.953 0.969 1.0)
      :patcher-alignment-guide        '(0.38 0.62 1.0 0.859)
      :sampler-control-bg             '(0.04 0.04 0.045 1.0)
      :instrument-control-contrast    '(0.91 0.91 0.918 1.0)
      :lego-header-bg                 '(0.0 0.0 0.0 0.0)
      :param-mod-bg                   '(0.031 0.2 0.349 0.941)
      :param-mod-border               '(0.18 0.478 0.949 0.839)
      :mod-panel-bg                   '(0.07 0.07 0.07 1.0)
      :modal-bg                       '(0.16 0.165 0.18 1.0)
      :modal-shadow                   '(0.0 0.0 0.0 0.302)
      :filterbank-heading             '(0.98 0.78 0.14 1.0)
      :curve-editor-grid              '(0.234 0.229 0.267 1.0)
      :curve-editor-bg                '(0.04 0.04 0.045 1.0)
      :curve-editor-fg                '(0.66 0.66 0.68 1.0)
      :track-name-muted-fg            '(0.4 0.4 0.4 0.6)
      :timeline-ruler-fg              '(0.56 0.56 0.58 1.0)
      :compressor-text                '(0.66 0.66 0.68 1.0)
      :transport-led-dim              '(0.48 0.48 0.5 1.0)
      :rack-cell-wash                 '(0.0 0.0 0.0 0.0)
      :rack-cell-fg                   '(0.85 0.85 0.85 1.0)
      :param-adsr-bg                  '(0.04 0.04 0.045 1.0)
      :clip-loop-bar-off              '(0.416 0.416 0.431 1.0)
      :clip-flag-unlooped             '(0.878 0.682 0.227 1.0)
      :clip-marker-strip-bg           '(0.0 0.0 0.0 0.22)
      :clip-marker-strip-border       '(0.0 0.0 0.0 0.549)
      )))

(another-dark-world-theme)
