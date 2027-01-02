"use client";

import { useState } from "react";
import Link from "next/link";
import { useTheme, ThemeToggle } from "../components/ThemeProvider";
import s from "./home.module.css";

type DashKey = "plots" | "transient" | "helm";

type DashItem = {
  key: DashKey;
  title: string;
  meta: string;
  body: string;
  caption: string;
  lightSrc: string;
  darkSrc: string;
  alt: string;
  docHref: string;
  docLabel: string;
};

const DASH_ITEMS: DashItem[] = [
  {
    key: "plots",
    title: "Plot library",
    meta: "plot.scm · density · bars · sparklines",
    body: "Compose braille density curves with shaded confidence bands, multi-series horizontal bar plots, and inline sparklines side by side. Everything renders as ordinary, searchable, copyable text.",
    caption: "*edge-telemetry* · density plot, bar chart & 24h sparklines",
    lightSrc: "/screenshots/home-dashboard-plots-light.png",
    darkSrc: "/screenshots/home-dashboard-plots-dark.png",
    alt: "Macros text-based telemetry dashboard combining a shaded braille latency density plot, a multi-color horizontal bar plot, inline region sparklines, and a live events log.",
    docHref: "/docs/plotting",
    docLabel: "Plot library docs",
  },
  {
    key: "transient",
    title: "Transient menus",
    meta: "lib-transient.scm · ?",
    body: "Wire Magit-style command popups onto any dashboard buffer so switching views, time windows, flags, and refresh actions stays one discoverable keystroke away.",
    caption: "*edge-telemetry* · Transient command menu",
    lightSrc: "/screenshots/home-dashboard-transient-light.png",
    darkSrc: "/screenshots/home-dashboard-transient-dark.png",
    alt: "Macros telemetry dashboard with a Transient command menu open at the bottom showing View, Window, and Actions keybindings.",
    docHref: "/docs/transient",
    docLabel: "Transient docs",
  },
  {
    key: "helm",
    title: "Helm pickers",
    meta: "helm.scm · fuzzy filter",
    body: "Attach multi-source fuzzy narrowing with right-aligned marginalia and custom actions. Drill into models, regions, metrics, or live logs from any dashboard without leaving the keyboard.",
    caption: "*edge-telemetry* · Helm multi-source picker",
    lightSrc: "/screenshots/home-dashboard-helm-light.png",
    darkSrc: "/screenshots/home-dashboard-helm-dark.png",
    alt: "Macros telemetry dashboard with a Helm fuzzy picker listing Models and Edge Regions with right-aligned metric marginalia.",
    docHref: "/docs/helm",
    docLabel: "Helm docs",
  },
];

export function DashboardsSection() {
  const [activeKey, setActiveKey] = useState<DashKey>("plots");
  const { theme } = useTheme();

  const active = DASH_ITEMS.find((d) => d.key === activeKey) ?? DASH_ITEMS[0];
  const src = theme === "dark" ? active.darkSrc : active.lightSrc;

  return (
    <section
      id="dashboards"
      className={s.section}
      aria-labelledby="dashboards-title"
    >
      <div className={s.wrap}>
        <div className={s.sectionHeader}>
          <div className={s.kicker}>02 · Text-based dashboards with AI</div>
          <h2 id="dashboards-title">
            Build rich text-based applications or dashboards with familiar and
            new libraries.
          </h2>
          <p className={s.sectionLead}>
            Describe a workflow or telemetry view and let AI build a live,
            keyboard-driven dashboard right inside Macros. Dashboards compose
            Helm pickers, Transient menus, and a built-in text plotting library.
          </p>
        </div>

        <div className={s.workbenchGrid}>
          <div>
            <div
              className={s.capList}
              role="tablist"
              aria-label="Dashboard primitives"
            >
              {DASH_ITEMS.map((item) => {
                const isActive = item.key === activeKey;
                return (
                  <button
                    key={item.key}
                    type="button"
                    role="tab"
                    aria-selected={isActive}
                    className={`${s.capRow} ${isActive ? s.capRowActive : ""}`}
                    onClick={() => setActiveKey(item.key)}
                  >
                    <div className={s.capHead}>
                      <span className={s.capTitle}>{item.title}</span>
                      <span className={s.capMeta}>{item.meta}</span>
                    </div>
                    <p className={s.capBody}>{item.body}</p>
                  </button>
                );
              })}
            </div>

            <div className={s.docLinks}>
              <Link href="/docs/plotting" className={s.docPill}>
                Plot library
              </Link>
              <Link href="/docs/transient" className={s.docPill}>
                Transient menus
              </Link>
              <Link href="/docs/helm" className={s.docPill}>
                Helm
              </Link>
              <Link href="/docs/mcp-server" className={s.docPill}>
                AI &amp; MCP server
              </Link>
            </div>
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
                <span>
                  {active.caption}
                  {" · "}
                  <Link href={active.docHref} className={s.inlineLink}>
                    {active.docLabel} →
                  </Link>
                </span>
                <ThemeToggle />
              </div>
            </div>
          </div>
        </div>
      </div>
    </section>
  );
}
