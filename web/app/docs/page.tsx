import type { Metadata } from "next";
import Link from "next/link";
import { NAV_GROUPS } from "@/lib/docs";
import { JsonLd } from "../components/JsonLd";
import {
  DOCS_OG_IMAGE,
  SITE_URL,
  breadcrumbJsonLd,
  buildPageMetadata,
  canonicalUrl,
} from "@/lib/site";

export const metadata: Metadata = buildPageMetadata({
  title: "Documentation",
  description:
    "Documentation for Macros — install, configure, and master the editor's native buffers, Emacs/Evil/Helix modes, MCP server, and R7RS Scheme API.",
  pathname: "/docs",
  markdownAlternate: "/llms.txt",
  image: DOCS_OG_IMAGE,
});

export default function DocsOverview() {
  const collectionJsonLd = {
    "@context": "https://schema.org",
    "@type": "CollectionPage",
    name: "Macros Documentation",
    description: metadata.description,
    url: canonicalUrl("/docs"),
    isPartOf: { "@id": `${SITE_URL}/#website` },
  };

  return (
    <article
      className="doc-article"
      style={{ padding: "40px 44px 72px", maxWidth: 820 }}
    >
      <JsonLd
        data={[
          collectionJsonLd,
          breadcrumbJsonLd([
            { name: "Home", pathname: "/" },
            { name: "Documentation", pathname: "/docs" },
          ]),
        ]}
      />
      <div className="doc-eyebrow">Documentation</div>
      <h1
        style={{
          fontSize: "clamp(32px, 4.4vw, 42px)",
          fontWeight: 550,
          letterSpacing: "-0.03em",
          lineHeight: 1.1,
          margin: "0 0 14px",
        }}
      >
        Learn Macros
      </h1>
      <p
        style={{
          fontSize: 16.5,
          lineHeight: 1.62,
          color: "var(--text2)",
          maxWidth: 620,
          margin: "0 0 14px",
        }}
      >
        Everything you need to install, configure, and extend Macros. New here?
        Start with{" "}
        <Link
          href="/docs/getting-started"
          style={{
            color: "var(--link)",
            textDecoration: "none",
            borderBottom: "1px solid var(--link-border)",
          }}
        >
          Getting started
        </Link>
        , then open the in-editor tutorial with{" "}
        <kbd
          style={{
            fontSize: "0.84em",
            padding: "1px 6px",
            borderRadius: 4,
            background: "var(--surface)",
            border: "1px solid var(--border2)",
          }}
        >
          C-h t
        </kbd>
        .
      </p>

      <div
        style={{
          marginTop: 42,
          display: "flex",
          flexDirection: "column",
          gap: 38,
        }}
      >
        {NAV_GROUPS.map((group) => (
          <section key={group.title}>
            <h2
              className="docs-group-title"
              style={{ padding: 0, margin: "0 0 12px" }}
            >
              {group.title}
            </h2>
            <div className="index-list">
              {group.items.map((item) => (
                <Link
                  key={item.slug}
                  href={`/docs/${item.slug}`}
                  className="index-row"
                  style={{ flexDirection: "column", gap: 4 }}
                >
                  <span className="index-row-title">{item.label}</span>
                  <span className="index-row-desc">{item.blurb}</span>
                </Link>
              ))}
            </div>
          </section>
        ))}
      </div>
    </article>
  );
}
