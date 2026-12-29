import { renderSplitOgCard } from "@/lib/og";

/* Static global documentation link-preview card (og:image / twitter:image)
   shared across /docs/ and every /docs/[slug]/ route, rendered once at build
   time into out/og-docs.png. */

export const dynamic = "force-static";

export function GET() {
  return renderSplitOgCard({
    badge: "DOCS",
    domainLabel: "macros.dev/docs",
    headline: ["Macros", "Documentation."],
    subtitle:
      "Guides for native buffers, Emacs/Evil/Helix keys, MCP server, and the JIT R7RS Scheme API.",
    tags: ["Getting Started", "Editing", "Code", "Tools", "Scheme API", "MCP"],
    screenshotPath: "public/screenshots/home-scheme-light.png",
  });
}
