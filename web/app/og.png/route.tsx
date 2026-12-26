import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { ImageResponse } from "next/og";

/* Static link-preview card (og:image / twitter:image), rendered once at build
   time into out/og.png. Matches the Paper & Ink design: warm-stone canvas,
   deep charcoal type, and the slim warm-pastel accent edge. */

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
          background: "#f3f3f1",
          color: "#141413",
          fontFamily: "Lilex",
          padding: "72px 80px",
          justifyContent: "space-between",
          alignItems: "stretch",
        }}
      >
        <div
          style={{
            display: "flex",
            flexDirection: "column",
            justifyContent: "space-between",
            flex: 1,
            paddingRight: 48,
          }}
        >
          <div
            style={{
              fontSize: 28,
              color: "#575652",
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
            <span style={{ color: "#575652" }}>A modern engine.</span>
          </div>

          <div
            style={{
              fontSize: 24,
              color: "#8a8882",
            }}
          >
            Rust · Steel Scheme · Terminal · Spreadsheets · Text charts
          </div>
        </div>

        <div
          style={{
            width: 14,
            borderRadius: 999,
            background:
              "linear-gradient(180deg, #ff8f5c 0%, #f1be78 36%, #ebb0c8 72%, #d9c4ff 100%)",
          }}
        />
      </div>
    ),
    {
      ...size,
      fonts: [{ name: "Lilex", data: lilex, style: "normal", weight: 400 }],
    },
  );
}
