---
title: Web browser (skim)
description: skim is the built-in text web browser — an HTML parser, a CSS engine and a character-cell layout engine written in Scheme, with tables, forms, inline images, history and bookmarks, and no JavaScript.
---

# Web browser (skim)

**skim** is a text web browser built into Macros. Think Emacs's `eww`, but it tries much harder to render pages the way a real browser lays them out. It is written entirely in Scheme and runs no JavaScript, by design.

<kbd>M-x skim</kbd> asks for a URL or search terms. Anything that isn't URL-shaped goes to the search engine. <kbd>M-x skim-browse-url</kbd> takes the URL as an argument, so you can call it from your own commands. The page opens in the `*skim*` buffer; press <kbd>?</kbd> there for a menu of every command.

![Hacker News rendered in skim: the ranked story list with vote counts and bylines laid out in columns.](/screenshots/skim-hn.png)

![Lobsters rendered in skim: stories with tags, bylines and comment counts.](/screenshots/skim-lobsters.png)

## What it renders

- **HTML.** An HTML5-ish parser with implied end tags (`<p>`, `<li>`, table parts), character references, and `<script>`/`<svg>` stripped.
- **CSS.** The cascade covers a user-agent sheet, `<style>`, linked stylesheets (fetched in the background, then the page re-renders) and `style=""`. It handles type, class, id and attribute selectors, the descendant, `>`, `+` and `~` combinators, `:not()`/`:is()`/`:where()`, `:first-child`, and `::before`/`::after` content, with specificity and `!important`. `@media` is evaluated against a nominal viewport, and custom properties work with `var()`.
- **Layout in character cells.** Block margins become blank lines and left margins and padding become indentation. `max-width` with `margin: auto` gives a centred column, short `float: left` boxes sit beside the content they float next to, and flex rows of short items stay on one line. Hidden content (`display:none`, `.sr-only` clip patterns, off-screen boxes) is skipped. Content that starts invisible and waits for a script to fade it in is shown, since skim never runs the script.
- **Text.** Paragraphs are word-wrapped and honour `white-space`. `text-align`, `text-transform`, bold, italic, underline, strike, inline code and author colours are applied. A colour is dropped when it doesn't have enough contrast against your editor theme.
- **Lists, tables, headings.** Lists get hanging markers (disc/circle/square, decimal/alpha/roman, `start`, `value`, `reversed`), and blockquotes get a bar. Tables use real column layout with colspan and rowspan: box-drawn when they hold data, borderless when they're page layout. `h1`–`h3` render at a larger line scale.
- **Images.** PNG, JPEG, GIF and WebP are downloaded in the background, cached on disk, and painted under their line. `data:` URIs, `srcset` and lazy `data-src` are supported.
- **Forms.** Text fields, textareas, checkboxes, radios, selects and buttons, submitted as GET or POST. <kbd>RET</kbd> on a search box asks for the text and submits.
- **Browsing.** History with back and forward (the cursor is restored), `#fragment` jumps, `rel=next`/`rel=prev`, reader mode, view source, bookmarks, downloads, and opening the page in the system browser.

## Keys

| Emacs | Evil / helix | Does |
|---|---|---|
| <kbd>RET</kbd> / click | <kbd>RET</kbd> | Follow the link, or edit or press the form field at point |
| <kbd>TAB</kbd> / <kbd>S-TAB</kbd> | same | Next / previous link or field |
| <kbd>l</kbd> / <kbd>r</kbd> | <kbd>H</kbd> / <kbd>L</kbd> | Back / forward |
| <kbd>G</kbd> / <kbd>o</kbd> | <kbd>o</kbd> | Open a URL or search |
| <kbd>e</kbd> | <kbd>O</kbd> | Edit the current URL |
| <kbd>g</kbd> | <kbd>r</kbd>, <kbd>g r</kbd> | Reload |
| <kbd>s</kbd> | | Web search |
| <kbd>n</kbd> / <kbd>p</kbd> | <kbd>] ]</kbd> / <kbd>[ [</kbd> | `rel=next` / `rel=prev` page |
| <kbd>u</kbd> | <kbd>g u</kbd> | Up one directory in the URL |
| <kbd>w</kbd> | <kbd>y y</kbd> | Copy the URL of the link at point (else the page) |
| <kbd>&</kbd> | | Open the page (or link) in the system browser |
| <kbd>d</kbd> | | Download the link at point to `~/Downloads` |
| <kbd>R</kbd> | | Reader mode (main content only) |
| <kbd>I</kbd> / <kbd>C</kbd> | | Toggle images / author CSS |
| <kbd>v</kbd> | | View source |
| <kbd>b</kbd> / <kbd>B</kbd> | <kbd>m</kbd> / <kbd>B</kbd> | Bookmark this page / open a bookmark |
| <kbd>h</kbd> | | History |
| <kbd>?</kbd> | <kbd>?</kbd> | Menu of every command |
| <kbd>q</kbd> | | Quit back to where skim was opened from |

Under evil and helix you also get <kbd>j</kbd>/<kbd>k</kbd>/<kbd>w</kbd>/<kbd>b</kbd>/<kbd>g g</kbd>/<kbd>G</kbd>/<kbd>C-d</kbd>/<kbd>C-u</kbd> for motion and <kbd>/</kbd> <kbd>n</kbd> <kbd>N</kbd> for search.

skim has no global key by default. To give it one, bind `skim` in your `init.scm`, for example `(evil-leader-set "m e" 'skim)`.

## Options

Every option is a string set with `set-option` in your `init.scm`. Booleans take `"on"` or `"off"`.

```scheme
(set-option "skim-width" "100")
(set-option "skim-palette" "light")
```

| Option | Default | Meaning |
|---|---|---|
| `skim-width` | `100` | Wrap width in columns |
| `skim-search-url` | `https://html.duckduckgo.com/html/?q=` | Search prefix |
| `skim-home` | (empty) | Text the `skim` prompt starts with |
| `skim-images` | `on` | Inline images |
| `skim-image-max-width` | `640` | Image width cap in px |
| `skim-max-images` | `60` | Images per page |
| `skim-css` | `on` | Honour author CSS at all |
| `skim-external-css` | `on` | Fetch `<link rel=stylesheet>` |
| `skim-css-colors` | `on` | Author colours (low-contrast ones are dropped) |
| `skim-palette` | `dark` | `dark` or `light`, to match your theme |
| `skim-viewport-width` | `1024` | Width in px that `@media` queries see |
| `skim-heading-scale` | `on` | Larger `h1`–`h3` lines |
| `skim-spacing-floor` | `on` | Keep a blank line around paragraphs even under CSS resets |
| `skim-user-agent` | Firefox-like | `User-Agent` header |

Bookmarks live in `<config>/skim/bookmarks`, and downloaded images in `<config>/skim/cache/`.

## Security

skim treats every page as untrusted and runs no page code: no JavaScript, no `eval`, no processes. On top of that:

- **Local files.** A web page can't read or open `file:` URLs, whether as a stylesheet, a link, a form target or a redirect. Only a local page, a URL you type, a bookmark or history leads to local files.
- **Downloads** are saved under `~/Downloads` with a sanitized name (no `../`, path separators, control or bidi characters, or leading dots), and only after you confirm.
- **Passwords** in forms are read masked and never enter minibuffer history. Other form fields use the normal prompt, so their text is kept in history like anything else you type there.
- **External opening** (<kbd>&</kbd>): `http`, `https` and `mailto` go to the system directly. Any other scheme asks first.
- **Referer.** Subresource requests send the full page URL only within the same origin, just the origin across sites, and nothing from https to http.
- **Displayed URLs** have bidi-override and control characters stripped.
- **Limits** keep a hostile page from freezing the editor: element nesting is capped at 128, HTML at 4 MB, and stylesheets at 2 MB each and 40 000 rules. Tables past 4 000 cells lay out as plain blocks, and images over 15 MB aren't shown.

## If you installed skim as a package

skim used to be a separate package. It is now bundled, so remove the `(package-install "https://github.com/macros-app/skim" …)` line from your `init.scm`; otherwise the old package loads over the built-in copy. Move any `'config` options to plain `set-option` calls. Your bookmarks and image cache stay where they are.
