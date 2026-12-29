import Link from "next/link";
import { ThemeToggle } from "./ThemeProvider";

const REPO = "https://github.com/macros-app/macros";

export function Footer() {
  return (
    <footer
      style={{
        borderTop: "1px solid var(--border)",
        padding: "36px 0 44px",
        fontSize: 13,
        color: "var(--text3)",
      }}
    >
      <div
        style={{
          maxWidth: 1080,
          margin: "0 auto",
          padding: "0 28px",
          display: "flex",
          alignItems: "center",
          justifyContent: "space-between",
          gap: 24,
          flexWrap: "wrap",
        }}
      >
        <span>© {new Date().getFullYear()} Macros</span>

        <div
          style={{
            display: "flex",
            alignItems: "center",
            gap: 20,
            flexWrap: "wrap",
          }}
        >
          <Link className="nav-link" href="/docs">
            Documentation
          </Link>
          <Link className="nav-link" href="/blog">
            Blog
          </Link>
          <Link className="nav-link" href="/download">
            Download
          </Link>
          <a className="nav-link" href={REPO} target="_blank" rel="noreferrer">
            GitHub
          </a>
          <a
            className="nav-link"
            href={`${REPO}/issues`}
            target="_blank"
            rel="noreferrer"
          >
            Issues
          </a>
          <a className="nav-link" href="/feed.xml">
            RSS
          </a>
          <a className="nav-link" href="/llms.txt">
            llms.txt
          </a>
          <ThemeToggle />
        </div>
      </div>
    </footer>
  );
}
