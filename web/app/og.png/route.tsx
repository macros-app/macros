import { renderSplitOgCard } from "@/lib/og";

/* Static homepage link-preview card (og:image / twitter:image), rendered once
   at build time into out/og.png. */

export const dynamic = "force-static";

export function GET() {
  return renderSplitOgCard({
    domainLabel: "macros.dev",
    headline: ["Emacs ideas.", "A modern engine."],
    subtitle:
      "GPU-rendered in Rust and scripted in JIT-compiled R7RS Scheme, with native buffers and an MCP server.",
    tags: ["Spreadsheets", "Writer", "Hex", "Terminal", "AI Dashboards", "MCP"],
    screenshotPath: "public/screenshots/home-dashboard-plots-light.png",
  });
}
