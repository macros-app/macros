;; requires: core markdown

;; prose.scm — key bindings, templates, and demo for Prose / Writer buffers
;; (`prose-mode` / `writer-mode`).
;;
;; A prose buffer renders a Markdown document on a dedicated typographic GPUI
;; surface (`ProseElement`) with a ghosty top formatting toolbar and quiet
;; bottom word-count ghost text, while keeping the real UTF-8 Markdown rope as
;; its single source of truth. That means Emacs, Evil, and Helix motions,
;; editing, undo-tree, spell-mode, search, and saving all work natively — and
;; `C-c C-t` flips instantaneously between the typeset page and raw Markdown.
;;
;; Opening one:
;;   - M-x prose-mode (or M-x writer-mode) on any Markdown/text buffer.
;;   - C-c C-t inside any Markdown buffer toggles prose view on/off.
;;   - M-x prose-find-file-prompt opens a file directly in prose mode.
;;   - M-x prose-new-post / M-x prose-new-chapter create starter drafts.
;;   - M-x prose-demo opens an interactive showcase buffer.
;;
;; --- Scripting ---------------------------------------------------------------
;; Reads: (prose-buffer?) (prose-word-count) (prose-char-count)
;;        (prose-sentence-count) (prose-paragraph-count) (prose-reading-minutes)
;;        (prose-word-goal) (prose-focus-mode) (prose-lens) (prose-typewriter?)
;;        (prose-outline?) (prose-margin-notes?) (prose-toolbar?)
;;        (prose-book-indent?) (prose-font-size) (prose-column-width)
;;        (prose-headings) → list of (level title start-byte section-words)
;; Writes: (prose-set-font "Georgia") (prose-set-font-size 18)
;;         (prose-set-column-width 700) (prose-set-focus "sentence")
;;         (prose-set-lens "rhythm") (prose-set-word-goal 1000)
;;         (prose-set-book-indent #t) (prose-goto-heading 0)
;;         (prose-find-file "post.md")
;; Hook: prose-mode-hook runs once when a buffer enters prose mode.

;; --- Register Rust commands for M-x -----------------------------------------

(register-command 'prose-mode)
(register-command 'writer-mode)
(register-command 'new-prose-buffer)
(register-command 'prose-toggle-view)
(register-command 'prose-toggle-outline)
(register-command 'prose-toggle-margin-notes)
(register-command 'prose-toggle-toolbar)
(register-command 'prose-toggle-typewriter)
(register-command 'prose-cycle-focus)
(register-command 'prose-cycle-lens)
(register-command 'prose-toggle-book-indent)
(register-command 'prose-toggle-frontmatter)
(register-command 'prose-next-heading)
(register-command 'prose-prev-heading)
(register-command 'prose-font-larger)
(register-command 'prose-font-smaller)
(register-command 'prose-font-reset)
(register-command 'prose-heading-1)
(register-command 'prose-heading-2)
(register-command 'prose-heading-3)
(register-command 'prose-bold)
(register-command 'prose-italic)
(register-command 'prose-strike)
(register-command 'prose-code)
(register-command 'prose-link)
(register-command 'prose-insert-image)
(register-command 'prose-bullet-list)
(register-command 'prose-ordered-list)
(register-command 'prose-task-list)
(register-command 'prose-blockquote)
(register-command 'prose-code-block)
(register-command 'prose-scene-break)
(register-command 'prose-footnote)

;; --- Extra formatting helper -------------------------------------------------

(define-command (prose-editorial-note)
  (if (buffer-read-only?)
      (message "Buffer is read-only")
      (let ((p (point)))
        (insert "<!--  -->")
        (goto-char (+ p 5)))))

;; --- Prompts -----------------------------------------------------------------

(define-command (prose-find-file-prompt)
  (read-file-name "Find file in prose mode: " 'prose-find-file))

(define-command (prose-insert-image-prompt)
  (read-file-name "Insert image: " 'prose-insert-image-file))

(define-command (prose-set-word-goal-prompt)
  (read-string "Word goal (0 to clear): " 'prose--apply-word-goal))

(define (prose--apply-word-goal s)
  (let ((n (string->number s)))
    (if (and n (>= n 0))
        (prose-set-word-goal (exact n))
        (message "Word goal must be a non-negative integer"))))

(define-command (prose-set-font-prompt)
  (read-string "Prose font family (empty for default serif): " 'prose-set-font))

(define-command (prose-set-column-width-prompt)
  (read-string "Column width in px (420–1200, default 680): " 'prose--apply-column-width))

(define (prose--apply-column-width s)
  (let ((n (string->number s)))
    (if n
        (prose-set-column-width n)
        (message "Column width must be a number"))))

;; --- Starter templates & interactive demo -----------------------------------

(define-command (prose-new-post)
  (read-string "Blog post title: " 'prose--create-post))

(define (prose--create-post title)
  (let* ((t (if (equal? title "") "Untitled Post" title))
         (buf-name (string-append "*" t "*"))
         (today (current-time "%Y-%m-%d"))
         (body (string-append
                 "---\n"
                 "title: " t "\n"
                 "date: " today "\n"
                 "draft: true\n"
                 "tags: [essay]\n"
                 "summary: A short subtitle or deck for this post.\n"
                 "---\n\n"
                 "# " t "\n\n"
                 "Start writing here...\n")))
    (prose-open-buffer buf-name body)
    (end-of-buffer)
    (prose-set-word-goal 800)))

(define-command (prose-new-chapter)
  (read-string "Chapter title: " 'prose--create-chapter))

(define (prose--create-chapter title)
  (let* ((t (if (equal? title "") "Chapter One" title))
         (buf-name (string-append "*" t "*"))
         (body (string-append
                 "# " t "\n\n"
                 "The rain had stopped an hour before the ferry reached the breakwater.\n\n"
                 "\"We're late,\" she said, leaning against the salt-crusted rail.\n")))
    (prose-open-buffer buf-name body)
    (end-of-buffer)
    (prose-set-book-indent #t)
    (prose-set-word-goal 1500)))

(define-command (prose-demo)
  (prose-open-buffer "*Prose Demo*"
    (string-append
      "---\n"
      "title: Notes on Writing Inside a Code Editor\n"
      "date: 2026-12-29\n"
      "draft: true\n"
      "tags: [writing, craft, macros, typography]\n"
      "summary: Blog posts, technical essays, and chapter drafts on a native GPUI prose surface.\n"
      "---\n\n"
      "# Notes on Writing Inside a Code Editor\n\n"
      "Most text editors treat every file like a grid of monospace tokens. That works wonderfully for code, where column alignment matters. For prose, however, **line geometry** fights against reading rhythm[^1].\n\n"
      "<!-- Try the ghost formatting bar at the top, or press C-c C-l to cycle Dialogue, Rhythm, and Echo lenses. -->\n\n"
      "## Technical Posts Feel Native\n\n"
      "When you write a blog post about systems programming, you shouldn't have to leave your prose flow just to check a snippet. Inline formatting like *italics*, **bold**, ~~revisions~~, `inline_code`, and [hyperlinks](https://macros.dev) stays clean until your cursor enters the span—and fenced blocks keep real Tree-sitter highlighting:\n\n"
      "```rust\n"
      "pub fn reading_minutes(words: usize) -> usize {\n"
      "    if words == 0 { 0 } else { words.div_ceil(238) }\n"
      "}\n"
      "```\n\n"
      "> Good writing software disappears while you draft, then gives you sharp optical instruments when you revise.\n\n"
      "Quick checklist to try right here:\n\n"
      "- [x] Press `C-c C-t` to flip instantaneously to raw Markdown and back\n"
      "- [x] Press `C-c C-f` to cycle **Focus Mode** (sentence / paragraph dimming)\n"
      "- [ ] Press `C-c C-l` to cycle **Craft Lenses** (Dialogue, Rhythm, Echo)\n"
      "- [ ] Press `C-c C-i` to toggle book-style first-line paragraph indents\n"
      "- [ ] Press `C-c C-b` to toggle the ghost formatting toolbar\n\n"
      "* * *\n\n"
      "## Chapter Excerpt: The Harbor at Low Tide\n\n"
      "The lantern on the pier swung once in the wind. It was very quiet. The quiet harbor held its breath as the tide slipped out over the dark pilings, leaving behind wet ropes and the faint metallic smell of salt and rust that always lingered after a November storm.\n\n"
      "\"You brought the notebook,\" Mara said without turning around.\n\n"
      "\"I always bring it,\" he answered. \"Half the story disappears if you wait until morning.\"\n\n"
      "<!-- Notice how Dialogue Lens (C-c C-l) dims narration so you can read Mara's dialogue straight through, and Echo Lens flags 'very' and repeated 'quiet'. -->\n\n"
      "She smiled, tucked her collar up against the mist, and stepped onto the narrow wooden gangway[^2].\n\n"
      "[^1]: Tufte-style sidenotes appear automatically in the right margin when the pane is wide enough, while staying standard Markdown footnotes on disk.\n\n"
      "[^2]: Click any heading in the left Outline rail—or press `C-c [` and `C-c ]`—to jump between sections.\n"))
  (prose-set-word-goal 400)
  (message "Prose Demo ready — C-c C-t (raw), C-c C-f (focus), C-c C-l (lenses), C-c C-b (toolbar)"))

;; --- Keymaps -----------------------------------------------------------------

(define-keys "prose-mode"
  '(("ctrl-c ctrl-t" prose-toggle-view)
    ("ctrl-c ctrl-o" prose-toggle-outline)
    ("ctrl-c ctrl-n" prose-toggle-margin-notes)
    ("ctrl-c ctrl-b" prose-toggle-toolbar)
    ("ctrl-c ctrl-z" prose-toggle-typewriter)
    ("ctrl-c ctrl-f" prose-cycle-focus)
    ("ctrl-c ctrl-l" prose-cycle-lens)
    ("ctrl-c ctrl-i" prose-toggle-book-indent)
    ("ctrl-c ctrl-m" prose-toggle-frontmatter)
    ("ctrl-c ctrl-g" prose-set-word-goal-prompt)
    ("ctrl-c ]" prose-next-heading)
    ("ctrl-c [" prose-prev-heading)
    ("ctrl-c 1" prose-heading-1)
    ("ctrl-c 2" prose-heading-2)
    ("ctrl-c 3" prose-heading-3)
    ("ctrl-c b" prose-bold)
    ("ctrl-c i" prose-italic)
    ("ctrl-c s" prose-strike)
    ("ctrl-c c" prose-code)
    ("ctrl-c k" prose-link)
    ("ctrl-c p" prose-insert-image-prompt)
    ("ctrl-c u" prose-bullet-list)
    ("ctrl-c o" prose-ordered-list)
    ("ctrl-c x" prose-task-list)
    ("ctrl-c q" prose-blockquote)
    ("ctrl-c f" prose-code-block)
    ("ctrl-c n" prose-footnote)
    ("ctrl-c *" prose-scene-break)
    ("ctrl-c ;" prose-editorial-note)
    ("ctrl-c +" prose-font-larger)
    ("ctrl-c -" prose-font-smaller)
    ("ctrl-c 0" prose-font-reset)))

;; Toggle straight into prose mode from any Markdown buffer (or any raw buffer
;; toggled out of prose mode) with C-c C-t!
(define-key "markdown" "ctrl-c ctrl-t" 'prose-toggle-view)
(define-key "prose-text-mode" "ctrl-c ctrl-t" 'prose-toggle-view)

;; Evil / Helix normal-mode conveniences on top of standard Vim/Helix motions.
;; `g l` is Helix's core goto-line-end motion, so bind `prose-cycle-lens` on
;; `g L` under Helix instead of shadowing `g l`.
(define (prose-bind-modal km)
  (define-keys km
    '(("] ]" prose-next-heading)
      ("[ [" prose-prev-heading)
      ("g o" prose-toggle-outline)
      ("g b" prose-toggle-toolbar)
      ("g f" prose-cycle-focus))))

(prose-bind-modal "evil-normal:prose-mode")
(define-key "evil-normal:prose-mode" "g l" 'prose-cycle-lens)
(prose-bind-modal "helix-normal:prose-mode")
(define-key "helix-normal:prose-mode" "g shift-l" 'prose-cycle-lens)
