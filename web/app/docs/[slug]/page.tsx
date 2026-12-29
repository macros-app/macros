import type { Metadata } from "next";
import Link from "next/link";
import { notFound } from "next/navigation";
import {
  allDocSlugs,
  flatNav,
  getDoc,
  navItem,
  NAV_GROUPS,
} from "@/lib/docs";
import { JsonLd } from "../../components/JsonLd";
import {
  DOCS_OG_IMAGE,
  SITE_NAME,
  SITE_URL,
  breadcrumbJsonLd,
  buildPageMetadata,
  canonicalUrl,
} from "@/lib/site";

export const dynamicParams = false;

export function generateStaticParams() {
  return allDocSlugs().map((slug) => ({ slug }));
}

export async function generateMetadata({
  params,
}: {
  params: Promise<{ slug: string }>;
}): Promise<Metadata> {
  const { slug } = await params;
  const doc = getDoc(slug);
  if (!doc) return { title: "Not found" };
  return buildPageMetadata({
    title: doc.title,
    description: doc.description,
    pathname: `/docs/${slug}`,
    type: "article",
    markdownAlternate: `/docs/${slug}.md`,
    image: {
      ...DOCS_OG_IMAGE,
      alt: `${doc.title} — Macros Documentation`,
    },
  });
}

export default async function DocPage({
  params,
}: {
  params: Promise<{ slug: string }>;
}) {
  const { slug } = await params;
  const doc = getDoc(slug);
  if (!doc) notFound();

  const flat = flatNav();
  const idx = flat.findIndex((i) => i.slug === slug);
  const prev = idx > 0 ? flat[idx - 1] : undefined;
  const next = idx >= 0 && idx < flat.length - 1 ? flat[idx + 1] : undefined;
  const item = navItem(slug);
  const groupTitle = groupTitleFor(slug);
  const docUrl = canonicalUrl(`/docs/${slug}`);

  const articleJsonLd = {
    "@context": "https://schema.org",
    "@type": "TechArticle",
    headline: doc.title,
    description: doc.description,
    url: docUrl,
    mainEntityOfPage: {
      "@type": "WebPage",
      "@id": docUrl,
    },
    articleSection: groupTitle,
    inLanguage: "en-US",
    author: {
      "@type": "Organization",
      "@id": `${SITE_URL}/#organization`,
      name: SITE_NAME,
    },
    publisher: { "@id": `${SITE_URL}/#organization` },
    isPartOf: { "@id": `${SITE_URL}/#website` },
  };

  return (
    <div style={{ display: "flex", alignItems: "flex-start" }}>
      <JsonLd
        data={[
          articleJsonLd,
          breadcrumbJsonLd([
            { name: "Home", pathname: "/" },
            { name: "Documentation", pathname: "/docs" },
            { name: doc.title, pathname: `/docs/${slug}` },
          ]),
        ]}
      />
      <article
        className="doc-article"
        style={{
          flex: 1,
          minWidth: 0,
          padding: "40px 44px 72px",
          maxWidth: 760,
        }}
      >
        {item && (
          <nav aria-label="Breadcrumb" className="doc-eyebrow">
            <Link href="/docs" style={{ color: "inherit", textDecoration: "none" }}>
              Docs
            </Link>{" "}
            / {groupTitle}
          </nav>
        )}

        <div className="prose" dangerouslySetInnerHTML={{ __html: doc.html }} />

        <nav
          className="doc-pager"
          aria-label="Pagination"
          style={{
            display: "flex",
            justifyContent: "space-between",
            gap: 16,
            marginTop: 56,
            paddingTop: 24,
            borderTop: "1px solid var(--border)",
          }}
        >
          {prev ? (
            <Link href={`/docs/${prev.slug}`} style={pagerStyle}>
              <span style={pagerLabel}>← Previous</span>
              <span style={pagerTitle}>{prev.label}</span>
            </Link>
          ) : (
            <span />
          )}
          {next ? (
            <Link
              href={`/docs/${next.slug}`}
              style={{ ...pagerStyle, textAlign: "right" }}
            >
              <span style={pagerLabel}>Next →</span>
              <span style={pagerTitle}>{next.label}</span>
            </Link>
          ) : (
            <span />
          )}
        </nav>
      </article>

      {doc.toc.length > 0 && (
        <aside
          className="docs-toc"
          style={{
            position: "sticky",
            top: 60,
            alignSelf: "flex-start",
            width: 210,
            flexShrink: 0,
            maxHeight: "calc(100vh - 60px)",
            overflowY: "auto",
            padding: "44px 20px 40px 4px",
          }}
        >
          <div
            className="docs-group-title"
            style={{ padding: 0, marginBottom: 12 }}
          >
            On this page
          </div>
          <div style={{ display: "flex", flexDirection: "column", gap: 7 }}>
            {doc.toc.map((t) => (
              <a
                key={t.id}
                href={`#${t.id}`}
                className="nav-link"
                style={{
                  fontSize: 12.5,
                  paddingLeft: t.depth === 3 ? 12 : 0,
                  lineHeight: 1.4,
                }}
              >
                {t.text}
              </a>
            ))}
          </div>
        </aside>
      )}
    </div>
  );
}

const pagerStyle: React.CSSProperties = {
  display: "flex",
  flexDirection: "column",
  gap: 3,
  padding: "8px 0",
  textDecoration: "none",
  color: "inherit",
  flex: "0 1 auto",
  maxWidth: "48%",
};
const pagerLabel: React.CSSProperties = {
  fontFamily: "var(--mono)",
  fontSize: 11.5,
  color: "var(--text3)",
};
const pagerTitle: React.CSSProperties = {
  fontSize: 15,
  fontWeight: 500,
  color: "var(--text)",
};

function groupTitleFor(slug: string): string {
  for (const g of NAV_GROUPS) {
    if (g.items.some((i) => i.slug === slug)) return g.title;
  }
  return "Documentation";
}
