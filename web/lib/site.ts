import type { Metadata } from "next";

export const SITE_URL = "https://macros.dev";
export const SITE_NAME = "Macros";
export const SITE_TAGLINE = "Emacs ideas, a modern engine";
export const SITE_TITLE = `${SITE_NAME} — ${SITE_TAGLINE}`;
export const SITE_DESCRIPTION =
  "GPU-rendered, Emacs-like code editor in Rust scripted in JIT-compiled R7RS Scheme, with native spreadsheets, prose, hex, terminal, and an MCP server.";
export const SITE_LONG_DESCRIPTION =
  "Macros is an Emacs-like, GPU-rendered application written in Rust and scripted in high-performance JIT-compiled R7RS Scheme. It ships with built-in native buffers for spreadsheets (CSV/TSV/.xlsx with 155 Excel-compatible functions), distraction-free prose writing, hex editing, and an embedded VT/ANSI terminal, plus Magit-style Git, Org mode, Evil (Vim) and Helix modal editing, LSP, DAP, a buffer multiplexer, text charts, and an MCP server for AI-assisted package and dashboard development.";
export const REPO_URL = "https://github.com/macros-app/macros";
export const DOWNLOAD_BASE = "https://downloads.macros.dev";
export const APP_VERSION = process.env.NEXT_PUBLIC_APP_VERSION || "0.1.0";

export type OgImage = {
  url: string;
  width: number;
  height: number;
  alt: string;
};

export const OG_IMAGE: OgImage = {
  url: "/og.png",
  width: 1200,
  height: 630,
  alt: "Macros — Emacs ideas, a modern engine. GPU-rendered code editor in Rust with JIT R7RS Scheme, native buffers, and AI text dashboards.",
};

export const DOCS_OG_IMAGE: OgImage = {
  url: "/og-docs.png",
  width: 1200,
  height: 630,
  alt: "Macros Documentation — Guides for native buffers, Emacs, Evil, and Helix keybindings, MCP server, and the R7RS Scheme API.",
};

/**
 * Resolve a site-relative path to its canonical https://macros.dev URL.
 * Respects `trailingSlash: true` for routes while leaving file paths
 * (paths whose final segment contains a dot, like `/llms.txt` or `/feed.xml`)
 * without a trailing slash.
 */
export function canonicalUrl(pathname: string): string {
  const clean = pathname.startsWith("/") ? pathname : `/${pathname}`;
  if (clean === "/") return `${SITE_URL}/`;
  const [pathOnly, hash] = clean.split("#");
  const lastSegment = pathOnly.split("/").filter(Boolean).pop() ?? "";
  const isFile = lastSegment.includes(".");
  const normalized = isFile
    ? pathOnly.replace(/\/+$/, "")
    : pathOnly.endsWith("/")
      ? pathOnly
      : `${pathOnly}/`;
  return `${SITE_URL}${normalized}${hash ? `#${hash}` : ""}`;
}

export type PageMetadataOptions = {
  title: string;
  description: string;
  pathname: string;
  type?: "website" | "article";
  publishedTime?: string;
  markdownAlternate?: string;
  image?: OgImage;
};

/**
 * Build consistent Next.js Metadata for inner pages so OpenGraph, Twitter, and
 * canonical URLs never fall back to the homepage's values.
 */
export function buildPageMetadata({
  title,
  description,
  pathname,
  type = "website",
  publishedTime,
  markdownAlternate,
  image = OG_IMAGE,
}: PageMetadataOptions): Metadata {
  const url = canonicalUrl(pathname);
  const fullTitle = `${title} — ${SITE_NAME}`;

  return {
    title,
    description,
    alternates: {
      canonical: url,
      types: {
        "application/rss+xml": `${SITE_URL}/feed.xml`,
        "text/markdown": canonicalUrl(markdownAlternate ?? "/llms.txt"),
      },
    },
    openGraph: {
      type,
      siteName: SITE_NAME,
      title: fullTitle,
      description,
      url,
      images: [image],
      ...(type === "article" && publishedTime ? { publishedTime } : {}),
    },
    twitter: {
      card: "summary_large_image",
      title: fullTitle,
      description,
      images: [image],
    },
  };
}

export type BreadcrumbItem = {
  name: string;
  pathname: string;
};

export function breadcrumbJsonLd(items: BreadcrumbItem[]) {
  return {
    "@context": "https://schema.org",
    "@type": "BreadcrumbList",
    itemListElement: items.map((item, idx) => ({
      "@type": "ListItem",
      position: idx + 1,
      name: item.name,
      item: canonicalUrl(item.pathname),
    })),
  };
}

export function organizationJsonLd() {
  return {
    "@context": "https://schema.org",
    "@type": "Organization",
    "@id": `${SITE_URL}/#organization`,
    name: SITE_NAME,
    url: `${SITE_URL}/`,
    logo: {
      "@type": "ImageObject",
      url: canonicalUrl("/brand/icon-512.png"),
      width: 512,
      height: 512,
    },
    sameAs: [REPO_URL],
  };
}

export function websiteJsonLd() {
  return {
    "@context": "https://schema.org",
    "@type": "WebSite",
    "@id": `${SITE_URL}/#website`,
    name: SITE_NAME,
    alternateName: SITE_TITLE,
    url: `${SITE_URL}/`,
    description: SITE_DESCRIPTION,
    inLanguage: "en-US",
    publisher: { "@id": `${SITE_URL}/#organization` },
  };
}

export function softwareApplicationJsonLd() {
  return {
    "@context": "https://schema.org",
    "@type": "SoftwareApplication",
    "@id": `${SITE_URL}/#software`,
    name: SITE_NAME,
    alternateName: "Macros Editor",
    description: SITE_LONG_DESCRIPTION,
    url: `${SITE_URL}/`,
    downloadUrl: canonicalUrl("/download"),
    softwareVersion: APP_VERSION,
    operatingSystem: "macOS, Windows, Linux",
    applicationCategory: "DeveloperApplication",
    applicationSubCategory: "Code Editor",
    softwareHelp: {
      "@type": "CreativeWork",
      url: canonicalUrl("/docs"),
    },
    screenshot: canonicalUrl("/og.png"),
    license: "https://opensource.org/licenses/MIT",
    isAccessibleForFree: true,
    offers: {
      "@type": "Offer",
      price: "0",
      priceCurrency: "USD",
    },
    publisher: { "@id": `${SITE_URL}/#organization` },
    sameAs: [REPO_URL],
    featureList: [
      "GPU-rendered native desktop application built in Rust on GPUI",
      "Embedded R7RS Scheme with 3-tier ARM64/x86-64 native JIT, bytecode VM, and built-in Scheme LSP",
      "Native spreadsheet buffer for CSV, TSV, and .xlsx files with 155 Excel-compatible functions",
      "Native distraction-free Markdown prose writer buffer with outline sidebar and Tree-sitter code blocks",
      "Native hex editor buffer with color-coded bytes, search, and live typed data inspector",
      "Embedded VT/ANSI terminal emulator (rustty) with Kitty graphics and shell integration",
      "Emacs default keybindings plus built-in Evil (Vim) and Helix modal editing",
      "Magit-style Git porcelain, Org mode, Helm pickers, Transient menus, Dired, LSP, and DAP debugger",
      "Built-in Model Context Protocol (MCP) server for AI-assisted package and text dashboard development",
      "Text plotting library for braille density curves, bar charts, sparklines, histograms, and heatmaps",
      "Remote SSH editing (TRAMP-style) and HTTPS/Tailscale buffer multiplexer",
    ],
  };
}
