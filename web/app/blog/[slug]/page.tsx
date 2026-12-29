import type { Metadata } from "next";
import Link from "next/link";
import { notFound } from "next/navigation";
import { Nav } from "../../components/Nav";
import { Footer } from "../../components/Footer";
import { JsonLd } from "../../components/JsonLd";
import { allPosts, formatDate, getPost } from "@/lib/blog";
import {
  SITE_NAME,
  SITE_URL,
  breadcrumbJsonLd,
  buildPageMetadata,
  canonicalUrl,
} from "@/lib/site";

export const dynamicParams = false;

export function generateStaticParams() {
  return allPosts().map((p) => ({ slug: p.slug }));
}

export async function generateMetadata({
  params,
}: {
  params: Promise<{ slug: string }>;
}): Promise<Metadata> {
  const { slug } = await params;
  const post = getPost(slug);
  if (!post) return { title: "Not found" };
  return buildPageMetadata({
    title: post.title,
    description: post.description,
    pathname: `/blog/${slug}`,
    type: "article",
    publishedTime: post.date,
    markdownAlternate: `/blog/${slug}.md`,
  });
}

export default async function BlogPost({
  params,
}: {
  params: Promise<{ slug: string }>;
}) {
  const { slug } = await params;
  const post = getPost(slug);
  if (!post) notFound();

  const postUrl = canonicalUrl(`/blog/${slug}`);
  const postJsonLd = {
    "@context": "https://schema.org",
    "@type": "BlogPosting",
    headline: post.title,
    description: post.description,
    datePublished: post.date,
    dateModified: post.date,
    url: postUrl,
    mainEntityOfPage: {
      "@type": "WebPage",
      "@id": postUrl,
    },
    image: canonicalUrl("/og.png"),
    inLanguage: "en-US",
    author: {
      "@type": "Organization",
      "@id": `${SITE_URL}/#organization`,
      name: SITE_NAME,
    },
    publisher: { "@id": `${SITE_URL}/#organization` },
  };

  return (
    <>
      <JsonLd
        data={[
          postJsonLd,
          breadcrumbJsonLd([
            { name: "Home", pathname: "/" },
            { name: "Blog", pathname: "/blog" },
            { name: post.title, pathname: `/blog/${slug}` },
          ]),
        ]}
      />
      <Nav />
      <article
        className="doc-article"
        style={{ maxWidth: 740, margin: "0 auto", padding: "52px 28px 96px" }}
      >
        <nav aria-label="Breadcrumb" className="doc-eyebrow">
          <Link href="/blog" style={{ color: "inherit", textDecoration: "none" }}>
            Blog
          </Link>{" "}
          / <time dateTime={post.date}>{formatDate(post.date)}</time>
        </nav>
        <div className="prose" dangerouslySetInnerHTML={{ __html: post.html }} />
      </article>
      <Footer />
    </>
  );
}
