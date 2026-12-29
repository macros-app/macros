import type { Metadata } from "next";
import Link from "next/link";
import { Nav } from "../components/Nav";
import { Footer } from "../components/Footer";
import { JsonLd } from "../components/JsonLd";
import { allPosts, formatDate } from "@/lib/blog";
import {
  SITE_NAME,
  SITE_URL,
  breadcrumbJsonLd,
  buildPageMetadata,
  canonicalUrl,
} from "@/lib/site";

export const metadata: Metadata = buildPageMetadata({
  title: "Blog",
  description:
    "Notes on building with Macros: Scheme packages, AI workflows with the MCP server, scripting, and the tools around the editor.",
  pathname: "/blog",
});

export default function BlogIndex() {
  const posts = allPosts();
  const blogJsonLd = {
    "@context": "https://schema.org",
    "@type": "Blog",
    name: `${SITE_NAME} Blog`,
    description: metadata.description,
    url: canonicalUrl("/blog"),
    publisher: { "@id": `${SITE_URL}/#organization` },
    blogPost: posts.map((p) => ({
      "@type": "BlogPosting",
      headline: p.title,
      description: p.description,
      datePublished: p.date,
      url: canonicalUrl(`/blog/${p.slug}`),
    })),
  };

  return (
    <>
      <JsonLd
        data={[
          blogJsonLd,
          breadcrumbJsonLd([
            { name: "Home", pathname: "/" },
            { name: "Blog", pathname: "/blog" },
          ]),
        ]}
      />
      <Nav />
      <main style={{ maxWidth: 780, margin: "0 auto", padding: "56px 28px 96px" }}>
        <div className="doc-eyebrow">Blog</div>
        <h1
          style={{
            fontSize: "clamp(32px, 4.4vw, 42px)",
            fontWeight: 500,
            letterSpacing: "-0.03em",
            lineHeight: 1.1,
            margin: "0 0 12px",
          }}
        >
          Notes from the editor
        </h1>
        <p
          style={{
            fontSize: 16,
            lineHeight: 1.62,
            color: "var(--text2)",
            maxWidth: 580,
            margin: "0 0 36px",
          }}
        >
          How we build with Macros: packages, scripting, and the tools around it.
        </p>

        <div className="index-list">
          {posts.map((p) => (
            <Link
              key={p.slug}
              href={`/blog/${p.slug}`}
              className="index-row"
              style={{ flexDirection: "column", gap: 5, padding: "22px 0" }}
            >
              <time
                dateTime={p.date}
                className="mono"
                style={{ fontSize: 12, color: "var(--text3)" }}
              >
                {formatDate(p.date)}
              </time>
              <span className="index-row-title" style={{ fontSize: 18 }}>
                {p.title}
              </span>
              <span className="index-row-desc">{p.description}</span>
            </Link>
          ))}
        </div>
      </main>
      <Footer />
    </>
  );
}
