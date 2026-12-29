import type { Metadata } from "next";
import { Nav } from "../components/Nav";
import { Footer } from "../components/Footer";
import { JsonLd } from "../components/JsonLd";
import {
  APP_VERSION,
  DOWNLOAD_BASE,
  REPO_URL,
  breadcrumbJsonLd,
  buildPageMetadata,
  softwareApplicationJsonLd,
} from "@/lib/site";

export const metadata: Metadata = buildPageMetadata({
  title: "Download",
  description:
    "Download signed Macros builds for macOS (Apple Silicon), Windows (x64 .msi), and Linux (x86_64 .deb and .rpm), or build from Rust source.",
  pathname: "/download",
});

const VERSION = APP_VERSION;
const REPO = REPO_URL;

// Release artifacts live on R2 behind downloads.macros.dev. Filenames are fixed
// by scripts/publish-release.mjs; the in-app updater resolves the same URLs from
// /latest.json (web/scripts/gen-version.mjs), so keep all three in lockstep.
const dl = (file: string) => `${DOWNLOAD_BASE}/${file}`;

type Platform = {
  os: string;
  note: string;
  links: { label: string; href: string; primary?: boolean }[];
};

const PLATFORMS: Platform[] = [
  {
    os: "macOS",
    note: "Apple Silicon · macOS 12+",
    links: [
      {
        label: "Apple Silicon (.zip)",
        href: dl(`Macros-macos-aarch64-${VERSION}.zip`),
        primary: true,
      },
    ],
  },
  {
    os: "Windows",
    note: "x64 · Windows 10 / 11",
    links: [
      {
        label: "Download .msi",
        href: dl(`Macros-windows-x86_64-${VERSION}.msi`),
      },
    ],
  },
  {
    os: "Linux",
    note: "x86_64 · .deb / .rpm",
    links: [
      { label: ".deb (x86_64)", href: dl(`macros_${VERSION}_amd64.deb`) },
      { label: ".rpm (x86_64)", href: dl(`macros-${VERSION}-1.x86_64.rpm`) },
    ],
  },
];

export default function DownloadPage() {
  return (
    <>
      <JsonLd
        data={[
          softwareApplicationJsonLd(),
          breadcrumbJsonLd([
            { name: "Home", pathname: "/" },
            { name: "Download", pathname: "/download" },
          ]),
        ]}
      />
      <Nav />
      <main style={{ maxWidth: 780, margin: "0 auto", padding: "56px 28px 96px" }}>
        <div className="doc-eyebrow">Latest release · v{VERSION}</div>

        <h1
          style={{
            fontSize: "clamp(32px, 4.4vw, 42px)",
            fontWeight: 500,
            letterSpacing: "-0.03em",
            lineHeight: 1.1,
            margin: "0 0 12px",
          }}
        >
          Download Macros
        </h1>

        <p
          style={{
            color: "var(--text2)",
            fontSize: 16,
            lineHeight: 1.62,
            maxWidth: 580,
            margin: 0,
          }}
        >
          Signed builds for macOS, Windows, and Linux. Installed builds check
          for updates automatically and update in-app.
        </p>

        <div className="index-list" style={{ marginTop: 36 }}>
          {PLATFORMS.map((p) => (
            <div
              key={p.os}
              className="index-row"
              style={{
                alignItems: "center",
                padding: "22px 0",
                flexWrap: "wrap",
              }}
            >
              <div>
                <div style={{ fontSize: 16, fontWeight: 550 }}>{p.os}</div>
                <div
                  className="mono"
                  style={{ fontSize: 12.5, color: "var(--text3)", marginTop: 3 }}
                >
                  {p.note}
                </div>
              </div>
              <div style={{ display: "flex", gap: 10, flexWrap: "wrap" }}>
                {p.links.map((l) => (
                  <a
                    key={l.label}
                    className={l.primary ? "btn-primary" : "btn-secondary"}
                    href={l.href}
                    target="_blank"
                    rel="noreferrer"
                  >
                    {l.label}
                  </a>
                ))}
              </div>
            </div>
          ))}
        </div>

        <div style={{ marginTop: 40 }}>
          <div className="doc-eyebrow">Build from source</div>
          <pre
            style={{
              margin: 0,
              background: "var(--surface)",
              border: "1px solid var(--border)",
              borderRadius: 10,
              padding: "18px 20px",
              overflowX: "auto",
              fontSize: 13,
              lineHeight: 1.65,
              color: "var(--text)",
            }}
          >
            <code className="mono">{`git clone ${REPO}
cd macros
cargo run --release`}</code>
          </pre>
        </div>
      </main>
      <Footer />
    </>
  );
}
