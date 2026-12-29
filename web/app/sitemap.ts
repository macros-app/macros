import fs from "node:fs";
import path from "node:path";
import type { MetadataRoute } from "next";
import { allDocSlugs, DOCS_DIR } from "@/lib/docs";
import { allPosts } from "@/lib/blog";
import { canonicalUrl } from "@/lib/site";

export const dynamic = "force-static";

function fileLastModified(filePath: string): Date {
  try {
    return fs.statSync(filePath).mtime;
  } catch {
    return new Date();
  }
}

export default function sitemap(): MetadataRoute.Sitemap {
  const now = new Date();
  const posts = allPosts();

  const staticRoutes: MetadataRoute.Sitemap = [
    {
      url: canonicalUrl("/"),
      lastModified: now,
      changeFrequency: "weekly",
      priority: 1.0,
    },
    {
      url: canonicalUrl("/download"),
      lastModified: now,
      changeFrequency: "weekly",
      priority: 0.9,
    },
    {
      url: canonicalUrl("/docs"),
      lastModified: now,
      changeFrequency: "weekly",
      priority: 0.9,
    },
    {
      url: canonicalUrl("/blog"),
      lastModified: posts[0]?.date ? new Date(`${posts[0].date}T00:00:00Z`) : now,
      changeFrequency: "weekly",
      priority: 0.8,
    },
  ];

  const docRoutes: MetadataRoute.Sitemap = allDocSlugs().map((slug) => ({
    url: canonicalUrl(`/docs/${slug}`),
    lastModified: fileLastModified(path.join(DOCS_DIR, `${slug}.md`)),
    changeFrequency: "monthly",
    priority: 0.7,
  }));

  const blogRoutes: MetadataRoute.Sitemap = posts.map((post) => ({
    url: canonicalUrl(`/blog/${post.slug}`),
    lastModified: post.date ? new Date(`${post.date}T00:00:00Z`) : now,
    changeFrequency: "monthly",
    priority: 0.8,
  }));

  return [...staticRoutes, ...docRoutes, ...blogRoutes];
}
