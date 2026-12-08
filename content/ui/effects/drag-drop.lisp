;; Drag/drop handlers for adding, inserting, and moving effects.
(module eseq.effects.drag-drop)

(export drop-existing-effect
        drop-on-effect)


(def drop-library-effect (payload target)
  (let ((kind (get payload :kind))
        (name (get payload :name))
        (chain (get target :chain))
        (track (get target :track))
        (bus (get target :bus))
        (slot (get target :slot)))
    (if (= chain "append")
      (if (and (not (= bus nil)) (>= bus 0))
        (if (= kind "builtin-audio-effect")
          (host-command "add-builtin-bus-effect" (dict :bus bus :name name))
          (if (= kind "custom-audio-effect")
            (host-command "add-bus-effect" (dict :bus bus :name name))
            (status "Drop an audio effect on a bus")))
        (if (= kind "builtin-audio-effect")
          (host-command "add-builtin-effect-to-track" (dict :track track :name name))
          (if (= kind "custom-audio-effect")
            (host-command "add-effect-to-track" (dict :track track :name name))
            (if (= kind "midi-effect")
              (host-command "add-midi-fx-to-track" (dict :track track :name name))
              (status "Drop an audio or MIDI effect")))))
      (if (and (= chain "audio") (= kind "builtin-audio-effect"))
        (host-command "insert-builtin-effect-before-slot" (dict :track track :slot slot :name name))
        (if (and (= chain "audio") (= kind "custom-audio-effect"))
          (host-command "insert-effect-before-slot" (dict :track track :slot slot :name name))
          (if (and (= chain "rack")
                   (or (= kind "builtin-audio-effect") (= kind "custom-audio-effect")))
            (host-command "insert-rack-slot-effect-before-slot"
              (dict :track track
                    :rack-slot (get target :rack-slot)
                    :slot slot
                    :name name
                    :builtin (= kind "builtin-audio-effect")))
          (if (and (= chain "midi") (= kind "midi-effect"))
            (host-command "insert-midi-fx-before-slot" (dict :track track :slot slot :name name))
            (if (and (= chain "bus") (= kind "builtin-audio-effect"))
              (host-command "insert-builtin-bus-effect-before-slot" (dict :bus bus :slot slot :name name))
              (if (and (= chain "bus") (= kind "custom-audio-effect"))
                (host-command "insert-bus-effect-before-slot" (dict :bus bus :slot slot :name name))
                  (status "That effect type does not belong in this chain"))))))))))

(def drop-existing-effect (payload target)
  (let ((kind (get payload :kind))
        (source-chain (get payload :chain))
        (source-track (get payload :track))
        (source-slot (get payload :slot))
        (target-chain (get target :chain))
        (target-track (get target :track))
        (source-bus (get payload :bus))
        (target-bus (get target :bus))
        (target-slot (get target :slot))
        (target-rack-slot (get target :rack-slot))
        (target-is-bus (or (= target-chain "bus")
                           (and (= target-chain "append")
                                (not (= target-bus nil))
                                (>= target-bus 0))))
        (target-is-track (or (= target-chain "audio")
                             (and (= target-chain "append")
                                  (or (= target-bus nil) (< target-bus 0))
                                  (= target-rack-slot nil)))))
    (cond
      ;; Track audio effect -> track audio chain (same or different track).
      ((and (= kind "audio-effect-instance") (= source-chain "audio") target-is-track)
       (host-command "move-effect-slot"
         (dict :source-track source-track :source-slot source-slot
               :target-track target-track :target-slot target-slot
               :position target-chain)))
      ;; Track audio effect -> bus or group effect chain.
      ((and (= kind "audio-effect-instance") (= source-chain "audio") target-is-bus)
       (host-command "move-track-effect-to-bus"
         (dict :source-track source-track :source-slot source-slot
               :target-bus target-bus :target-slot target-slot
               :position target-chain)))
      ;; Bus/group effect -> bus or group effect chain (same or different bus/group).
      ((and (= kind "bus-effect-instance") (= source-chain "bus") target-is-bus)
       (host-command "move-bus-effect-slot"
         (dict :source-bus source-bus :target-bus target-bus :bus target-bus
               :source-slot source-slot :target-slot target-slot
               :position target-chain)))
      ;; Bus/group effect -> track audio effect chain.
      ((and (= kind "bus-effect-instance") (= source-chain "bus") target-is-track)
       (host-command "move-bus-effect-to-track"
         (dict :source-bus source-bus :source-slot source-slot
               :target-track target-track :target-slot target-slot
               :position target-chain)))
      ;; MIDI FX -> track MIDI chain (same or different track).
      ((and (= kind "midi-effect-instance") (= source-chain "midi")
            (or (= target-chain "midi")
                (and (= target-chain "append")
                     (or (= target-bus nil) (< target-bus 0))
                     (= target-rack-slot nil))))
       (host-command "move-midi-fx-slot"
         (dict :source-track source-track :source-slot source-slot
               :target-track target-track :target-slot target-slot
               :position target-chain)))
      ((and (= kind "midi-effect-instance") (= source-chain "midi") target-is-bus)
       (status "MIDI FX cannot be moved onto a bus or group"))
      ;; Rack-slot effect reorder within the same rack slot.
      ((and (= kind "rack-effect-instance") (= source-chain "rack")
            (or (= target-chain "rack") (= target-chain "append"))
            (= source-track target-track)
            (= (get payload :rack-slot) target-rack-slot))
       (host-command "move-rack-slot-effect"
         (dict :track target-track
               :rack-slot target-rack-slot
               :source-slot source-slot
               :target-slot target-slot
               :position target-chain)))
      ;; Track audio effect -> one of its own track's rack slots.
      ((and (= kind "audio-effect-instance") (= source-chain "audio")
            (or (= target-chain "rack") (= target-chain "append"))
            (not (= target-rack-slot nil))
            (>= target-rack-slot 0)
            (= source-track target-track))
       (host-command "move-track-effect-to-rack-slot"
         (dict :track target-track
               :rack-slot target-rack-slot
               :source-slot source-slot
               :target-slot target-slot
               :position target-chain)))
      (else
       (status "Move effects within audio, MIDI, bus/group, or rack-slot chains")))))

(def drop-on-effect (event)
  (let ((payload (get event :payload))
        (target (get event :target)))
    (let ((kind (get payload :kind)))
      (if (or (= kind "audio-effect-instance")
              (= kind "midi-effect-instance")
              (= kind "bus-effect-instance")
              (= kind "rack-effect-instance"))
        (drop-existing-effect payload target)
        (drop-library-effect payload target)))))
