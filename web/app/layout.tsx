import type { Metadata, Viewport } from "next";
import "./globals.css";
import { plotFont } from "./fonts/plotFont";
import { ThemeProvider } from "./components/ThemeProvider";

const DESCRIPTION =
  "Macros is an Emacs-like, GPU-rendered application with built-in native buffers for spreadsheets, prose writing, hex editing, and a modern terminal. Build interactive text dashboards with AI using Helm, Transient menus, and a built-in plot library, all running on a high-performance JIT-compiled R7RS Scheme.";

const OG_IMAGE = {
  url: "/og.png",
  width: 1200,
  height: 630,
  alt: "Macros — Emacs ideas, a modern engine. An Emacs-style editor in Rust, scripted in R7RS Scheme.",
};

export const metadata: Metadata = {
  metadataBase: new URL("https://macros.dev"),
  title: {
    default: "Macros — Emacs ideas, a modern engine",
    template: "%s — Macros",
  },
  description: DESCRIPTION,
  applicationName: "Macros",
  keywords: [
    "Macros",
    "text editor",
    "code editor",
    "Emacs",
    "Scheme",
    "R7RS",
    "JIT",
    "Lisp",
    "modal editing",
    "vim",
    "evil-mode",
    "LSP",
    "magit",
    "GPUI",
    "GPU rendered",
    "macOS",
    "Windows",
    "Linux",
  ],
  authors: [{ name: "The Macros team" }],
  openGraph: {
    type: "website",
    siteName: "Macros",
    title: "Macros — Emacs ideas, a modern engine",
    description: DESCRIPTION,
    url: "https://macros.dev",
    images: [OG_IMAGE],
  },
  twitter: {
    card: "summary_large_image",
    title: "Macros — Emacs ideas, a modern engine",
    description: DESCRIPTION,
    images: [OG_IMAGE],
  },
  icons: {
    icon: "/favicon-32.png",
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
      </head>
      <body>
        <ThemeProvider>{children}</ThemeProvider>
      </body>
    </html>
  );
}
