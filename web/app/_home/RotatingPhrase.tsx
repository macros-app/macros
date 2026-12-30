"use client";

import { useEffect, useState } from "react";
import s from "./home.module.css";

const PHRASES = [
  "Built-in modern buffers.",
  "An ideal workbench for AI.",
  "Emacs, Evil, and Helix built in.",
  "Live-patchable plugin system.",
  "Built-in buffer multiplexing.",
  "High-performance R7RS Scheme.",
  "Rendered natively on the GPU.",
];

export function RotatingPhrase() {
  const [index, setIndex] = useState(0);
  const [fading, setFading] = useState(false);

  useEffect(() => {
    const reduced = window.matchMedia("(prefers-reduced-motion: reduce)");
    if (reduced.matches) return;

    let timeoutId: ReturnType<typeof setTimeout> | undefined;
    const intervalId = setInterval(() => {
      setFading(true);
      timeoutId = setTimeout(() => {
        setIndex((i) => (i + 1) % PHRASES.length);
        setFading(false);
      }, 260);
    }, 3200);

    return () => {
      clearInterval(intervalId);
      if (timeoutId) clearTimeout(timeoutId);
    };
  }, []);

  return (
    <span className={`${s.ticker} ${fading ? s.tickerHidden : ""}`}>
      {PHRASES[index]}
    </span>
  );
}
