import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { ImageResponse } from "next/og";

/* Static link-preview card (og:image / twitter:image), rendered once at build
   time into out/og.png. Matches the site's warm cream canvas and warm-ink
   typography. */

export const dynamic = "force-static";

const size = { width: 1200, height: 630 };

export function GET() {
  const lilex = readFileSync(
    resolve(process.cwd(), "..", "assets/fonts/Lilex-Regular.ttf"),
  );

  return new ImageResponse(
    (
      <div
        style={{
          width: "100%",
          height: "100%",
          display: "flex",
          background: "#f7f7f4",
          color: "#26251e",
          fontFamily: "Lilex",
          padding: "72px 80px",
          alignItems: "stretch",
        }}
      >
        <div
          style={{
            display: "flex",
            flexDirection: "column",
            justifyContent: "space-between",
            flex: 1,
          }}
        >
          <div
            style={{
              fontSize: 28,
              color: "#5a5852",
              letterSpacing: -0.5,
            }}
          >
            (macros)
          </div>

          <div
            style={{
              display: "flex",
              flexDirection: "column",
              fontSize: 74,
              lineHeight: 1.08,
              letterSpacing: -2,
            }}
          >
            <span>Emacs ideas.</span>
            <span style={{ color: "#5a5852" }}>A modern engine.</span>
          </div>

          <div
            style={{
              fontSize: 24,
              color: "#8a8880",
            }}
          >
            Rust · R7RS Scheme + JIT · Terminal · Spreadsheets · Text charts
          </div>
        </div>
      </div>
    ),
    {
      ...size,
      fonts: [{ name: "Lilex", data: lilex, style: "normal", weight: 400 }],
    },
  );
}
