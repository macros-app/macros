import path from "node:path";
import { marked } from "marked";
import { normalizeInternalHref, readMarkdown } from "./markdown";
import navGroupsData from "./docs-nav.json";

/* ── Navigation structure ──────────────────────────────────────────────────
   One entry per markdown file in content/docs/. The slug is the filename
   (without .md) and the URL is /docs/<slug>. The side rail, the docs overview
   page, prev/next paging, sitemap, and llms.txt all read from docs-nav.json —
   add a page by creating content/docs/<slug>.md and dropping a NavItem in
   web/lib/docs-nav.json. */

export type NavItem = {
  slug: string;
  label: string;
  blurb: string;
};

export type NavGroup = {
  title: string;
  items: NavItem[];
};

export const NAV_GROUPS: NavGroup[] = navGroupsData;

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
  const defaultLink = renderer.link.bind(renderer);
  renderer.link = function (token) {
    return defaultLink({ ...token, href: normalizeInternalHref(token.href) });
  };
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
