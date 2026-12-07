;; Mixer Group Resample target-slot pick mode capture fixture
;; (docs/audio-clip-sculpting-spec.md §7.2): two audio tracks grouped together,
;; with Resample into Clip pick mode active showing the top banner and
;; highlighted valid audio clip slot targets.

(capture-project
  (track :audio :name "Vocal")
  (track :audio :name "Break"))

(def capture-after-sync ()
  (do
    (audio-clip-create 0 (seq-factory-path "impulses/prepared/king-tubby.wav") :name "Vocal Loop" :scene 0)
    (audio-clip-create 1 (seq-factory-path "impulses/prepared/park-g10r.wav") :name "Break Loop" :scene 0)
    (host-command "group-tracks" (dict :name "Burial Bus" :tracks (list 0 1)))
    (eseq.mixer/start-group-resample-pick! (dict :gid 1 :name "Burial Bus"))))
