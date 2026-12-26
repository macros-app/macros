import { Nav } from "../components/Nav";
import { Footer } from "../components/Footer";
import { DocsSidebar } from "./DocsSidebar";
import { NAV_GROUPS } from "@/lib/docs";

export default function DocsLayout({
  children,
}: {
  children: React.ReactNode;
}) {
  return (
    <>
      <Nav />
      <div
        className="docs-shell"
        style={{
          maxWidth: 1180,
          margin: "0 auto",
          display: "flex",
          alignItems: "flex-start",
        }}
      >
        <aside
          className="docs-rail"
          style={{
            position: "sticky",
            top: 60,
            alignSelf: "flex-start",
            width: 248,
            flexShrink: 0,
            height: "calc(100vh - 60px)",
            overflowY: "auto",
            padding: "28px 18px 40px 24px",
            borderRight: "1px solid var(--border)",
          }}
        >
          <DocsSidebar groups={NAV_GROUPS} />
        </aside>

        <div style={{ flex: 1, minWidth: 0 }}>{children}</div>
      </div>
      <Footer />
    </>
  );
}
