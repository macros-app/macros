import type { Metadata, Viewport } from "next";
import "./globals.css";
import { plotFont } from "./fonts/plotFont";
import { ThemeProvider } from "./components/ThemeProvider";
import { JsonLd } from "./components/JsonLd";
import {
  OG_IMAGE,
  SITE_DESCRIPTION,
  SITE_NAME,
  SITE_TITLE,
  SITE_URL,
  organizationJsonLd,
  websiteJsonLd,
} from "@/lib/site";

export const metadata: Metadata = {
  metadataBase: new URL(SITE_URL),
  title: {
    default: SITE_TITLE,
    template: `%s — ${SITE_NAME}`,
  },
  description: SITE_DESCRIPTION,
  applicationName: SITE_NAME,
  category: "developer tools",
  keywords: [
    "Macros",
    "Macros editor",
    "text editor",
    "code editor",
    "Emacs",
    "Emacs alternative",
    "Scheme",
    "R7RS Scheme",
    "JIT",
    "Lisp",
    "Rust editor",
    "GPUI",
    "GPU rendered editor",
    "modal editing",
    "vim",
    "evil-mode",
    "helix",
    "LSP",
    "DAP",
    "magit",
    "org-mode",
    "MCP server",
    "AI dashboards",
    "spreadsheet editor",
    "hex editor",
    "terminal emulator",
    "macOS",
    "Windows",
    "Linux",
  ],
  authors: [{ name: "The Macros team", url: SITE_URL }],
  creator: "The Macros team",
  publisher: SITE_NAME,
  alternates: {
    types: {
      "application/rss+xml": `${SITE_URL}/feed.xml`,
      "text/markdown": `${SITE_URL}/llms.txt`,
    },
  },
  robots: {
    index: true,
    follow: true,
    googleBot: {
      index: true,
      follow: true,
      "max-video-preview": -1,
      "max-image-preview": "large",
      "max-snippet": -1,
    },
  },
  openGraph: {
    type: "website",
    locale: "en_US",
    siteName: SITE_NAME,
    title: SITE_TITLE,
    description: SITE_DESCRIPTION,
    url: `${SITE_URL}/`,
    images: [OG_IMAGE],
  },
  twitter: {
    card: "summary_large_image",
    title: SITE_TITLE,
    description: SITE_DESCRIPTION,
    images: [OG_IMAGE],
  },
  icons: {
    icon: [
      { url: "/favicon.ico", sizes: "any" },
      { url: "/favicon-32.png", sizes: "32x32", type: "image/png" },
      { url: "/brand/icon-256.png", sizes: "256x256", type: "image/png" },
    ],
    apple: "/brand/icon-256.png",
  },
};

export const viewport: Viewport = {
  width: "device-width",
  initialScale: 1,
  themeColor: [
    { media: "(prefers-color-scheme: light)", color: "#f7f7f4" },
    { media: "(prefers-color-scheme: dark)", color: "#14120b" },
  ],
  colorScheme: "light dark",
};

// Apply saved or OS theme before first paint to prevent a flash of wrong theme.
const THEME_INIT_SCRIPT = `(function(){try{var s=localStorage.getItem("macros-theme");var t=(s==="dark"||s==="light")?s:(window.matchMedia("(prefers-color-scheme: dark)").matches?"dark":"light");document.documentElement.setAttribute("data-theme",t);}catch(e){}})();`;

export default function RootLayout({
  children,
}: {
  children: React.ReactNode;
}) {
  return (
    <html lang="en" className={plotFont.variable} suppressHydrationWarning>
      <head>
        <script dangerouslySetInnerHTML={{ __html: THEME_INIT_SCRIPT }} />
        <JsonLd data={[organizationJsonLd(), websiteJsonLd()]} />
      </head>
      <body>
        <ThemeProvider>{children}</ThemeProvider>
      </body>
    </html>
  );
}
