import path from "node:path";
import { marked } from "marked";
import { readMarkdown } from "./markdown";

/* ── Navigation structure ──────────────────────────────────────────────────
   One entry per markdown file in content/docs/. The slug is the filename
   (without .md) and the URL is /docs/<slug>. The side rail, the docs overview
   page, and prev/next paging all read from this single structure — add a page
   by creating content/docs/<slug>.md and dropping a NavItem in the right
   group. */

export type NavItem = {
  slug: string;
  label: string;
  blurb: string;
};

export type NavGroup = {
  title: string;
  items: NavItem[];
};

export const NAV_GROUPS: NavGroup[] = [
  {
    title: "Getting Started",
    items: [
      { slug: "getting-started", label: "Getting started", blurb: "Install, first launch, the essential keys" },
      { slug: "configuration", label: "Configuration", blurb: "Settings window, init.scm, options, and config paths" },
      { slug: "example-config", label: "Example config", blurb: "A real, annotated evil + SPC-leader init.scm" },
      { slug: "minor-mode", label: "Minor modes", blurb: "Emacs-style define-minor-mode in Scheme" },
      { slug: "derived-mode", label: "Derived modes", blurb: "define-derived-mode + auto-mode-alist file association" },
      { slug: "mode-local", label: "Mode-local variables", blurb: "Per-mode variables with derived-child inheritance" },
      { slug: "updates", label: "Updates", blurb: "How Macros updates and how to disable auto-updating" },
      { slug: "keybindings", label: "Keybindings", blurb: "The default keymap and how to rebind" },
      { slug: "getting-help", label: "Getting help", blurb: "Discover commands from inside the editor" },
      { slug: "tutorial", label: "Tutorial", blurb: "Interactive in-editor tutorials for Emacs, evil, and helix (C-h t)" },
    ],
  },
  {
    title: "Editing",
    items: [
      { slug: "modal-editing", label: "Modal editing (evil)", blurb: "Vim-style motions, operators, text objects" },
      { slug: "helix", label: "Modal editing (helix)", blurb: "Selection-first motions, verbs, multiple selections" },
      { slug: "editing-commands", label: "Editing commands", blurb: "Kill/yank, region, rectangles, registers, multiple cursors, occur" },
      { slug: "completion", label: "Completion", blurb: "The corfu-style popup and CAPFs" },
      { slug: "snippets", label: "Snippets", blurb: "YASnippet-style templates with tab-stops" },
      { slug: "abbrev", label: "Abbreviations", blurb: "Emacs-style abbrevs: expand short words into longer text on demand" },
    ],
  },
  {
    title: "Code",
    items: [
      { slug: "lsp", label: "Language servers (LSP)", blurb: "Definitions, references, rename, code actions" },
      { slug: "diagnostics", label: "Diagnostics", blurb: "Flycheck-style errors and navigation" },
      { slug: "projects", label: "Projects & search", blurb: "Projectile + ripgrep find-file, grep, and perspectives" },
      { slug: "shell-and-compile", label: "Shell & compile", blurb: "M-!, M-|, compile, grep, next-error, the shell" },
      { slug: "terminal", label: "Terminal", blurb: "Embedded rustty VT/ANSI terminal with shell integration, hyperlinks, and search" },
    ],
  },
  {
    title: "Tools",
    items: [
      { slug: "server", label: "Edit server", blurb: "macros --client: open files in the running editor; use it as $EDITOR" },
      { slug: "multiplexer", label: "Buffer multiplexer", blurb: "Share all 5 buffer kinds over HTTPS + Tailscale with persistent pairing and headless mode" },
      { slug: "git", label: "Git (Magit)", blurb: "Stage, commit, branch, read diffs" },
      { slug: "ediff", label: "Ediff", blurb: "Diff files and merge hunks between buffers" },
      { slug: "dired", label: "Dired", blurb: "The directory editor / file manager" },
      { slug: "dired-sidebar", label: "Dired sidebar", blurb: "The bundled file-tree sidebar" },
      { slug: "remote-files", label: "Remote files (ssh)", blurb: "TRAMP-style /ssh:host:/path editing — find-file, save, dired over ssh" },
      { slug: "grid", label: "Grid (CSV & spreadsheets)", blurb: "CSV, TSV, and .xlsx as a spreadsheet; flip to raw text with one key" },
      { slug: "grid-formulas", label: "Grid formulas", blurb: "Excel-compatible formulas, 155 functions, and functions in Scheme" },
      { slug: "hex", label: "Hex editor", blurb: "Binary files as bytes: hex and text columns, search, inspector, byte-exact saves" },
      { slug: "skim", label: "Web browser (skim)", blurb: "A text web browser: real CSS layout, tables, forms, inline images, no JavaScript" },
      { slug: "feeds", label: "Feed reader (feeds)", blurb: "An elfeed-style RSS/Atom reader: filters, tags, read/unread state, background fetch" },
      { slug: "org-mode", label: "Org mode", blurb: "Headings, TODOs, agenda, tables, babel" },
      { slug: "helm", label: "Helm", blurb: "The selection / narrowing framework" },
    ],
  },
  {
    title: "Customization",
    items: [
      { slug: "scripting", label: "Scripting with Scheme", blurb: "Define commands, keymaps, and modes in R7RS Scheme" },
      { slug: "anvil", label: "Anvil REPL", blurb: "A SLIME-style Scheme REPL in an isolated, interruptible image — eval, macroexpand, doc, apropos" },
      { slug: "languages", label: "Languages & modes", blurb: "Tree-sitter highlighting and major modes" },
      { slug: "packages", label: "Packages", blurb: "Install and configure Scheme extensions in Settings → Plugins or init.scm" },
      { slug: "secrets", label: "Passwords & secrets", blurb: "One encrypted authinfo.gpg store for every package; Settings → Secrets & option references" },
      { slug: "mcp-server", label: "MCP server", blurb: "Let an AI assistant eval Scheme, send keys, and inspect buffers in the live editor" },
      { slug: "themes-and-faces", label: "Themes & faces", blurb: "Load themes, set faces, line numbers" },
      { slug: "plotting", label: "Text charts", blurb: "Sparklines, bars, line plots, shaded function and normal-distribution plots, histograms, heatmaps" },
      { slug: "rainbow-delimiters", label: "Rainbow & tree-sitter", blurb: "Depth-colored brackets via tree-sitter" },
    ],
  },
];

export const DOCS_DIR = path.join(process.cwd(), "content", "docs");

export type TocEntry = { id: string; text: string; depth: number };

export type Doc = {
  slug: string;
  title: string;
  description: string;
  html: string;
  toc: TocEntry[];
};

/** All known doc slugs, in nav order. */
export function allDocSlugs(): string[] {
  return NAV_GROUPS.flatMap((g) => g.items.map((i) => i.slug));
}

/** Flattened nav items, in nav order — used for prev/next paging. */
export function flatNav(): NavItem[] {
  return NAV_GROUPS.flatMap((g) => g.items);
}

export function navItem(slug: string): NavItem | undefined {
  return flatNav().find((i) => i.slug === slug);
}

function slugifyText(s: string): string {
  return s
    .toLowerCase()
    .replace(/`/g, "")
    .replace(/[^a-z0-9\s-]/g, "")
    .trim()
    .replace(/\s+/g, "-");
}

/** A slug generator that dedupes repeats (heading-1, heading-2, …). Two
 *  generators fed the same heading sequence produce identical ids, so the TOC
 *  pass and the render pass stay in sync. */
function makeSlugger() {
  const seen = new Map<string, number>();
  return (text: string) => {
    const base = slugifyText(text) || "section";
    const n = seen.get(base) ?? 0;
    seen.set(base, n + 1);
    return n === 0 ? base : `${base}-${n}`;
  };
}

/** Strip inline markdown/html to plain text for headings + the TOC. */
function plainText(md: string): string {
  return md
    .replace(/`([^`]*)`/g, "$1")
    .replace(/\*\*?([^*]*)\*\*?/g, "$1")
    .replace(/\[([^\]]*)\]\([^)]*\)/g, "$1")
    .replace(/<[^>]+>/g, "")
    .trim();
}

export function getDoc(slug: string): Doc | null {
  const md = readMarkdown(DOCS_DIR, slug);
  if (!md) return null;
  const { data, content } = md;
  const nav = navItem(slug);

  // Build the TOC (h2 + h3) and the matching heading id sequence.
  const toc: TocEntry[] = [];
  const tocSlugger = makeSlugger();
  for (const tok of marked.lexer(content)) {
    if (tok.type === "heading" && (tok.depth === 2 || tok.depth === 3)) {
      const text = plainText(tok.text);
      toc.push({ id: tocSlugger(text), text, depth: tok.depth });
    }
  }

  // Render, assigning the same ids to headings so anchors line up.
  const renderSlugger = makeSlugger();
  const renderer = new marked.Renderer();
  renderer.heading = function ({ text, tokens, depth }) {
    const inner = this.parser.parseInline(tokens);
    if (depth === 2 || depth === 3) {
      // Slug from the SAME source and the SAME heading subset (h2/h3 only) the
      // TOC pass uses, so the dedup counters, anchor ids and TOC hrefs line up.
      const id = renderSlugger(plainText(text));
      return `<h${depth} id="${id}" class="section-anchor">${inner}` +
        `<a href="#${id}" class="section-anchor-hash" aria-hidden="true" ` +
        `style="margin-left:8px;color:var(--accent);text-decoration:none;">#</a></h${depth}>`;
    }
    return `<h${depth}>${inner}</h${depth}>`;
  };

  const html = marked.parse(content, { renderer, gfm: true, async: false }) as string;

  return {
    slug,
    title: (data.title as string) || nav?.label || slug,
    description: (data.description as string) || nav?.blurb || "",
    html,
    toc,
  };
}
