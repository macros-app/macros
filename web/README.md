# macros-web

The static marketing + documentation site for **Macros**, served from
[macros.dev](https://macros.dev). Built with Next.js (App Router, static
export), TypeScript, and Tailwind v4. Package manager is **bun**. Hosted on
Cloudflare as static assets.

## Develop

```sh
bun install
bun run dev        # http://localhost:4001
```

## Build

```sh
bun run build      # static export → ./out
```

`next.config.ts` sets `output: "export"`, so `bun run build` emits a fully
static `out/` directory. The app version shown on the downloads page is read
at build time from the repo-root `Cargo.toml` (`[package].version`), or
overridden with the `APP_VERSION` env var.

## Deploy (Cloudflare)

Deploys are manual via the **Deploy Web (Cloudflare)** workflow
(`.forgejo/workflows/deploy-web.yml`, run on the Forgejo instance). It builds `out/` and uploads it with
Wrangler. Required repo secrets:

- `CLOUDFLARE_API_TOKEN`
- `CLOUDFLARE_ACCOUNT_ID`

`wrangler.jsonc` is assets-only (no Worker entrypoint) — `assets.directory`
points at `./out`. To deploy locally:

```sh
bun run build
bunx wrangler deploy            # or: bunx wrangler deploy --dry-run
```

## Content

### Documentation

Docs are markdown files in `content/docs/<slug>.md`, rendered by
`lib/docs.ts`. To add a page:

1. Create `content/docs/<slug>.md` with `title` / `description` frontmatter.
2. Add a `NavItem` to the right group in `lib/docs-nav.json`.

The side rail, the `/docs` overview, prev/next paging, static routes,
`sitemap.xml`, and `llms.txt` / `llms-full.txt` all read from
`lib/docs-nav.json`. `##`/`###` headings get anchor links and feed the
"On this page" table of contents automatically.

### Design

The site uses an adaptive "Paper & Ink" palette with automatic system
light/dark mode (plus a live Light/Dark toggle): warm-stone `#f3f3f1` in light
mode and deep ink `#121211` in dark mode, defined as CSS tokens in
`app/globals.css` and coordinated by `app/components/ThemeProvider.tsx`.

- **Homepage** — `app/page.tsx` composes the hero (`RotatingPhrase.tsx`,
  `DownloadButton.tsx`) and three interactive sections with light/dark
  screenshots: core native buffers (`NativeBuffersSection.tsx`), AI-crafted
  text dashboards (`DashboardsSection.tsx`), and the high-performance R7RS
  Scheme runtime (`SchemeSection.tsx`). Styles live in
  `app/_home/home.module.css`.
- **Plot font** — `app/fonts/plotFont.ts` loads the bundled `MacrosPlot` font
  for braille and block chart glyphs in code blocks.

### Screenshots

Editor screenshots live in `public/screenshots/`. Reference them from
markdown or components by their `/screenshots/...` path.

### Brand assets

Logo, wordmark, and icons live in `public/brand/` (copied from the repo's
`assets/brand/`). `wordmark.svg` uses a near-black fill for light
backgrounds; on the dark site use `wordmark-light.svg` instead.
