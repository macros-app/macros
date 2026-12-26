import Link from "next/link";
import { ThemeToggle } from "./ThemeProvider";

const REPO = "https://github.com/macros-app/macros";

export function Nav() {
  return (
    <header className="topnav">
      <div
        style={{
          maxWidth: 1080,
          margin: "0 auto",
          padding: "0 28px",
          height: 60,
          display: "flex",
          alignItems: "center",
          justifyContent: "flex-end",
        }}
      >
        <nav
          aria-label="Primary"
          style={{
            display: "flex",
            alignItems: "center",
            gap: 20,
          }}
        >
          <Link className="nav-link" href="/">
            Home
          </Link>
          <Link className="nav-link" href="/docs">
            Docs
          </Link>
          <Link className="nav-link nav-hide-sm" href="/blog">
            Blog
          </Link>
          <a
            className="nav-link nav-hide-sm"
            href={REPO}
            target="_blank"
            rel="noreferrer"
          >
            GitHub
          </a>
          <ThemeToggle />
          <Link className="btn-primary-sm" href="/download">
            Download
          </Link>
        </nav>
      </div>
    </header>
  );
}
