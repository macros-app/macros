import { resolve } from "node:path";
import type { NextConfig } from "next";
import { resolveAppVersion } from "./scripts/read-cargo-version.mjs";

// App version source of truth (shared with `scripts/gen-version.mjs`), read at
// build time and inlined as `process.env.NEXT_PUBLIC_APP_VERSION`.
const nextConfig: NextConfig = {
  // Pure static export: `next build` emits an `out/` directory of HTML/CSS/JS
  // that Cloudflare serves directly (no Worker runtime, no SSR). The deploy
  // workflow uploads `out/` as Worker static assets.
  output: "export",
  trailingSlash: true,
  images: {
    // next/image's optimizer needs a server; static export has none.
    unoptimized: true,
  },
  env: {
    NEXT_PUBLIC_APP_VERSION: resolveAppVersion(resolve(process.cwd(), "..")),
  },
};

export default nextConfig;
