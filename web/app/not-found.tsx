import type { Metadata } from "next";
import Link from "next/link";
import { Nav } from "./components/Nav";
import { Footer } from "./components/Footer";

export const metadata: Metadata = {
  title: "Page not found",
  description: "The requested page could not be found on macros.dev.",
  robots: {
    index: false,
    follow: true,
  },
};

export default function NotFound() {
  return (
    <>
      <Nav />
      <main
        style={{
          maxWidth: 640,
          margin: "0 auto",
          padding: "120px 28px",
          textAlign: "center",
        }}
      >
        <h1
          className="mono"
          style={{
            fontSize: 44,
            fontWeight: 500,
            letterSpacing: "-0.03em",
            margin: "0 0 10px",
          }}
        >
          (404)
        </h1>
        <p style={{ fontSize: 16, color: "var(--text2)", margin: "0 0 28px" }}>
          That page is unbound. Try the docs or head home.
        </p>
        <div style={{ display: "flex", gap: 12, justifyContent: "center" }}>
          <Link className="btn-primary" href="/">
            Home
          </Link>
          <Link className="btn-secondary" href="/docs">
            Documentation
          </Link>
        </div>
      </main>
      <Footer />
    </>
  );
}
