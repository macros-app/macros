import type { Metadata } from "next";
import Link from "next/link";
import { Footer } from "./components/Footer";
import { JsonLd } from "./components/JsonLd";
import { DownloadButton } from "./_home/DownloadButton";
import { RotatingPhrase } from "./_home/RotatingPhrase";
import { NativeBuffersSection } from "./_home/NativeBuffersSection";
import { DashboardsSection } from "./_home/DashboardsSection";
import { SchemeSection } from "./_home/SchemeSection";
import { FAQ_ITEMS, FaqSection } from "./_home/FaqSection";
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

const faqJsonLd = {
  "@context": "https://schema.org",
  "@type": "FAQPage",
  mainEntity: FAQ_ITEMS.map((item) => ({
    "@type": "Question",
    name: item.question,
    acceptedAnswer: {
      "@type": "Answer",
      text: item.answer,
    },
  })),
};

export default function Home() {
  return (
    <>
      <JsonLd data={[softwareApplicationJsonLd(), faqJsonLd]} />
      <main>
        {/* ── Hero (no top nav) ────────────────────────────────────── */}
        <section className={s.hero}>
          <div className={s.wrap}>
            <div className={s.heroMain}>
              <h1>
                An Emacs-like application.
                <br />
                <RotatingPhrase />
              </h1>
              <p className={s.heroLead}>
                Macros is an Emacs-like application built on a modern tech stack,
                with an enhanced GUI and new first-class buffers. It includes a
                plugin system and a rich MCP server so AI can take full advantage
                of the editor when building interactive dashboards. Plugins can be
                patched live and shared through public Git repositories.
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

        {/* ── Section 4: Frequently Asked Questions ────────────────── */}
        <FaqSection />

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
