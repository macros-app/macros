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
