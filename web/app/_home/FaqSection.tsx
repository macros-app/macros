import Link from "next/link";
import s from "./home.module.css";

export type FaqItem = {
  question: string;
  answer: string;
  docHref?: string;
  docLabel?: string;
};

export const FAQ_ITEMS: FaqItem[] = [
  {
    question: "What is Macros?",
    answer:
      "Macros is a free, MIT-licensed, GPU-rendered code editor and application platform inspired by Emacs. Built in Rust on GPUI with no Electron runtime, it combines native buffers for code, spreadsheets (.csv/.tsv/.xlsx), Markdown prose (Writer), binary hex editing, and an embedded VT/ANSI terminal inside one keyboard-driven workspace.",
    docHref: "/docs/getting-started",
    docLabel: "Getting started",
  },
  {
    question: "What scripting language does Macros use?",
    answer:
      "Macros is configured and extended in R7RS Scheme running on a zero-dependency Rust runtime with a register bytecode VM, a 3-tier native ARM64/x86-64 JIT compiler, NaN-boxed tracing GC, hygienic macros, and continuations. Your config lives at ~/.config/macros/init.scm, evaluates live without restarting, and includes a built-in Scheme language server.",
    docHref: "/docs/scripting",
    docLabel: "Scripting with Scheme",
  },
  {
    question: "Does Macros support Vim (Evil) or Helix keybindings?",
    answer:
      "Yes. Macros ships with standard Emacs keybindings by default, and includes built-in Evil (Vim-style motions, operators, and text objects) and Helix (selection-first modal editing with multiple selections) modes that work across code, spreadsheets, hex, and prose buffers. You can switch modes in Settings or init.scm, and practice each with C-h t.",
    docHref: "/docs/modal-editing",
    docLabel: "Modal editing",
  },
  {
    question: "How does Macros work with AI assistants and MCP?",
    answer:
      "Macros includes a built-in Streamable HTTP Model Context Protocol (MCP) server (off by default, started with M-x mcp-server-start). Connected assistants such as Claude Code can query the live editor API, evaluate Scheme, dispatch key sequences, and read rendered buffers and messages—making it straightforward to iterate on plugins and text-based dashboards with Helm, Transient menus, and text plots.",
    docHref: "/docs/mcp-server",
    docLabel: "MCP server docs",
  },
  {
    question: "Which Emacs tools are built in?",
    answer:
      "Macros ships out of the box with a Magit-style Git porcelain powered by gitoxide, Org mode (headings, TODOs, agenda, aligned tables, Babel), Helm fuzzy pickers, Transient popups, Dired and a Dired file-tree sidebar, Ediff, LSP and DAP debugging, TRAMP-style SSH remote editing, a buffer multiplexer over HTTPS/Tailscale, a text web browser (skim), and an RSS/Atom feed reader (feeds).",
    docHref: "/docs",
    docLabel: "Explore all docs",
  },
  {
    question: "What platforms are supported, and how is Macros licensed?",
    answer:
      "Macros is free and open-source software under the MIT License. Signed prebuilt releases are available for macOS (Apple Silicon, macOS 12+), Windows (x64, Windows 10/11), and Linux (x86_64 .deb and .rpm), and you can also build from source on any supported platform with Cargo.",
    docHref: "/download",
    docLabel: "Download Macros",
  },
];

export function FaqSection() {
  return (
    <section id="faq" className={s.section} aria-labelledby="faq-title">
      <div className={s.wrap}>
        <div className={s.sectionHeader}>
          <div className={s.kicker}>04 · Questions</div>
          <h2 id="faq-title">Frequently asked questions.</h2>
          <p className={s.sectionLead}>
            How Macros is built, how it compares to traditional editors, and
            what ships out of the box.
          </p>
        </div>

        <dl className={s.faqGrid}>
          {FAQ_ITEMS.map((item) => (
            <div key={item.question} className={s.faqItem}>
              <dt className={s.faqQuestion}>{item.question}</dt>
              <dd className={s.faqAnswer}>
                <p>{item.answer}</p>
                {item.docHref && item.docLabel ? (
                  <Link href={item.docHref} className={s.inlineLink}>
                    {item.docLabel} →
                  </Link>
                ) : null}
              </dd>
            </div>
          ))}
        </dl>
      </div>
    </section>
  );
}
