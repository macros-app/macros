"use client";

import { useRef, useState } from "react";
import Link from "next/link";
import { useTheme, ThemeToggle } from "../components/ThemeProvider";
import s from "./home.module.css";

type BufferKey = "spreadsheets" | "writer" | "hex" | "terminal";

type WipeConfig = {
  leftLabel: string;
  rightLabel: string;
  ariaLabel: string;
  keyHint: string;
  rawLightSrc: string;
  rawDarkSrc: string;
  rawAlt: string;
  overAlt: string;
};

type NativeBuffer = {
  key: BufferKey;
  title: string;
  meta: string;
  body: string;
  caption: string;
  lightSrc: string;
  darkSrc: string;
  alt: string;
  docHref?: string;
  docLabel?: string;
  wipe?: WipeConfig;
};

const BUFFERS: NativeBuffer[] = [
  {
    key: "spreadsheets",
    title: "Spreadsheets",
    meta: "grid-mode · .csv / .xlsx",
    body: "Open CSV, TSV, and .xlsx workbooks as native GPU-rendered grids with 155 Excel-compatible functions, live formula recalculation, and instant toggling between calculated cells and raw text. Drag the divider to compare both views.",
    caption: "orders.csv · drag to compare Grid & Raw CSV",
    lightSrc: "/screenshots/grid-overview-light.png",
    darkSrc: "/screenshots/grid-overview.png",
    alt: "Macros spreadsheet buffer showing a formatted grid with calculated formulas.",
    docHref: "/docs/grid",
    docLabel: "Spreadsheet docs",
    wipe: {
      leftLabel: "Grid",
      rightLabel: "Raw CSV",
      ariaLabel: "Compare spreadsheet grid view with raw CSV text",
      keyHint: "C-c C-t",
      rawLightSrc: "/screenshots/grid-raw-light.png",
      rawDarkSrc: "/screenshots/grid-raw.png",
      rawAlt: "orders.csv shown as raw comma-separated text",
      overAlt: "orders.csv shown as a formatted spreadsheet grid",
    },
  },
  {
    key: "writer",
    title: "Writer",
    meta: "prose-mode · .md",
    body: "A distraction-free prose buffer for blog posts and long-form chapters. It includes frontmatter cards, a live outline sidebar, clean Markdown rendering without raw syntax clutter, spell checking, Tree-sitter fenced code blocks, and instant toggling back to raw Markdown. Drag the divider to compare both views.",
    caption: "essay.md · drag to compare Prose & Markdown",
    lightSrc: "/screenshots/home-writer-light.png",
    darkSrc: "/screenshots/home-writer-dark.png",
    alt: "Macros Writer buffer displaying a Markdown essay with a frontmatter card, outline sidebar, inline formatting, and a syntax-highlighted Rust code block.",
    wipe: {
      leftLabel: "Prose",
      rightLabel: "Markdown",
      ariaLabel: "Compare Writer prose view with raw Markdown text",
      keyHint: "C-c C-t",
      rawLightSrc: "/screenshots/home-writer-raw-light.png",
      rawDarkSrc: "/screenshots/home-writer-raw-dark.png",
      rawAlt: "essay.md shown as raw Markdown text with YAML frontmatter and syntax highlighting",
      overAlt: "essay.md shown as a rendered Writer prose buffer",
    },
  },
  {
    key: "hex",
    title: "Hex editor",
    meta: "hex-mode · binary",
    body: "Inspect and patch any binary file in color-coded hex and ASCII columns with byte-pattern search, overwrite or insert editing, and a live typed data inspector.",
    caption: "icon-256.png · color-coded bytes & data inspector",
    lightSrc: "/screenshots/home-hex-light.png",
    darkSrc: "/screenshots/home-hex-dark.png",
    alt: "Macros hex editor displaying a PNG file with color-coded bytes, ASCII column, matched header, and live data inspector.",
    docHref: "/docs/hex",
    docLabel: "Hex editor docs",
  },
  {
    key: "terminal",
    title: "Modern terminal",
    meta: "term-mode · VT / ANSI",
    body: "A fast embedded VT/ANSI terminal in any split with shell integration, scrollback search, Kitty graphics, and coding-agent awareness, navigated with your own editor keybindings.",
    caption: "*term* · embedded modern terminal",
    lightSrc: "/screenshots/home-terminal-light.png",
    darkSrc: "/screenshots/home-terminal-dark.png",
    alt: "Macros embedded terminal running git log inside a buffer with auto-named titlebar tab.",
    docHref: "/docs/terminal",
    docLabel: "Terminal docs",
  },
];

const EMACS_PILLARS = [
  {
    title: "Magit Git porcelain",
    desc: "Stage lines or hunks, commit, branch, and inspect blame inside structured buffers via gitoxide.",
    href: "/docs/git",
  },
  {
    title: "Org mode",
    desc: "Outlines, TODO workflows, schedules, aligned tables, and executable Babel blocks in Scheme.",
    href: "/docs/org-mode",
  },
  {
    title: "Emacs, Evil & Helix",
    desc: "Use native Emacs chords, Vim-style Evil, or selection-first Helix keys across every buffer.",
    href: "/docs/modal-editing",
  },
  {
    title: "LSP, DAP & Multiplexer",
    desc: "Built-in language servers, gutter debugging, and remote buffer sharing over HTTPS.",
    href: "/docs/multiplexer",
  },
];

export function NativeBuffersSection() {
  const [activeKey, setActiveKey] = useState<BufferKey>("spreadsheets");
  const [pct, setPct] = useState(62);
  const [animate, setAnimate] = useState(false);
  const dragging = useRef(false);
  const stageRef = useRef<HTMLDivElement>(null);
  const { theme } = useTheme();

  const active = BUFFERS.find((b) => b.key === activeKey) ?? BUFFERS[0];
  const src = theme === "dark" ? active.darkSrc : active.lightSrc;
  const wipe = active.wipe;
  const wipeRawSrc = wipe
    ? theme === "dark"
      ? wipe.rawDarkSrc
      : wipe.rawLightSrc
    : undefined;

  function updateFromClientX(clientX: number) {
    const el = stageRef.current;
    if (!el) return;
    const rect = el.getBoundingClientRect();
    const next = ((clientX - rect.left) / rect.width) * 100;
    setAnimate(false);
    setPct(Math.max(4, Math.min(96, next)));
  }

  function toggleWipe() {
    setAnimate(true);
    setPct((cur) => (cur > 50 ? 12 : 88));
  }

  return (
    <section
      id="buffers"
      className={s.sectionFirst}
      aria-labelledby="buffers-title"
    >
      <div className={s.wrap}>
        <div className={s.sectionHeader}>
          <div className={s.kicker}>01 · Core native buffers</div>
          <h2 id="buffers-title">
            Four built-in buffers, wrapped in an Emacs-like experience.
          </h2>
          <p className={s.sectionLead}>
            Spreadsheets, a prose writer, a hex editor, and a modern terminal run as
            core native buffers alongside your code. They share the same splits,
            keymaps, tabs, and Emacs-style workflows.
          </p>
        </div>

        <div className={s.workbenchGrid}>
          <div className={s.capList} role="tablist" aria-label="Core native buffers">
            {BUFFERS.map((buf) => {
              const isActive = buf.key === activeKey;
              return (
                <button
                  key={buf.key}
                  type="button"
                  role="tab"
                  aria-selected={isActive}
                  className={`${s.capRow} ${isActive ? s.capRowActive : ""}`}
                  onClick={() => {
                    setActiveKey(buf.key);
                    if (buf.wipe) {
                      setAnimate(false);
                      setPct(62);
                    }
                  }}
                >
                  <div className={s.capHead}>
                    <span className={s.capTitle}>{buf.title}</span>
                    <span className={s.capMeta}>{buf.meta}</span>
                  </div>
                  <p className={s.capBody}>{buf.body}</p>
                </button>
              );
            })}
          </div>

          <div className={s.shotSticky}>
            <div className={s.shotBleed}>
              {wipe && wipeRawSrc ? (
                <div
                  ref={stageRef}
                  className={s.wipeStage}
                  role="slider"
                  tabIndex={0}
                  aria-label={wipe.ariaLabel}
                  aria-valuemin={4}
                  aria-valuemax={96}
                  aria-valuenow={Math.round(pct)}
                  onKeyDown={(e) => {
                    if (e.key === "ArrowLeft") {
                      setAnimate(false);
                      setPct((p) => Math.max(4, p - 5));
                    } else if (e.key === "ArrowRight") {
                      setAnimate(false);
                      setPct((p) => Math.min(96, p + 5));
                    } else if (e.key === " " || e.key === "Enter") {
                      e.preventDefault();
                      toggleWipe();
                    }
                  }}
                  onPointerDown={(e) => {
                    dragging.current = true;
                    e.currentTarget.setPointerCapture(e.pointerId);
                    updateFromClientX(e.clientX);
                  }}
                  onPointerMove={(e) => {
                    if (!dragging.current) return;
                    updateFromClientX(e.clientX);
                  }}
                  onPointerUp={() => {
                    dragging.current = false;
                  }}
                  onPointerCancel={() => {
                    dragging.current = false;
                  }}
                >
                  <img
                    key={wipeRawSrc}
                    className={s.wipeBase}
                    src={wipeRawSrc}
                    alt={wipe.rawAlt}
                    width={900}
                    height={641}
                  />
                  <div
                    className={s.wipeOver}
                    style={{
                      clipPath: `inset(0 ${100 - pct}% 0 0)`,
                      transition: animate
                        ? "clip-path 0.35s cubic-bezier(.22,1,.36,1)"
                        : "none",
                    }}
                  >
                    <img
                      key={src}
                      src={src}
                      alt={wipe.overAlt}
                      width={900}
                      height={641}
                    />
                  </div>
                  <div
                    className={s.wipeHandle}
                    style={{
                      left: `${pct}%`,
                      transition: animate
                        ? "left 0.35s cubic-bezier(.22,1,.36,1)"
                        : "none",
                    }}
                  >
                    <div className={s.wipeKnob} aria-hidden="true">
                      ↔
                    </div>
                  </div>
                  <span className={`${s.wipeTag} ${s.wipeTagLeft}`}>
                    {wipe.leftLabel}
                  </span>
                  <span className={`${s.wipeTag} ${s.wipeTagRight}`}>
                    {wipe.rightLabel}
                  </span>
                </div>
              ) : (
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
              )}

              <div className={s.shotFooter}>
                <span>
                  {active.caption}
                  {active.docHref && active.docLabel ? (
                    <>
                      {" · "}
                      <Link href={active.docHref} className={s.inlineLink}>
                        {active.docLabel} →
                      </Link>
                    </>
                  ) : null}
                </span>
                <div className={s.shotFooterActions}>
                  {wipe ? (
                    <button
                      type="button"
                      className={s.keyTriggerSm}
                      onClick={toggleWipe}
                    >
                      <kbd>{wipe.keyHint}</kbd>
                      <span>{pct > 50 ? wipe.rightLabel : wipe.leftLabel}</span>
                    </button>
                  ) : null}
                  <ThemeToggle />
                </div>
              </div>
            </div>
          </div>
        </div>

        <div className={s.experienceBlock}>
          <div className={s.experienceLabel}>
            Built around an Emacs-like experience
          </div>
          <div className={s.experienceGrid}>
            {EMACS_PILLARS.map((item) => (
              <Link key={item.title} href={item.href} className={s.experienceItem}>
                <div className={s.experienceTitle}>{item.title}</div>
                <p className={s.experienceDesc}>{item.desc}</p>
              </Link>
            ))}
          </div>
        </div>
      </div>
    </section>
  );
}
