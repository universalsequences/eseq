;; ui/instance-frame.lisp — The chrome around every kind instance's view
;; (docs/rig-spec.md §10).
;;
;; A project-owned sequencer (density, jaki, a graph kind…) plays in a scene
;; unless the scene switches it off, per bank (§6, eseq.bank-power). The
;; view itself carries no power header: the Packages tab shows the state
;; ("project · Off in bank C") and its context menu switches it.
;;
;; Registered at load with (set-instance-view-frame! instance-view-frame):
;; the VM then renders every instance view as (instance-view-frame view
;; self).

(module eseq.instance-frame)
(import eseq.kinds :refer (banks instance-row set-instance-parked!))
(import eseq.scene-banks :refer (scene-viewed-bank scene-viewed-bank-label))
(import eseq.bank-power :refer (instance-bank-state))

(export instance-view-frame
        instance-frame-shown?
        instance-viewed-state
        instance-power-menu-label
        set-instance-in-viewed-bank!
        toggle-instance-in-viewed-bank!)

;; Whether `row` (a project.instances row) shows its bank state: a
;; project-owned instance in a project with more than one bank, or one some
;; scene switches off (the way back on is always visible).
(def instance-frame-shown? (row)
  (and row
       (= (get row :owner-rack) nil)
       (or (> (len (banks)) 1)
           (> (len (get row :parked-banks)) 0)
           (> (len (get row :mixed-banks)) 0))))

;; Instance id in the viewed bank: :on, :off or :mixed.
(def instance-viewed-state (id)
  (instance-bank-state id (scene-viewed-bank)))

;; The context-menu entry: "Turn off in bank C" while it plays in any scene
;; of the viewed bank, "Turn on in bank C" while every scene has it off.
(def instance-power-menu-label (id)
  (str "Turn " (if (= (instance-viewed-state id) :off) "on" "off")
       " in bank " (scene-viewed-bank-label)))

;; Switch instance id on (`on` true) or off in every scene of the viewed bank.
(def set-instance-in-viewed-bank! (id on)
  (set-instance-parked! id (scene-viewed-bank) (not on)))

;; The power toggle: on or mixed turns the whole bank off; off turns it on.
(def toggle-instance-in-viewed-bank! (id)
  (set-instance-in-viewed-bank! id (= (instance-viewed-state id) :off)))

;; Every instance view renders through here (see the header).
(def instance-view-frame (view self)
  (box :width :fill :height :fill :padding 0 :v-align :start
    (view self)))

(set-instance-view-frame! instance-view-frame)
