;; Deterministic visual capture fixture for the Synth Explorer (`alez/explorer`)
;; showing a populated 4-basin Synplant-style SDF timbral garden with tendrils,
;; glowing buds, selected reticle, morph bridge, blend mode pill, and role brushes.
(capture-project
  (track :instrument "Synths/Digi Syn"))

(import alez.explorer.kind :refer (explorer-panel-with))

(effect-buffer "*explorer-capture*"
  (let ((fake-self (dict :id 1
                         :morph-active 1
                         :morph-ax 0.20 :morph-ay -0.14
                         :morph-bx -0.26 :morph-by -0.22
                         :morph-t 0.42))
        (fake-ex (dict :status "ready"
                       :status-message "20 buds · best 0.83 dB band / 0.243 MR"
                       :instrument-name "Digi Syn"
                       :target-name "TR-808 Kick 1"
                       :blend-target-name "Metallic Snare"
                       :drop-mode "blend"
                       :search-mode "recreate"
                       :pitch-hz 47.0
                       :start-hz 291.0
                       :decay-ms 640.0
                       :selected-idx 0
                       :selected-label "50/50 Hybrid · gen 10"
                       :node-count 20
                       :nodes-x (list  0.20  0.34  0.48  0.28  0.60
                                      -0.26 -0.44 -0.34 -0.62 -0.52
                                      -0.22 -0.36 -0.16 -0.54 -0.40
                                       0.24  0.40  0.32  0.56  0.66)
                       :nodes-y (list -0.14 -0.28 -0.18 -0.42 -0.36
                                      -0.22 -0.14 -0.40 -0.28 -0.50
                                       0.24  0.40  0.52  0.34  0.62
                                       0.22  0.36  0.52  0.24  0.48)
                       :nodes-fit (list 0.96 0.84 0.72 0.68 0.50
                                        0.91 0.78 0.66 0.52 0.40
                                        0.85 0.70 0.58 0.48 0.36
                                        0.80 0.64 0.54 0.44 0.32)
                       :nodes-basin (list 0 0 0 0 0
                                          1 1 1 1 1
                                          2 2 2 2 2
                                          3 3 3 3 3)
                       :nodes-parent (list -1 0 1 0 1
                                           -1 5 5 6 7
                                           -1 10 11 10 11
                                           -1 15 16 15 16)
                       :map-mode "pitch"
                       :locked-params (list "master_vol")
                       :focus-params (list "filter_cutoff" "filter_res")
                       :pitch-params (list "osc1_transpose" "osc1_detune" "pitch_env_amt")
                       :decay-params (list "amp_decay" "amp_release")
                       :error "")))
    (explorer-panel-with fake-self fake-ex fake-ex)))
