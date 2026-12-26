import type { Metadata } from "next";
import Link from "next/link";
import { Nav } from "../components/Nav";
import { Footer } from "../components/Footer";
import { allPosts, formatDate } from "@/lib/blog";

export const metadata: Metadata = {
  title: "Blog",
  description:
    "Notes on building with Macros: packages, scripting, and the tools around the editor.",
};

export default function BlogIndex() {
  const posts = allPosts();
  return (
    <>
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
              <span
                className="mono"
                style={{ fontSize: 12, color: "var(--text3)" }}
              >
                {formatDate(p.date)}
              </span>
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
