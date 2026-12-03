;; ui/markdown-view.lisp -- markdown as widgets, for any panel that shows
;; prose: the *manual* and the agent pane.
;;
;; Rust parses the text (`parse-manual-source` -> the AST of
;; docs/manual-spec.md §4) and this module renders its general blocks:
;; headings, paragraphs, lists and code blocks. Prose flows as per-word
;; labels in a `wrap` container (`manual-wrap-runs` groups the words that
;; must stay glued); code sits in tinted chips.
;;
;; Every renderer takes `opts`, a dict:
;;   :size      body font size (default 13)
;;   :on-link   (fn target) for a clicked link; without it links are plain
;;   :on-action (fn form) for a clicked action link; without it, plain
;;   :other     (fn block) for blocks this module does not draw (the
;;              manual's menus and images); without it they are skipped
;;
;; A library module: import it from the panels that use it.
(module eseq.markdown-view)

(export render-markdown render-blocks render-inlines external-link? open-external)

(def body-size (opts)
  (let ((size (get opts :size)))
    (if size size 13)))

;; Code: the one coloured text, in the monospace face.
(def code-text (text opts)
  (label text :font-size (body-size opts) :color :blue :mono true :bg :transparent))

(def code-chip (text opts)
  (box :background-color :button-ghost-bg :corner-radius 3 :padding 0.08
    (code-text text opts)))

;; A web address, as opposed to a manual node or other relative target.
(def external-link? (target)
  (or (string-starts-with? target "https://") (string-starts-with? target "http://")))

;; Open a web address in the browser.
(def open-external (target)
  (host-command "open-url" (dict :url target)))

;; A link: underlined, clickable when `handler` is given. Text is fg or
;; dim throughout; only code is coloured.
(def link-label (text target handler opts)
  (if handler
    (label text :font-size (body-size opts) :color :fg :hover-color :dim :bg :transparent
      :underline true :on-click (lambda (event) (handler target)))
    (label text :font-size (body-size opts) :color :fg :bg :transparent :underline true)))

(def render-fragment (frag opts)
  (let ((kind (nth frag 0)) (text (nth frag 1)) (size (body-size opts)))
    (cond
      ((= kind 'code) (code-chip text opts))
      ((= kind 'link) (link-label text (nth frag 2) (get opts :on-link) opts))
      ((= kind 'action-link) (link-label text (nth frag 2) (get opts :on-action) opts))
      ((= kind 'b) (label text :font-size size :color :fg :bold true :bg :transparent))
      ((= kind 'em) (label text :font-size size :color :dim :bg :transparent))
      (else (label text :font-size size :color :fg :bg :transparent)))))

(def render-group (group opts)
  (if (= (len group) 1)
    (render-fragment (nth group 0) opts)
    (h-stack :gap 0
      (each (range 0 (len group)) |i| (render-fragment (nth group i) opts)))))

(def plain-span? (inlines)
  (and (= (len inlines) 1)
       (list? (nth inlines 0))
       (= (nth (nth inlines 0) 0) 'span)))

;; Prose: pure plain paragraphs render as a single wrapped label; paragraphs
;; with inline code, emphasis, or links flow as glued word groups in a wrap.
(def render-inlines (inlines opts)
  (if (plain-span? inlines)
    (label (nth (nth inlines 0) 1) :font-size (body-size opts) :color :fg :bg :transparent
      :width :fill :wrap true)
    (let ((groups (manual-wrap-runs inlines)))
      (wrap :width :fill :gap 0.35 :row-gap 0.12
        (each (range 0 (len groups)) |i| (render-group (nth groups i) opts))))))

;; Headings scale with the body size: 13 gives the manual's 24 / 17 / 15.
(def heading-size (head opts)
  (let ((size (body-size opts)))
    (cond
      ((= head 'h1) (round (* size 1.85)))
      ((= head 'h2) (round (* size 1.3)))
      (else (round (* size 1.15))))))

(def render-heading (block opts)
  (label (nth block 1) :font-size (heading-size (nth block 0) opts) :bg :transparent
    :width :fill :wrap true :color :fg :bold true))

;; Put a code block's text on the system clipboard.
(def copy-code (text)
  (if (clipboard-write text)
    (toast "Copied to clipboard")
    (toast "Could not reach the clipboard" :kind :error)))

;; A code block: a header row naming the language, with a copy button at its
;; right, over the code. The header is its own row so a long first line of
;; code never runs under the button.
(def render-code-block (block opts)
  (let ((code (nth block 2))
        (small (- (body-size opts) 2)))
    (let ((lines (string-split code "
")))
      (box :width :fill :background-color :button-ghost-bg :corner-radius 4 :padding 0.4
        (v-stack :width :fill :gap 0.05
          (h-stack :width :fill :gap 0.5
            (label (nth block 1) :font-size small :color :dim :bg :transparent)
            (box :flex 1)
            (label "copy" :font-size small :color :dim :hover-color :fg :bg :transparent
              :on-click (lambda (event) (copy-code code))))
          (each (range 0 (len lines)) |i|
            (code-text (nth lines i) opts)))))))

;; The marker is the first group of the item's own wrap container: a flexed
;; sibling would be measured at unbounded width and report a one-line height,
;; so wrapped items would overlap the next item.
(def render-list-item (marker item opts)
  (let ((groups (manual-wrap-runs (rest item))))
    (wrap :width :fill :gap 0.35 :row-gap 0.12
      (label marker :width 2 :font-size (body-size opts) :color :dim :bg :transparent)
      (each (range 0 (len groups)) |i| (render-group (nth groups i) opts)))))

(def render-list (block opts)
  (let ((items (rest block)) (ordered (= (nth block 0) 'ol)))
    (v-stack :width :fill :gap 0.15 :padding-left 0.5
      (each (range 0 (len items)) |i|
        (render-list-item (if ordered (str (+ i 1) ".") "•") (nth items i) opts)))))

(def render-block (block opts)
  (let ((head (nth block 0)) (other (get opts :other)))
    (cond
      ((or (= head 'h1) (= head 'h2) (= head 'h3)) (render-heading block opts))
      ((= head 'p) (render-inlines (rest block) opts))
      ((= head 'code-block) (render-code-block block opts))
      ((or (= head 'ul) (= head 'ol)) (render-list block opts))
      (other (other block))
      (else (box :height 0)))))

;; The blocks of a parsed page (its `rest`), stacked.
(def render-blocks (blocks opts)
  (v-stack :width :fill :gap (* 0.065 (body-size opts))
    (each (range 0 (len blocks)) |i| (render-block (nth blocks i) opts))))

;; Markdown text, parsed and rendered.
(def render-markdown (text opts)
  (render-blocks (rest (parse-manual-source text)) opts))
