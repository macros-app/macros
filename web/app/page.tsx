import Link from "next/link";
import { Footer } from "./components/Footer";
import { DownloadButton } from "./_home/DownloadButton";
import { RotatingPhrase } from "./_home/RotatingPhrase";
import { CapabilitiesWorkbench } from "./_home/CapabilitiesWorkbench";
import { GridWipe } from "./_home/GridWipe";
import s from "./_home/home.module.css";

export default function Home() {
  return (
    <>
      <main>
        {/* ── Hero (no top nav) ────────────────────────────────────── */}
        <section className={s.hero}>
          <div className={`${s.wrap} ${s.heroGrid}`}>
            <div className={s.heroMain}>
              <h1>
                Emacs ideas.
                <br />
                <RotatingPhrase />
              </h1>
              <div className={s.actions}>
                <DownloadButton />
                <Link href="/docs" className="btn-secondary">
                  Read the docs
                </Link>
              </div>
            </div>
            <div className={s.accentPanel} aria-hidden="true" />
          </div>
        </section>

        {/* ── Capabilities Split + Live Editor ─────────────────────── */}
        <CapabilitiesWorkbench />

        {/* ── Interactive Grid ↔ Raw CSV Wipe ──────────────────────── */}
        <GridWipe />

        {/* ── Open-Canvas Closing CTA ──────────────────────────────── */}
        <section className={s.closing} aria-labelledby="closing-title">
          <div className={`${s.wrap} ${s.closingInner}`}>
            <div>
              <h2 id="closing-title">Make the editor yours.</h2>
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
