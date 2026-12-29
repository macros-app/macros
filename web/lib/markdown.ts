import fs from "node:fs";
import path from "node:path";
import matter from "gray-matter";

export type MarkdownFile = {
  data: Record<string, unknown>;
  content: string;
};

/** Read and parse a `<dir>/<slug>.md` file with YAML front matter, or `null` if absent. */
export function readMarkdown(dir: string, slug: string): MarkdownFile | null {
  const file = path.join(dir, `${slug}.md`);
  if (!fs.existsSync(file)) return null;
  const { data, content } = matter(fs.readFileSync(file, "utf8"));
  return { data, content };
}

/**
 * Normalize internal site route links in rendered Markdown to match Next.js's
 * `trailingSlash: true` config (e.g. `/docs/grid` -> `/docs/grid/`,
 * `/docs/configuration#session-state` -> `/docs/configuration/#session-state`).
 * External URLs, hash-only links, and file paths with extensions are left untouched.
 */
export function normalizeInternalHref(href: string): string {
  if (!href.startsWith("/") || href.startsWith("//")) return href;
  const [pathAndQuery, hash] = href.split("#");
  const [pathname, query] = pathAndQuery.split("?");
  if (pathname === "/" || pathname.endsWith("/")) return href;
  const lastSegment = pathname.split("/").filter(Boolean).pop() ?? "";
  if (lastSegment.includes(".")) return href;
  const nextPath = `${pathname}/`;
  return `${nextPath}${query ? `?${query}` : ""}${hash ? `#${hash}` : ""}`;
}
