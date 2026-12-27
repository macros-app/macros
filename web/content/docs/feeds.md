---
title: Feed reader (feeds)
description: feeds is the built-in RSS/Atom reader, modelled on Emacs's elfeed — a search buffer of entries from all your feeds with elfeed's filter language, tags and read/unread state, a text view of each entry, and a database that persists across restarts.
---

# Feed reader (feeds)

**feeds** is an RSS and Atom reader built into Macros, modelled on Emacs's [elfeed](https://github.com/skeeto/elfeed) and written entirely in Scheme.

- **A search buffer** lists entries from all your feeds, newest first, filtered with elfeed's query language.
- **A show buffer** renders one entry as text, and <kbd>b</kbd> opens the real link in your browser.
- **A persistent database** keeps read/unread state, tags and content across restarts.
- **Fetching is asynchronous.** Feeds download on a worker thread, one at a time off a queue, so the editor never blocks. Progress shows in the search header (`fetching 2/3`).

![The *feeds-search* buffer: entries newest first, unread in bold, read ones dimmed, tags at the end of each line.](/screenshots/feeds-search.png)

## Setting up your feeds

List your feeds in the `"feeds"` option in your `init.scm`. It is a whitespace-separated string of `url` or `url|tag,tag` entries. The tags are applied automatically to new entries from that feed.

```scheme
(set-option "feeds"
            (string-append
             "https://lobste.rs/rss|dev "
             "https://hnrss.org/frontpage|hn "
             "https://xkcd.com/atom.xml"))
```

Then run <kbd>M-x feeds</kbd> and press <kbd>G</kbd> to fetch. Press <kbd>?</kbd> at any point for a menu of everything you can do in the current buffer.

feeds has no global key by default. To give it one, bind `feeds` in your `init.scm`, for example `(evil-leader-set "m f" 'feeds)`.

## The search buffer

| Key | Does |
|---|---|
| <kbd>RET</kbd> / click | Show the entry (marks it read) |
| <kbd>b</kbd> | Open the entry's link in the browser (marks it read) |
| <kbd>y</kbd> | Copy the entry's link to the clipboard |
| <kbd>r</kbd> / <kbd>u</kbd> | Mark read / unread, and move down |
| <kbd>A</kbd> | Mark every entry in the view read (asks first) |
| <kbd>+</kbd> / <kbd>-</kbd> | Add / remove a tag on the entry at point |
| <kbd>s</kbd> | Edit the filter |
| <kbd>c</kbd> | Reset the filter to the default |
| <kbd>g</kbd> | Refresh the view from the database |
| <kbd>G</kbd> | Fetch all feeds |
| <kbd>n</kbd> / <kbd>p</kbd> | Next / previous line |
| <kbd>?</kbd> | Menu of every command |
| <kbd>q</kbd> | Back to the buffer you opened `feeds` from |

Emacs motion works throughout: <kbd>C-n</kbd>/<kbd>C-p</kbd>, <kbd>C-v</kbd>/<kbd>M-v</kbd>, <kbd>M-&lt;</kbd>/<kbd>M-&gt;</kbd>, and <kbd>SPC</kbd> to page down.

Under evil and helix, <kbd>j</kbd>/<kbd>k</kbd>/<kbd>g g</kbd> move as usual. In the search buffer <kbd>G</kbd> still fetches, as in elfeed, so use <kbd>End</kbd> or <kbd>C-d</kbd> to reach the bottom. <kbd>g r</kbd> refreshes and <kbd>R</kbd> also fetches.

Unread entries are bold and read ones are dimmed. As in elfeed, marking an entry read dims its line but doesn't remove it from the view until the next refresh, even under the default `+unread` filter.

## The entry buffer

![The *feeds-entry* buffer: title, feed, date and tags, the link, then the entry rendered as text.](/screenshots/feeds-entry.png)

| Key | Does |
|---|---|
| <kbd>n</kbd> / <kbd>p</kbd> | Next / previous entry in the view |
| <kbd>b</kbd> | Open this entry's link in the browser |
| <kbd>y</kbd> | Copy this entry's link |
| <kbd>u</kbd> | Mark this entry unread again |
| <kbd>+</kbd> / <kbd>-</kbd> | Add / remove a tag |
| <kbd>?</kbd> | Menu of every command |
| <kbd>q</kbd> | Back to the search buffer |

Under evil and helix, <kbd>G</kbd> goes to the bottom here.

## Filters

A filter is a space-separated list of terms, all of which must hold:

| Term | Means |
|---|---|
| `+tag` | The entry must have `tag` |
| `-tag` | The entry must not have `tag` |
| `@2-weeks-ago` | Only entries newer than that age (`days`, `weeks`, `months`, `years`) |
| `#50` | Cap the list at 50 entries |
| `regex` | The title or feed title must match, ignoring case |
| `!regex` | The title or feed title must not match |

The default is `@6-months-ago +unread`.

## Options

| Option | Default | Meaning |
|---|---|---|
| `feeds` | (empty) | The feed list: `url` or `url\|tag,tag`, separated by whitespace |
| `feeds-filter` | `@6-months-ago +unread` | The filter the search buffer starts with |
| `feeds-db-file` | `~/.macros-feeds-db` | Database path (`~/` is expanded) |

## If you installed feeds as a package

feeds used to be a separate package. It is now bundled, so remove the `(package-install "https://github.com/macros-app/feeds" …)` line from your `init.scm`; otherwise the old package loads over the built-in copy. Move the options from its `'config` thunk to plain `set-option` calls. Your database stays where it is.

The package bound <kbd>C-c f</kbd> to `feeds`. The built-in copy doesn't, because <kbd>C-c f</kbd> toggles a fold.
