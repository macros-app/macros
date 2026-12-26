"use client";

import { useRef, useState } from "react";
import { useTheme } from "../components/ThemeProvider";
import s from "./home.module.css";

export function GridWipe() {
  const { theme } = useTheme();
  const [pct, setPct] = useState(62);
  const [animate, setAnimate] = useState(false);
  const dragging = useRef(false);
  const stageRef = useRef<HTMLDivElement>(null);

  const gridSrc =
    theme === "dark"
      ? "/screenshots/grid-overview.png"
      : "/screenshots/grid-overview-light.png";
  const rawSrc =
    theme === "dark"
      ? "/screenshots/grid-raw.png"
      : "/screenshots/grid-raw-light.png";

  function updateFromClientX(clientX: number) {
    const el = stageRef.current;
    if (!el) return;
    const rect = el.getBoundingClientRect();
    const next = ((clientX - rect.left) / rect.width) * 100;
    setAnimate(false);
    setPct(Math.max(4, Math.min(96, next)));
  }

  function toggle() {
    setAnimate(true);
    setPct((cur) => (cur > 50 ? 12 : 88));
  }

  return (
    <section className={s.wipeSection} aria-labelledby="grid-wipe-title">
      <div className={`${s.wrap} ${s.wipeGrid}`}>
        <div className={s.wipeCopy}>
          <div className={s.kicker}>Spreadsheets in a buffer</div>
          <h2 id="grid-wipe-title">Flip any CSV between cells and raw text.</h2>
          <p>
            Open CSV, TSV, or <code>.xlsx</code> files as a spreadsheet with your own keybindings.
            Drag the divider — or press the toggle below — to switch between calculated cells and
            the raw lines underneath.
          </p>
          <button type="button" className={s.keyTrigger} onClick={toggle}>
            <kbd>C-c C-t</kbd>
            <span>{pct > 50 ? "Reveal raw CSV" : "Show grid cells"}</span>
          </button>

          <div className={s.metricStrip}>
            <div>
              <div className={s.metricVal}>150</div>
              <div className={s.metricLbl}>Excel-compatible functions</div>
            </div>
            <div>
              <div className={s.metricVal}>48 ms</div>
              <div className={s.metricLbl}>to recalc 100k formulas</div>
            </div>
            <div>
              <div className={s.metricVal}>.xlsx</div>
              <div className={s.metricLbl}>formulas open &amp; save intact</div>
            </div>
          </div>
        </div>

        <div
          ref={stageRef}
          className={s.wipeStage}
          role="slider"
          tabIndex={0}
          aria-label="Compare spreadsheet grid view with raw CSV text"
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
              toggle();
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
            className={s.wipeBase}
            src={rawSrc}
            alt="orders.csv shown as raw comma-separated text"
            width={900}
            height={641}
          />
          <div
            className={s.wipeOver}
            style={{
              clipPath: `inset(0 ${100 - pct}% 0 0)`,
              transition: animate ? "clip-path 0.35s cubic-bezier(.22,1,.36,1)" : "none",
            }}
          >
            <img
              src={gridSrc}
              alt="orders.csv shown as a formatted spreadsheet grid"
              width={900}
              height={641}
            />
          </div>
          <div
            className={s.wipeHandle}
            style={{
              left: `${pct}%`,
              transition: animate ? "left 0.35s cubic-bezier(.22,1,.36,1)" : "none",
            }}
          >
            <div className={s.wipeKnob} aria-hidden="true">
              ↔
            </div>
          </div>
          <span className={`${s.wipeTag} ${s.wipeTagLeft}`}>Grid</span>
          <span className={`${s.wipeTag} ${s.wipeTagRight}`}>Raw CSV</span>
        </div>
      </div>
    </section>
  );
}
