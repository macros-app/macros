#!/usr/bin/env node
//
// Generate GEO (Generative Engine Optimization) artifacts into `public/`:
//   - `public/llms.txt`          (llmstxt.org index of the site & docs)
//   - `public/llms-full.txt`     (complete Markdown documentation & blog corpus)
//   - `public/docs/<slug>.md`    (clean per-page Markdown mirror for every doc)
//   - `public/blog/<slug>.md`    (clean per-page Markdown mirror for every blog post)
//
// Runs before `next build` / `next dev` (see package.json) so these static
// assets land at the root of the static export (`out/`).

"use strict";

import {
  existsSync,
  mkdirSync,
  readdirSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import matter from "gray-matter";
import { resolveAppVersion } from "./read-cargo-version.mjs";

const __dirname = dirname(fileURLToPath(import.meta.url));
const webDir = resolve(__dirname, "..");
const repoRoot = resolve(webDir, "..");

const SITE_URL = "https://macros.dev";
const REPO_URL = "https://github.com/macros-app/macros";
const DOWNLOAD_BASE = (
  process.env.DOWNLOAD_BASE || "https://downloads.macros.dev"
).replace(/\/+$/, "");

const version = resolveAppVersion(repoRoot);
const navGroups = JSON.parse(
  readFileSync(join(webDir, "lib", "docs-nav.json"), "utf8"),
);

const docsDir = join(webDir, "content", "docs");
const blogDir = join(webDir, "content", "blog");
const publicDir = join(webDir, "public");
const publicDocsDir = join(publicDir, "docs");
const publicBlogDir = join(publicDir, "blog");

function readMd(dir, slug) {
  const file = join(dir, `${slug}.md`);
  if (!existsSync(file)) return null;
  const raw = readFileSync(file, "utf8");
  const { data, content } = matter(raw);
  const date =
    data.date instanceof Date
      ? data.date.toISOString().slice(0, 10)
      : String(data.date ?? "");
  return {
    slug,
    title: String(data.title || slug),
    description: String(data.description || ""),
    date,
    content: content.trim(),
  };
}

// Recreate `public/docs/` cleanly on each build so stale mirrors never linger.
rmSync(publicDocsDir, { recursive: true, force: true });
mkdirSync(publicDocsDir, { recursive: true });
mkdirSync(publicBlogDir, { recursive: true });

// Remove only previously generated `.md` files in `public/blog/` (keep images).
for (const entry of readdirSync(publicBlogDir)) {
  if (entry.endsWith(".md")) {
    rmSync(join(publicBlogDir, entry));
  }
}

const docs = [];
for (const group of navGroups) {
  for (const item of group.items) {
    const doc = readMd(docsDir, item.slug);
    if (!doc) continue;
    const htmlUrl = `${SITE_URL}/docs/${doc.slug}/`;
    const mdUrl = `${SITE_URL}/docs/${doc.slug}.md`;
    const mirror = [
      `<!-- Canonical: ${htmlUrl} -->`,
      `<!-- Source: ${mdUrl} -->`,
      "",
      doc.content,
      "",
    ].join("\n");
    writeFileSync(join(publicDocsDir, `${doc.slug}.md`), mirror, "utf8");
    docs.push({ ...doc, group: group.title, blurb: item.blurb, htmlUrl, mdUrl });
  }
}

const posts = existsSync(blogDir)
  ? readdirSync(blogDir)
      .filter((f) => f.endsWith(".md"))
      .map((f) => readMd(blogDir, f.slice(0, -3)))
      .filter(Boolean)
      .sort((a, b) => b.date.localeCompare(a.date))
  : [];

for (const post of posts) {
  const htmlUrl = `${SITE_URL}/blog/${post.slug}/`;
  const mdUrl = `${SITE_URL}/blog/${post.slug}.md`;
  const mirror = [
    `<!-- Canonical: ${htmlUrl} -->`,
    `<!-- Published: ${post.date} -->`,
    "",
    post.content,
    "",
  ].join("\n");
  writeFileSync(join(publicBlogDir, `${post.slug}.md`), mirror, "utf8");
  post.htmlUrl = htmlUrl;
  post.mdUrl = mdUrl;
}

// ── Build public/llms.txt (llmstxt.org format) ───────────────────────────
const llmsLines = [
  "# Macros",
  "",
  "> Macros is a free, MIT-licensed, GPU-rendered Emacs-like code editor written in Rust (GPUI) and scripted in an embedded, JIT-compiled R7RS Scheme. It combines native buffers for spreadsheets (CSV/TSV/.xlsx), distraction-free Markdown prose, hex editing, and an embedded VT/ANSI terminal with Emacs, Evil (Vim), and Helix keybindings, Magit-style Git, Org mode, LSP/DAP, text plotting, and a built-in Model Context Protocol (MCP) server for AI-assisted package and dashboard development.",
  "",
  `- Website: ${SITE_URL}/`,
  `- Download (v${version}): ${SITE_URL}/download/`,
  `- Source code (MIT): ${REPO_URL}`,
  `- Full documentation corpus: ${SITE_URL}/llms-full.txt`,
  `- RSS feed: ${SITE_URL}/feed.xml`,
  `- Sitemap: ${SITE_URL}/sitemap.xml`,
  "",
  "## Key Facts",
  "",
  "- **Language & UI**: Pure Rust desktop application rendered natively on the GPU via GPUI (no Electron or web runtime).",
  "- **Extension runtime**: Embedded R7RS Scheme with a 3-tier native ARM64/x86-64 JIT compiler, bytecode VM, NaN-boxed tracing GC, hygienic macros, continuations, exact numeric tower, and a built-in Scheme LSP.",
  "- **Core native buffers**: Code/text buffers, Spreadsheets (`grid-mode` for CSV/TSV/.xlsx with 155 Excel-compatible functions), Writer (`prose-mode` for Markdown), Hex editor (`hex-mode` for binary files), and Terminal (`term-mode`, embedded `rustty` VT/ANSI emulator with Kitty graphics and shell integration).",
  "- **Keybindings**: Standard Emacs bindings by default, plus built-in Evil (Vim) and Helix modal editing modes.",
  "- **Built-in Emacs tools**: Magit-style Git porcelain (`gitoxide`), Org mode (headings, TODOs, agenda, tables, Babel), Helm narrowing pickers, Transient command menus, Dired & Dired sidebar, Ediff, LSP, DAP debugger, TRAMP-style SSH remote editing, HTTPS/Tailscale buffer multiplexer, text web browser (`skim`), RSS/Atom feed reader (`feeds`), and encrypted `authinfo.gpg` secrets store.",
  "- **AI & MCP integration**: Built-in Streamable HTTP MCP server (`M-x mcp-server-start`) exposing `eval`, `buffer_text`, `list_buffers`, `messages`, `press_keys`, `describe`, `api`, and `apropos` so AI assistants like Claude Code can inspect live APIs, evaluate Scheme, and iterate on packages and text dashboards.",
  "- **Platforms**: Signed native builds for macOS (Apple Silicon, macOS 12+), Windows (x64, Windows 10/11), and Linux (x86_64 `.deb` / `.rpm`), plus source builds via `cargo run --release`.",
  "",
  "## Core Pages",
  "",
  `- [Home](${SITE_URL}/): Product overview, native buffers, AI text dashboards, R7RS Scheme runtime, and FAQ`,
  `- [Download](${SITE_URL}/download/): Signed macOS, Windows, and Linux builds for v${version} and source build instructions`,
  `- [Documentation index](${SITE_URL}/docs/): Complete table of contents for all ${docs.length} guides`,
  `- [Blog](${SITE_URL}/blog/): Articles on building packages, scripting, and AI workflows with Macros`,
  `- [Complete Markdown Corpus](${SITE_URL}/llms-full.txt): Single-file export of all documentation and blog posts`,
  "",
];

for (const group of navGroups) {
  llmsLines.push(`## Docs: ${group.title}`, "");
  for (const item of group.items) {
    const doc = docs.find((d) => d.slug === item.slug);
    if (!doc) continue;
    const summary = doc.description || item.blurb;
    llmsLines.push(`- [${doc.title}](${doc.mdUrl}): ${summary}`);
  }
  llmsLines.push("");
}

if (posts.length > 0) {
  llmsLines.push("## Blog", "");
  for (const post of posts) {
    llmsLines.push(
      `- [${post.title}](${post.mdUrl}) (${post.date}): ${post.description}`,
    );
  }
  llmsLines.push("");
}

writeFileSync(join(publicDir, "llms.txt"), llmsLines.join("\n"), "utf8");

// ── Build public/llms-full.txt ───────────────────────────────────────────
const fullSections = [
  "# Macros — Complete Documentation & Blog",
  "",
  `> Canonical site: ${SITE_URL}/`,
  `> Latest version: v${version}`,
  `> Source repository: ${REPO_URL}`,
  `> License: MIT`,
  "",
  "## Overview",
  "",
  "Macros is an Emacs-like, GPU-rendered desktop code editor and application platform written in Rust (GPUI) and scripted in JIT-compiled R7RS Scheme. It includes built-in native buffers for spreadsheets (CSV, TSV, .xlsx with 155 Excel-compatible functions), distraction-free Markdown prose writing (Writer), binary hex editing, and an embedded VT/ANSI terminal (rustty). It ships with Emacs, Evil (Vim), and Helix keybindings, Magit-style Git, Org mode, Helm, Transient menus, LSP, DAP, a text plotting library, and a built-in Model Context Protocol (MCP) server for AI-assisted package and dashboard development.",
  "",
  "## Downloads (v" + version + ")",
  "",
  `- macOS (Apple Silicon .zip): ${DOWNLOAD_BASE}/Macros-macos-aarch64-${version}.zip`,
  `- Windows (x64 .msi): ${DOWNLOAD_BASE}/Macros-windows-x86_64-${version}.msi`,
  `- Linux (x86_64 .deb): ${DOWNLOAD_BASE}/macros_${version}_amd64.deb`,
  `- Linux (x86_64 .rpm): ${DOWNLOAD_BASE}/macros-${version}-1.x86_64.rpm`,
  `- Build from source: \`git clone ${REPO_URL} && cd macros && cargo run --release\``,
  "",
];

for (const doc of docs) {
  fullSections.push(
    "---",
    "",
    `Source: ${doc.htmlUrl}`,
    `Markdown: ${doc.mdUrl}`,
    `Category: Docs / ${doc.group}`,
    "",
    doc.content,
    "",
  );
}

for (const post of posts) {
  fullSections.push(
    "---",
    "",
    `Source: ${post.htmlUrl}`,
    `Markdown: ${post.mdUrl}`,
    `Category: Blog`,
    `Published: ${post.date}`,
    "",
    post.content,
    "",
  );
}

writeFileSync(join(publicDir, "llms-full.txt"), fullSections.join("\n"), "utf8");

console.log(
  `gen-llms: wrote llms.txt, llms-full.txt, ${docs.length} doc mirrors, and ${posts.length} blog mirrors (v${version})`,
);
