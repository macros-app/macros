"use client";

import { useState } from "react";
import { useTheme, ThemeToggle } from "../components/ThemeProvider";
import s from "./home.module.css";

type CapKey = "scheme" | "terminal" | "magit" | "org" | "modal" | "charts" | "hex";

type Cap = {
  key: CapKey;
  title: string;
  meta: string;
  body: string;
  caption: string;
  lightSrc: string;
  darkSrc: string;
  alt: string;
};

const CAPS: Cap[] = [
  {
    key: "scheme",
    title: "R7RS Scheme + JIT",
    meta: "init.scm",
    body: "Every command, mode, and keymap is live R7RS Scheme running on a zero-dependency bytecode VM with a native ARM64/x86-64 JIT. Evaluate any expression in place and watch the running editor update immediately.",
    caption: "scheme/plot.scm · built-in Scheme LSP",
    lightSrc: "/screenshots/home-scheme-light.png",
    darkSrc: "/screenshots/home-scheme-dark.png",
    alt: "Macros editing scheme/plot.scm in R7RS Scheme with built-in LSP and live evaluation in the echo area.",
  },
  {
    key: "terminal",
    title: "First-class terminal",
    meta: "VT / ANSI",
    body: "A fast embedded terminal in any split with shell integration, scrollback search, Kitty graphics, and coding agent awareness.",
    caption: "*term* · embedded VT/ANSI terminal",
    lightSrc: "/screenshots/home-terminal-light.png",
    darkSrc: "/screenshots/home-terminal-dark.png",
    alt: "Macros embedded terminal running git log inside a buffer with auto-named titlebar tab.",
  },
  {
    key: "magit",
    title: "Magit git porcelain",
    meta: "gitoxide",
    body: "Stage individual lines or hunks, commit, branch, and inspect blame inside structured buffers without leaving the keyboard.",
    caption: "*magit* · gitoxide status & inline diff",
    lightSrc: "/screenshots/home-magit-light.png",
    darkSrc: "/screenshots/home-magit-dark.png",
    alt: "Macros Magit status buffer showing branch state and an expanded inline diff.",
  },
  {
    key: "org",
    title: "Org mode",
    meta: "org.scm",
    body: "Outlines, TODO workflows, schedules, agenda views, aligned tables, and executable Babel blocks written in Scheme.",
    caption: "release.org · headings, TODOs, deadlines & tables",
    lightSrc: "/screenshots/home-org-light.png",
    darkSrc: "/screenshots/home-org-dark.png",
    alt: "Macros Org mode buffer showing TODO and DONE headings, progress cookies, deadlines, checkboxes, and a table.",
  },
  {
    key: "modal",
    title: "Emacs, evil & helix",
    meta: "LSP · DAP",
    body: "Use Emacs chords, Vim-style evil, or selection-first Helix — alongside built-in language servers and a gutter debugger.",
    caption: "src/textplot.rs · Rust with evil modal editing",
    lightSrc: "/screenshots/home-modal-light.png",
    darkSrc: "/screenshots/home-modal-dark.png",
    alt: "Macros editing Rust code in src/textplot.rs with syntax highlighting, folding, and modal editing.",
  },
  {
    key: "charts",
    title: "Text charts",
    meta: "plot.scm",
    body: "Sparklines, histograms, braille line plots, and heatmaps made of ordinary text — usable inside Org files, dashboards, or the REPL.",
    caption: "*plot* · braille normal curve drawn as text",
    lightSrc: "/screenshots/home-charts-light.png",
    darkSrc: "/screenshots/home-charts-dark.png",
    alt: "Macros *plot* buffer displaying a shaded normal distribution curve rendered from braille characters.",
  },
  {
    key: "hex",
    title: "Hex editor",
    meta: "hex.scm",
    body: "Binary files open as color-coded hex and ASCII columns with byte-pattern search, overwrite or insert editing, and a live data inspector.",
    caption: "icon-256.png · color-coded bytes & data inspector",
    lightSrc: "/screenshots/home-hex-light.png",
    darkSrc: "/screenshots/home-hex-dark.png",
    alt: "Macros hex editor displaying a PNG file with color-coded bytes, ASCII column, matched IHDR chunk header, and live data inspector.",
  },
];

export function CapabilitiesWorkbench() {
  const [activeKey, setActiveKey] = useState<CapKey>("scheme");
  const { theme } = useTheme();

  const active = CAPS.find((c) => c.key === activeKey) ?? CAPS[0];
  const src = theme === "dark" ? active.darkSrc : active.lightSrc;

  return (
    <section className={s.workbench} aria-label="Editor capabilities">
      <div className={`${s.wrap} ${s.workbenchGrid}`}>
        <div className={s.capList} role="tablist" aria-label="Capabilities">
          {CAPS.map((cap) => {
            const isActive = cap.key === activeKey;
            return (
              <button
                key={cap.key}
                type="button"
                role="tab"
                aria-selected={isActive}
                className={`${s.capRow} ${isActive ? s.capRowActive : ""}`}
                onClick={() => setActiveKey(cap.key)}
              >
                <div className={s.capHead}>
                  <span className={s.capTitle}>{cap.title}</span>
                  <span className={s.capMeta}>{cap.meta}</span>
                </div>
                <p className={s.capBody}>{cap.body}</p>
              </button>
            );
          })}
        </div>

        <div className={s.shotSticky}>
          <div className={s.shotBleed}>
            <div className={s.shotFrame}>
              <img
                key={src}
                src={src}
                alt={active.alt}
                width={900}
                height={641}
                className={s.shotImg}
              />
            </div>
            <div className={s.shotFooter}>
              <span>{active.caption}</span>
              <ThemeToggle />
            </div>
          </div>
        </div>
      </div>
    </section>
  );
}
