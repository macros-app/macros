import type { Metadata } from "next";
import Link from "next/link";
import { Footer } from "./components/Footer";
import { JsonLd } from "./components/JsonLd";
import { DownloadButton } from "./_home/DownloadButton";
import { RotatingPhrase } from "./_home/RotatingPhrase";
import { NativeBuffersSection } from "./_home/NativeBuffersSection";
import { DashboardsSection } from "./_home/DashboardsSection";
import { SchemeSection } from "./_home/SchemeSection";
import { SITE_URL, softwareApplicationJsonLd } from "@/lib/site";
import s from "./_home/home.module.css";

export const metadata: Metadata = {
  alternates: {
    canonical: `${SITE_URL}/`,
    types: {
      "application/rss+xml": `${SITE_URL}/feed.xml`,
      "text/markdown": `${SITE_URL}/llms.txt`,
    },
  },
};

export default function Home() {
  return (
    <>
      <JsonLd data={softwareApplicationJsonLd()} />
      <main>
        {/* ── Hero (no top nav) ────────────────────────────────────── */}
        <section className={s.hero}>
          <div className={s.wrap}>
            <div className={s.heroMain}>
              <h1>
                A hackable text workspace.
                <br />
                <RotatingPhrase />
              </h1>
              <p className={s.heroLead}>
                Macros is an Emacs-inspired workspace built on a modern,
                GPU-rendered stack with native buffers for code, spreadsheets,
                prose, hex, and terminals. An integrated buffer multiplexer
                syncs every buffer live across machines over Tailscale or HTTPS,
                even from a headless daemon. A live-patchable plugin system and
                built-in MCP server let AI build interactive applications and
                dashboards right inside the editor, ready to share through Git.
              </p>
              <div className={s.actions}>
                <DownloadButton />
                <Link href="/docs" className="btn-secondary">
                  Read the docs
                </Link>
              </div>
            </div>
          </div>
        </section>

        {/* ── Section 1: Core Native Buffers + Emacs Experience ────── */}
        <NativeBuffersSection />

        {/* ── Section 2: Rich Text-Based Dashboards with AI ────────── */}
        <DashboardsSection />

        {/* ── Section 3: High-Performance R7RS Scheme ──────────────── */}
        <SchemeSection />

        {/* ── Open-Canvas Closing CTA ──────────────────────────────── */}
        <section className={s.closing} aria-labelledby="closing-title">
          <div className={`${s.wrap} ${s.closingInner}`}>
            <div>
              <h2 id="closing-title">Make the workspace yours.</h2>
              <p className={s.closingSub}>
                Free and open source. Signed builds for macOS, Linux, and Windows.
              </p>
            </div>
            <div className={s.actions}>
              <DownloadButton />
              <Link href="/docs/getting-started" className="btn-secondary">
                Get started
              </Link>
            </div>
          </div>
        </section>
      </main>

      <Footer />
    </>
  );
}
