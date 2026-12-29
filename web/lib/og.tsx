import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { ImageResponse } from "next/og";

export const OG_SIZE = { width: 1200, height: 630 } as const;

function readDataUri(relativeFromWeb: string): string {
  const buf = readFileSync(resolve(process.cwd(), relativeFromWeb));
  return `data:image/png;base64,${buf.toString("base64")}`;
}

function loadLilexFont(): Buffer {
  return readFileSync(
    resolve(process.cwd(), "..", "assets/fonts/Lilex-Regular.ttf"),
  );
}

export type SplitOgCardOptions = {
  /** Small uppercase badge next to the brand name (e.g. "DOCS"), optional. */
  badge?: string;
  /** Top-right-of-brand domain/path label (e.g. "macros.dev" or "macros.dev/docs"). */
  domainLabel: string;
  /** Primary headline lines (first line dark ink, optional second line muted ink). */
  headline: [string] | [string, string];
  /** Concise value proposition below the headline. */
  subtitle: string;
  /** Compact tags shown along the bottom of the left column. */
  tags: string[];
  /** Path relative to `web/` for the right-side screenshot PNG. */
  screenshotPath: string;
};

/**
 * Render a 1200x630 static OpenGraph / Twitter / Bluesky social card using
 * the site's warm Paper & Ink palette (#f7f7f4 canvas, #26251e ink, #f54e00
 * accent) with a framed native app screenshot on the right.
 */
export function renderSplitOgCard({
  badge,
  domainLabel,
  headline,
  subtitle,
  tags,
  screenshotPath,
}: SplitOgCardOptions): ImageResponse {
  const lilex = loadLilexFont();
  const iconUri = readDataUri("public/brand/icon-256.png");
  const shotUri = readDataUri(screenshotPath);

  return new ImageResponse(
    (
      <div
        style={{
          width: "100%",
          height: "100%",
          display: "flex",
          flexDirection: "row",
          background: "#f7f7f4",
          color: "#26251e",
          fontFamily: "Lilex",
          position: "relative",
          overflow: "hidden",
        }}
      >
        {/* Subtle top accent stripe */}
        <div
          style={{
            position: "absolute",
            top: 0,
            left: 0,
            right: 0,
            height: 5,
            background: "#f54e00",
          }}
        />

        {/* Left editorial column */}
        <div
          style={{
            width: 556,
            height: "100%",
            display: "flex",
            flexDirection: "column",
            justifyContent: "space-between",
            padding: "54px 36px 48px 56px",
            flexShrink: 0,
          }}
        >
          {/* Brand header */}
          <div
            style={{
              display: "flex",
              alignItems: "center",
              gap: 14,
            }}
          >
            <img
              src={iconUri}
              width={44}
              height={44}
              style={{
                borderRadius: 11,
                border: "1px solid rgba(38, 37, 30, 0.12)",
              }}
            />
            <div
              style={{
                display: "flex",
                flexDirection: "column",
                gap: 2,
              }}
            >
              <div
                style={{
                  display: "flex",
                  alignItems: "center",
                  gap: 10,
                }}
              >
                <span
                  style={{
                    fontSize: 23,
                    color: "#26251e",
                    letterSpacing: -0.5,
                  }}
                >
                  Macros
                </span>
                {badge ? (
                  <span
                    style={{
                      fontSize: 13,
                      color: "#f54e00",
                      background: "rgba(245, 78, 0, 0.10)",
                      border: "1px solid rgba(245, 78, 0, 0.28)",
                      borderRadius: 999,
                      padding: "3px 10px",
                      letterSpacing: 0.8,
                    }}
                  >
                    {badge}
                  </span>
                ) : null}
              </div>
              <span
                style={{
                  fontSize: 15,
                  color: "#5a5852",
                }}
              >
                {domainLabel}
              </span>
            </div>
          </div>

          {/* Headline + subtitle */}
          <div
            style={{
              display: "flex",
              flexDirection: "column",
              gap: 18,
            }}
          >
            <div
              style={{
                display: "flex",
                flexDirection: "column",
                fontSize: headline.length === 2 ? 48 : 54,
                lineHeight: 1.12,
                letterSpacing: -1.6,
              }}
            >
              <span>{headline[0]}</span>
              {headline[1] ? (
                <span style={{ color: "#5a5852" }}>{headline[1]}</span>
              ) : null}
            </div>

            <div
              style={{
                width: 44,
                height: 3,
                borderRadius: 2,
                background: "#f54e00",
              }}
            />

            <div
              style={{
                fontSize: 19,
                lineHeight: 1.5,
                color: "#4a4841",
              }}
            >
              {subtitle}
            </div>
          </div>

          {/* Capability / category pills */}
          <div
            style={{
              display: "flex",
              flexWrap: "wrap",
              gap: 8,
            }}
          >
            {tags.map((tag) => (
              <span
                key={tag}
                style={{
                  fontSize: 13.5,
                  color: "#3d3b33",
                  background: "#ebeae4",
                  border: "1px solid rgba(38, 37, 30, 0.12)",
                  borderRadius: 999,
                  padding: "5px 12px",
                }}
              >
                {tag}
              </span>
            ))}
          </div>
        </div>

        {/* Right framed native screenshot bleeding gently past the right edge */}
        <div
          style={{
            flex: 1,
            height: "100%",
            display: "flex",
            alignItems: "center",
            padding: "46px 0 46px 8px",
            position: "relative",
          }}
        >
          <div
            style={{
              width: 720,
              height: 513,
              display: "flex",
              borderRadius: 16,
              overflow: "hidden",
              border: "1px solid rgba(38, 37, 30, 0.16)",
              boxShadow:
                "0 28px 64px rgba(38, 37, 30, 0.18), 0 2px 8px rgba(38, 37, 30, 0.08)",
              background: "#f2f1ed",
            }}
          >
            <img
              src={shotUri}
              width={720}
              height={513}
              style={{
                width: 720,
                height: 513,
                objectFit: "cover",
              }}
            />
          </div>
        </div>
      </div>
    ),
    {
      ...OG_SIZE,
      fonts: [{ name: "Lilex", data: lilex, style: "normal", weight: 400 }],
    },
  );
}
