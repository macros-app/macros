"use client";

import Link from "next/link";
import { useTheme, ThemeToggle } from "../components/ThemeProvider";
import s from "./home.module.css";

const SCHEME_FEATURES = [
  {
    title: "3-tier native JIT & bytecode VM",
    meta: "ARM64 · x86-64",
    body: "A zero-dependency Rust runtime with a register bytecode VM, baseline and optimizing native JIT compilers, and a NaN-boxed tracing GC so dashboards and plots stay fast.",
  },
  {
    title: "Complete R7RS core",
    meta: "macros · TCO · call/cc",
    body: "Write clean, expressive tools with hygienic syntax-rules macros, proper tail-call optimization, exact numeric tower arithmetic, and first-class continuations.",
  },
  {
    title: "Live evaluation & built-in Scheme LSP",
    meta: "init.scm · 0 ms reload",
    body: "Evaluate any expression in place to reshape a running dashboard, mode, or keymap right away, with built-in hover docs, completions, and diagnostics.",
  },
];

export function SchemeSection() {
  const { theme } = useTheme();
  const src =
    theme === "dark"
      ? "/screenshots/home-scheme-dark.png"
      : "/screenshots/home-scheme-light.png";

  return (
    <section
      id="scheme"
      className={s.section}
      aria-labelledby="scheme-title"
    >
      <div className={s.wrap}>
        <div className={s.sectionHeader}>
          <div className={s.kicker}>03 · High-performance R7RS Scheme</div>
          <h2 id="scheme-title">
            Every dashboard runs on a JIT-compiled Scheme.
          </h2>
          <p className={s.sectionLead}>
            Dashboards, text plots, Transient menus, Helm sources, and major modes
            are all built on top of Macros&apos;s own high-performance R7RS Scheme.
            You get Emacs-level hackability without legacy runtime bottlenecks.
          </p>
        </div>

        <div className={s.workbenchGrid}>
          <div>
            <div className={s.featureList}>
              {SCHEME_FEATURES.map((feat) => (
                <div key={feat.title} className={s.featureRow}>
                  <div className={s.capHead}>
                    <span className={s.featureTitle}>{feat.title}</span>
                    <span className={s.capMeta}>{feat.meta}</span>
                  </div>
                  <p className={s.featureBody}>{feat.body}</p>
                </div>
              ))}
            </div>

            <div className={s.metricStrip}>
              <div>
                <div className={s.metricVal}>3-tier JIT</div>
                <div className={s.metricLbl}>ARM64 &amp; x86-64 native codegen</div>
              </div>
              <div>
                <div className={s.metricVal}>R7RS</div>
                <div className={s.metricLbl}>Hygienic macros &amp; exact math</div>
              </div>
              <div>
                <div className={s.metricVal}>Live eval</div>
                <div className={s.metricLbl}>Built-in Scheme LSP &amp; hot reload</div>
              </div>
            </div>

            <div className={s.docLinks}>
              <Link href="/docs/scripting" className={s.docPill}>
                Scheme scripting guide →
              </Link>
              <Link href="/docs/example-config" className={s.docPill}>
                Example init.scm
              </Link>
            </div>
          </div>

          <div className={s.shotSticky}>
            <div className={s.shotBleed}>
              <div className={s.shotFrame}>
                <img
                  key={src}
                  src={src}
                  alt="Macros editing scheme/plot.scm in R7RS Scheme with built-in LSP and live evaluation in the echo area."
                  width={900}
                  height={641}
                  className={s.shotImg}
                />
              </div>
              <div className={s.shotFooter}>
                <span>scheme/plot.scm · built-in Scheme LSP &amp; live evaluation</span>
                <ThemeToggle />
              </div>
            </div>
          </div>
        </div>
      </div>
    </section>
  );
}
