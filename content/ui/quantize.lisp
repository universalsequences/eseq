;; ui/quantize.lisp — post-record quantization settings & command-palette actions.
;;
;; Shared by the piano roll and the step sequencer: `Quantize` (Cmd+U) snaps
;; selected notes or steps (or all notes/steps when nothing is selected) to
;; `quantize-settings.grid` at `quantize-settings.amount`%, and
;; `Quantize Settings` (Shift+Cmd+U) configures both through the command
;; palette.
(module eseq.quantize)

(import eseq.kinds :refer (piano-roll selection))

(export quantize-settings
        quantize-grid-options
        quantize-grid-choices
        quantize-amount-choices
        quantize-summary
        set-quantize-settings!
        open-quantize-settings
        quantize-piano-roll
        quantize-steps
        quantize-track-steps
        quantize-all-track-steps
        quantize
        quantize-settings-command)

(def-kind quantize-settings
  :key ()
  :state ((grid "1/16")
          (amount 100)))

(def quantize-grid-options
  (list
    (dict :label "1/4"   :value "1/4"   :detail "quarter note")
    (dict :label "1/4T"  :value "1/4T"  :detail "quarter triplet")
    (dict :label "1/8"   :value "1/8"   :detail "eighth note")
    (dict :label "1/8T"  :value "1/8T"  :detail "eighth triplet")
    (dict :label "1/16"  :value "1/16"  :detail "sixteenth note")
    (dict :label "1/16T" :value "1/16T" :detail "sixteenth triplet")
    (dict :label "1/32"  :value "1/32"  :detail "thirty-second note")
    (dict :label "1/32T" :value "1/32T" :detail "thirty-second triplet")))

(def quantize-amount-options
  (list
    (dict :label "100%" :value 100 :detail "snap strictly to grid")
    (dict :label "80%"  :value 80  :detail "tighten firmly toward grid")
    (dict :label "75%"  :value 75  :detail "pull three-quarters to grid")
    (dict :label "60%"  :value 60  :detail "moderate tighten")
    (dict :label "50%"  :value 50  :detail "pull halfway to grid")
    (dict :label "25%"  :value 25  :detail "subtle pull toward grid")))

(def quantize-grid-choices ()
  (map |opt| (merge opt :checked (= (get opt :value) quantize-settings.grid))
       quantize-grid-options))

(def quantize-amount-choices (grid)
  (map |opt| (merge opt :checked (= (get opt :value) quantize-settings.amount))
       quantize-amount-options))

(def quantize-summary ()
  (if (< quantize-settings.amount 100)
    (str quantize-settings.grid " · " quantize-settings.amount "%")
    quantize-settings.grid))

(def set-quantize-settings! (grid amount)
  (set! quantize-settings.grid grid)
  (set! quantize-settings.amount amount)
  (status (str "Quantize settings: " (quantize-summary))))

(def open-quantize-settings ()
  (command-palette "eseq.quantize/quantize-settings-command"))

(def buffer-visible? (name)
  (> (len (filter (lambda (n) (= n name)) (visible-buffer-list))) 0))

(def piano-roll-selected-ids ()
  (map |n| n.item (filter |n| n.selected piano-roll.notes)))

;; Decide which surface `Quantize` (Cmd+U or palette) targets: the active
;; editor wins; from another panel (fx, mixer, transport), prefer whichever
;; surface currently has a selection, then a visible piano roll with notes,
;; else the step sequencer.
(def quantize-context ()
  (let ((buf (current-buffer-name)))
    (if (= buf "*piano-roll*")
      :piano-roll
      (if (= buf "*sequencer*")
        :steps
        (let ((pr-visible (buffer-visible? "*piano-roll*")))
          (if (and pr-visible (not (empty? (piano-roll-selected-ids))))
            :piano-roll
            (if (seq-has-selection?)
              :steps
              (if (and pr-visible (not (empty? piano-roll.notes)))
                :piano-roll
                :steps))))))))

(def quantize-piano-roll ()
  (if (empty? piano-roll.notes)
    (do (status "No notes to quantize") false)
    (let ((ids (piano-roll-selected-ids))
          (payload (dict :type :quantize-items
                         :grid quantize-settings.grid
                         :amount (/ quantize-settings.amount 100))))
      (seq-piano-roll-action
        (if (empty? ids) payload (merge payload :ids ids)))
      true)))

(def quantize-steps ()
  (let ((t selection.track))
    (if (not t)
      (do (status "No track selected") false)
      (do
        (host-command "quantize-steps"
          (dict :track t.index
                :grid quantize-settings.grid
                :amount (/ quantize-settings.amount 100)))
        true))))

(def quantize-track-steps (t steps)
  (when t
    (host-command "quantize-steps"
      (dict :track t.index
            :steps steps
            :grid quantize-settings.grid
            :amount (/ quantize-settings.amount 100)))
    true))

(def quantize-all-track-steps (t)
  (when t
    (host-command "quantize-steps"
      (dict :track t.index
            :all true
            :grid quantize-settings.grid
            :amount (/ quantize-settings.amount 100)))
    true))

(def quantize ()
  :doc "Quantize selected notes or steps to the quantize grid, or all notes/steps when nothing is selected."
  :command "Quantize"
  :group "Pattern"
  :shortcut "s-u"
  :current quantize-summary
  :pinned true
  (if (= (quantize-context) :piano-roll)
    (quantize-piano-roll)
    (quantize-steps)))

(def quantize-settings-command (division strength)
  :doc "Choose the quantize division and strength used by Quantize (Cmd+U)."
  :command "Quantize Settings"
  :group "Pattern"
  :shortcut "S-s-u"
  :current quantize-summary
  :choices (division quantize-grid-choices strength quantize-amount-choices)
  (set-quantize-settings! division strength))
