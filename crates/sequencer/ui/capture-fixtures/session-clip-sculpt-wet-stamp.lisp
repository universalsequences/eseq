;; Session audio clip sculpting + Wet-Stamp Paste-Mix capture fixture
;; (docs/audio-clip-sculpting-spec.md §6.3-§6.4): opens a session audio clip
;; in Clip View, reverses a slice, copies a slice from a second clip, enters
;; Wet-Stamp Paste-Mix staging, and expands the Edits drawer.

(capture-project
  (track :audio :name "Vocal")
  (track :audio :name "Break"))

(def capture-after-sync ()
  (let ((vocal-path (seq-factory-path "impulses/prepared/king-tubby.wav"))
        (break-path (seq-factory-path "impulses/prepared/park-g10r.wav")))
    (let ((vocal (audio-clip-create 0 vocal-path :name "Vocal Loop" :scene 0))
          (brk (audio-clip-create 1 break-path :name "Break Hit" :scene 0)))
      (audio-clip-preload vocal-path)
      (audio-clip-preload break-path)
      (audio-clip-set! 0 vocal :sample-bpm 120 :warp :beats :decay 0.65 :loop (list 0 48000) :looping true)
      (audio-clip-select! 1 brk)
      (host-command "audio-clip-copy-slice" (dict :track 1 :id brk :start 0.0 :end 0.25))
      (audio-clip-select! 0 vocal)
      (host-command "audio-clip-reverse-range" (dict :track 0 :id vocal :start 0.1 :end 0.35 :edge "micro-fade"))
      (host-command "audio-clip-stamp-begin" (dict :track 0 :id vocal :at 0.45 :overwrite false))
      (eseq.audio-clip/set-edits-folded! false)
      (eseq.sequencer/select-track-for-edit (eseq.kinds/track 0))
      (eseq.seq-panels/seq-open-piano-roll-bottom-for-track 0))))
