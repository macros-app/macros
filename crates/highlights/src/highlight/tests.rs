use super::*;

fn faces(spans: &[HlSpan]) -> Vec<&str> {
    spans
        .iter()
        .filter_map(|s| s.face.map(Face::name))
        .collect()
}

/// Every bundled grammar's parser AND highlight query must load — a query
/// using syntax the tree-sitter version rejects would otherwise silently
/// disable highlighting for that language.
#[test]
fn all_bundled_grammars_load() {
    for lang in BUNDLED_LANGUAGES {
        assert!(
            Highlighter::for_language(lang).is_some(),
            "grammar or highlights query failed to load for {lang}"
        );
    }
    assert!(Highlighter::for_language("cobol").is_none());
}

/// The face at the start of `needle` in `src`, per `spans_in` over the
/// whole buffer. `None` = uncaptured (default foreground).
fn face_of(h: &Highlighter, rope: &Rope, src: &str, needle: &str) -> Option<&'static str> {
    let at = src
        .find(needle)
        .unwrap_or_else(|| panic!("{needle:?} not in src"));
    h.spans_in(rope, 0..src.len())
        .iter()
        .find(|s| s.range.contains(&at))
        .and_then(|s| s.face.map(Face::name))
}

/// TypeScript uses a vendored combined query: the crate's stock
/// `HIGHLIGHTS_QUERY` is only the TS *addition* to the JavaScript query it
/// upstream expects underneath, which left keywords, strings, calls, and
/// punctuation uncolored. Both layers must color: the JavaScript base and
/// the TypeScript type layer.
#[test]
fn typescript_colors_base_and_type_layer() {
    let mut h = Highlighter::for_language("typescript").unwrap();
    let src = "interface Shape { area(): number }\n\
                   const MAX_N = 3;\n\
                   enum Color { Red }\n\
                   async function render(s: Shape): Promise<string> {\n  \
                     return `size ${s.area().toFixed(MAX_N)} px`;\n\
                   }\n";
    let rope = Rope::from_str(src);
    h.set_text(&rope);
    for (needle, want) in [
        // JavaScript base layer.
        ("const", "keyword"),
        ("async", "keyword"),
        ("return", "keyword"),
        ("render", "function"),  // function declaration name
        ("toFixed", "function"), // method call
        ("3;", "number"),
        ("size ", "string"),   // template string body
        ("${", "punctuation"), // substitution delimiter
        // TypeScript layer.
        ("interface", "keyword"),
        ("Shape", "type"),  // type_identifier
        ("number", "type"), // predefined_type
        ("Promise", "type"),
        ("<string>", "bracket"), // generics delimit, they don't compare
        ("area()", "function"),  // method_signature name
        ("Red", "constant"),     // enum member
        ("MAX_N", "constant"),   // SCREAMING_CASE binding
    ] {
        assert_eq!(
            face_of(&h, &rope, src, needle),
            Some(want),
            "face of {needle:?}"
        );
    }
    // Substitution contents are plain code, not string-colored: `s` is an
    // ordinary variable inside `${...}`.
    assert_eq!(face_of(&h, &rope, src, "s.area"), Some("variable"));
    // A comparison `<` is still an operator (generics excluded it from the
    // blanket token list, so it's only captured in comparison position).
    let cmp = "if (a < b) { }\n";
    let crope = Rope::from_str(cmp);
    h.set_text(&crope);
    assert_eq!(face_of(&h, &crope, cmp, "<"), Some("operator"));
}

/// JavaScript uses a vendored query too: the crate's stock one opens with
/// blanket `(identifier) @variable` / `(property_identifier) @property`
/// rules that out-rank every context rule in this engine, so function
/// names, calls, and method calls all painted as plain variables.
#[test]
fn javascript_colors_functions_and_jsx() {
    let mut h = Highlighter::for_language("javascript").unwrap();
    let src = "async function go(n) {\n  \
                     return n ? fetch(URL_BASE) : cache.get(`v ${n} z`);\n\
                   }\n\
                   const App = () => <div id=\"x\">{items.map(go)}<Child /></div>;\n";
    let rope = Rope::from_str(src);
    h.set_text(&rope);
    for (needle, want) in [
        ("async", "keyword"),
        ("function", "keyword"),
        ("return", "keyword"),
        ("go(n)", "function"), // declaration name
        ("fetch", "function"), // call
        ("get(", "function"),  // method call
        ("URL_BASE", "constant"),
        ("v ", "string"),      // template string body
        ("${", "punctuation"), // substitution delimiter
        ("div", "keyword"),    // JSX tag
        ("Child", "type"),     // capitalized component
        ("\"x\"", "string"),   // JSX attribute value
    ] {
        assert_eq!(
            face_of(&h, &rope, src, needle),
            Some(want),
            "face of {needle:?}"
        );
    }
    // Substitution contents are plain code, not string-colored.
    assert_eq!(face_of(&h, &rope, src, "n} z"), Some("variable"));
    // A function-valued binding out-ranks the Capitalized rule (its match
    // completes later, at the arrow body), so `App` reads as a function.
    assert_eq!(face_of(&h, &rope, src, "App"), Some("function"));
}

/// TSX = the TypeScript base query plus JSX rules: lowercase elements are
/// tags, capitalized components resolve as types (the identifier-rooted
/// Capitalized rule out-ranks the enclosing @tag rule), and the base layer
/// still colors expressions inside JSX.
#[test]
fn tsx_colors_jsx_elements() {
    let mut h = Highlighter::for_language("tsx").unwrap();
    let src = "const App = () => <div id=\"x\">{items.map(render)}<Child /></div>;\n";
    let rope = Rope::from_str(src);
    h.set_text(&rope);
    assert_eq!(face_of(&h, &rope, src, "div"), Some("keyword")); // @tag
    assert_eq!(face_of(&h, &rope, src, "Child"), Some("type"));
    assert_eq!(face_of(&h, &rope, src, "map"), Some("function"));
    assert_eq!(face_of(&h, &rope, src, "\"x\""), Some("string"));
    // A function-valued binding out-ranks the Capitalized rule (its match
    // completes later, at the arrow body), so `App` reads as a function.
    assert_eq!(face_of(&h, &rope, src, "App"), Some("function"));
}

/// Every bundled indent query must compile against its grammar — a bad node
/// name would otherwise silently drop that language back to copy-previous
/// indentation.
#[test]
fn bundled_indent_queries_compile() {
    for lang in BUNDLED_LANGUAGES {
        let Some(src) = indent_query(lang) else {
            continue;
        };
        let (langfn, _) = grammar(lang).unwrap();
        let language: Language = langfn.into();
        assert!(
            Query::new(&language, src).is_ok(),
            "indent query for {lang} failed to compile"
        );
    }
}

/// Extension → language mappings derived from the unified table match the
/// old hand-maintained list in `language_for_path` (spot checks across the
/// tricky cases: multi-extension languages, case sensitivity, ts vs tsx).
#[test]
fn extensions_map_to_languages() {
    for (ext, lang) in [
        ("scm", "scheme"),
        ("steel", "scheme"),
        ("rkt", "racket"),
        ("rs", "rust"),
        ("pyi", "python"),
        ("cjs", "javascript"),
        ("ts", "typescript"),
        ("tsx", "tsx"),
        ("h", "c"),
        ("hxx", "cpp"),
        ("yml", "yaml"),
        ("htm", "html"),
        ("zsh", "bash"),
        ("markdown", "markdown"),
        ("R", "r"),
        ("mli", "ocaml"),
        ("sbt", "scala"),
        ("edn", "clojure"),
        ("exs", "elixir"),
        ("psm1", "powershell"),
        ("cls", "latex"),
        ("typ", "typst"),
        ("mmd", "mermaid"),
        ("swift", "swift"),
        ("cs", "csharp"),
        ("kt", "kotlin"),
        ("kts", "kotlin"),
        ("php", "php"),
        ("nix", "nix"),
        ("dockerfile", "dockerfile"),
        ("containerfile", "dockerfile"),
        ("mk", "makefile"),
        ("mak", "makefile"),
        ("xml", "xml"),
        ("plist", "xml"),
        ("csproj", "xml"),
        ("proto", "protobuf"),
        ("tf", "hcl"),
        ("tfvars", "hcl"),
        ("hcl", "hcl"),
        ("fish", "fish"),
    ] {
        assert_eq!(language_for_extension(ext), Some(lang), "extension {ext}");
    }
    assert_eq!(language_for_extension("nope"), None);
    // Exact basenames resolve through the filenames column of the same
    // table — extensionless files like Dune's, Dockerfile, and Makefile can't
    // match by extension.
    for (name, lang) in [
        ("dune", "scheme"),
        ("dune-project", "scheme"),
        ("dune-workspace", "scheme"),
        ("Dockerfile", "dockerfile"),
        ("Containerfile", "dockerfile"),
        ("Makefile", "makefile"),
        ("makefile", "makefile"),
        ("GNUmakefile", "makefile"),
    ] {
        assert_eq!(language_for_filename(name), Some(lang), "file {name}");
    }
    assert_eq!(language_for_filename("main.rs"), None, "exact match only");
    // Injection tags resolve through the same table.
    assert_eq!(injection_lang_id("C++"), Some("cpp"));
    assert_eq!(injection_lang_id(" shell "), Some("bash"));
    assert_eq!(injection_lang_id("c#"), Some("csharp"));
    assert_eq!(injection_lang_id("terraform"), Some("hcl"));
    assert_eq!(injection_lang_id("docker"), Some("dockerfile"));
    assert_eq!(injection_lang_id("make"), Some("makefile"));
    assert_eq!(injection_lang_id("proto"), Some("protobuf"));
    assert_eq!(injection_lang_id("markdown"), None, "no recursion");
}

#[test]
fn newly_bundled_common_languages_produce_highlight_spans() {
    for (lang, sample) in [
        (
            "swift",
            "func greet(name: String) -> String { return \"hi\" }\n",
        ),
        (
            "csharp",
            "public class App { static void Main() { var x = 1; } }\n",
        ),
        ("kotlin", "fun greet(name: String): String = \"hi\"\n"),
        ("php", "<?php function greet($name) { return \"hi\"; }\n"),
        ("nix", "{ pkgs }: let x = 1; in pkgs.hello\n"),
        ("dockerfile", "FROM alpine:3.20\nRUN echo \"hi\"\n"),
        ("makefile", "all:\n\techo \"hi\"\n"),
        ("xml", "<?xml version=\"1.0\"?><root attr=\"1\">hi</root>\n"),
        (
            "protobuf",
            "syntax = \"proto3\";\nmessage User { string name = 1; }\n",
        ),
        (
            "hcl",
            "resource \"null_resource\" \"demo\" {\n  count = 1\n}\n",
        ),
        ("fish", "function greet\n  echo \"hi\"\nend\n"),
    ] {
        let mut h = Highlighter::for_language(lang)
            .unwrap_or_else(|| panic!("highlighter failed to load for {lang}"));
        let rope = Rope::from_str(sample);
        h.set_text(&rope);
        let spans = h.spans_in(&rope, 0..sample.len());
        assert!(
            !faces(&spans).is_empty(),
            "expected non-empty highlight faces for {lang}"
        );
    }
}

/// Reindenting a conventionally-formatted program must leave it alone:
/// every non-blank line's structural level × the language's step equals
/// the indentation it already has. One program per indent query, covering
/// the constructs that used to come out flat or over-indented — case
/// bodies, `else`/`elsif`/`rescue` lines, method chains, JSX, TypeScript
/// interfaces, Zig containers, nested YAML.
#[test]
fn canonical_programs_reindent_to_themselves() {
    let cases: &[(&str, usize, &str)] = &[
        (
            "rust",
            4,
            r#"fn main() {
    let v = vec![
        1,
        2,
    ];
    if v.len() > 1 {
        println!("hi");
    } else {
        foo(
            a,
            b,
        );
    }
    match x {
        Some(y) => {
            y
        }
        None => 0,
    }
}

struct Point {
    x: i32,
    y: i32,
}

impl Point {
    fn new() -> Self {
        Self { x: 0, y: 0 }
    }
}"#,
        ),
        (
            "rust",
            4,
            r#"fn f<T>(x: T) -> T
where
    T: Clone,
{
    let y = x
        .clone()
        .clone();
    y
}"#,
        ),
        (
            "python",
            4,
            r#"def foo(a, b):
    if a:
        return b
    for i in range(3):
        print(i)
    return None

class A:
    def m(self):
        x = [
            1,
            2,
        ]
        return x"#,
        ),
        (
            "python",
            4,
            r#"try:
    with open(f) as g:
        pass
except E:
    raise
else:
    x = 1
finally:
    y = 2
while True:
    if a:
        b()
    elif c:
        d()
    else:
        e()"#,
        ),
        (
            "javascript",
            2,
            r#"function foo(a, b) {
  if (a) {
    return b;
  } else {
    bar(
      a,
      b,
    );
  }
  const o = {
    x: 1,
    y: [
      1,
      2,
    ],
  };
  switch (a) {
    case 1:
      break;
    default:
      break;
  }
  return o;
}

class A {
  m() {
    return items.map((x) => {
      return x;
    });
  }
}"#,
        ),
        (
            "typescript",
            2,
            r#"interface P {
  x: number;
  y: string;
}

enum E {
  A,
  B,
}

function foo(a: number): number {
  if (a) {
    return a;
  }
  const o: P = {
    x: 1,
    y: "s",
  };
  return o.x;
}

type T = {
  a: number;
};"#,
        ),
        (
            "tsx",
            2,
            r#"function App() {
  const x = 1;
  return (
    <div>
      <span>
        hi
      </span>
      <Foo
        a={1}
      />
    </div>
  );
}"#,
        ),
        (
            "json",
            2,
            r#"{
  "a": 1,
  "b": {
    "c": [
      1,
      2
    ],
    "d": {}
  }
}"#,
        ),
        (
            "c",
            4,
            r#"#include <stdio.h>

struct p {
    int x;
    int y;
};

int main(int argc, char **argv) {
    int a[] = {
        1,
        2,
    };
    if (argc > 1) {
        printf("hi");
    } else {
        foo(
            a,
            b
        );
    }
    for (int i = 0; i < 3; i++) {
        a[i] = i;
    }
    switch (argc) {
        case 1:
            break;
        default:
            break;
    }
    while (1) {
        do {
            x++;
        } while (x < 3);
    }
    return 0;
}"#,
        ),
        (
            "cpp",
            4,
            r#"namespace n {
    class A {
    public:
        A() {
            x = 1;
        }
        int f(int a) {
            if (a) {
                return a;
            }
            auto l = [](int y) {
                return y;
            };
            return l(a);
        }
    private:
        int x;
    };
}

template <typename T>
T g(T a) {
    std::vector<int> v = {
        1,
        2,
    };
    return a;
}"#,
        ),
        (
            "go",
            4,
            r#"package main

import (
    "fmt"
    "os"
)

type P struct {
    X int
    Y int
}

func main() {
    v := []int{
        1,
        2,
    }
    if len(v) > 1 {
        fmt.Println("hi")
    } else {
        foo(
            a,
            b,
        )
    }
    for i := range v {
        fmt.Println(i)
    }
    switch x {
    case 1:
        foo()
    default:
        bar()
    }
}"#,
        ),
        (
            "html",
            2,
            r#"<html>
  <head>
    <title>t</title>
  </head>
  <body>
    <div class="a">
      <p>
        text
      </p>
      <ul>
        <li>a</li>
        <li>b</li>
      </ul>
    </div>
  </body>
</html>"#,
        ),
        (
            "css",
            2,
            r#"a {
  color: red;
  margin: 0;
}

@media (min-width: 1px) {
  .b {
    color: blue;
  }
}"#,
        ),
        (
            "bash",
            2,
            r#"#!/bin/bash
foo() {
  echo hi
  if [ -n "$1" ]; then
    echo a
  elif [ -n "$2" ]; then
    echo b
  else
    echo c
  fi
  for i in 1 2 3; do
    echo "$i"
  done
  while true; do
    break
  done
  case "$1" in
    a)
      echo a
      ;;
    *)
      echo other
      ;;
  esac
}"#,
        ),
        (
            "java",
            4,
            r#"package a;

public class A {
    private int x;

    public A() {
        x = 1;
    }

    public int f(int a) {
        if (a > 0) {
            return a;
        } else {
            foo(
                a,
                b
            );
        }
        for (int i = 0; i < 3; i++) {
            x += i;
        }
        switch (a) {
            case 1:
                break;
            default:
                break;
        }
        try {
            g();
        } catch (Exception e) {
            h();
        } finally {
            k();
        }
        int[] v = {
            1,
            2,
        };
        return x;
    }
}"#,
        ),
        (
            "ruby",
            2,
            r#"module M
  class A
    def initialize(a)
      @a = a
    end

    def f(x)
      if x
        g
      elsif y
        h
      else
        k
      end
      [1, 2].each do |i|
        puts i
      end
      v = [
        1,
        2,
      ]
      h = {
        a: 1,
        b: 2,
      }
      case x
      when 1
        a
      else
        b
      end
      begin
        z
      rescue E
        w
      ensure
        q
      end
      while x
        y
      end
      v.map { |i|
        i
      }
    end
  end
end"#,
        ),
        (
            "lua",
            2,
            r#"local function foo(a, b)
  if a then
    return b
  elseif b then
    return a
  else
    return nil
  end
  for i = 1, 3 do
    print(i)
  end
  while true do
    break
  end
  local t = {
    a = 1,
    b = {
      1,
      2,
    },
  }
  repeat
    a = a + 1
  until a > 3
  return t
end

function M.bar()
  foo(
    1,
    2
  )
end"#,
        ),
        (
            "yaml",
            2,
            r#"a:
  b: 1
  c:
    - x
    - y
  d:
    e: f
list:
  - name: a
    value: 1
  - name: b
    value: 2"#,
        ),
        (
            "zig",
            4,
            r#"const std = @import("std");

const P = struct {
    x: i32,
    y: i32,
};

pub fn main() !void {
    const v = [_]i32{
        1,
        2,
    };
    if (v.len > 1) {
        foo();
    } else {
        bar(
            a,
            b,
        );
    }
    for (v) |i| {
        _ = i;
    }
    while (true) {
        break;
    }
    switch (x) {
        1 => {
            foo();
        },
        else => {},
    }
}"#,
        ),
        (
            "r",
            2,
            r#"foo <- function(a, b) {
  if (a) {
    b
  } else {
    bar(
      a,
      b
    )
  }
  for (i in 1:3) {
    print(i)
  }
  while (TRUE) {
    break
  }
  x <- c(
    1,
    2
  )
  x
}"#,
        ),
        (
            "ocaml",
            2,
            r#"let f x =
  let y = x + 1 in
  match y with
  | 0 -> "zero"
  | 1 ->
    "one"
  | _ -> "many"

type t = {
  a : int;
  b : string;
}

module M = struct
  let g x =
    if x then
      1
    else
      2
end

let l = [
  1;
  2;
]"#,
        ),
        (
            "haskell",
            2,
            r#"module Main where

data T = T
  { a :: Int
  , b :: String
  }

f :: Int -> Int
f x =
  case x of
    0 -> 1
    _ -> x

main :: IO ()
main = do
  let y = 1
  print y
  where
  z = 2"#,
        ),
        (
            "scala",
            2,
            r#"package a

object Main {
  def main(args: Array[String]): Unit = {
    val v = List(
      1,
      2
    )
    if (v.size > 1) {
      println("hi")
    } else {
      foo(
        a,
        b
      )
    }
    for (i <- v) {
      println(i)
    }
    x match {
      case 1 =>
        foo()
      case _ =>
        bar()
    }
  }
}

class A(x: Int) {
  def f: Int = x
}

trait T {
  def g: Int
}"#,
        ),
        (
            "elixir",
            2,
            r#"defmodule M do
  def f(a, b) do
    if a do
      b
    else
      a
    end

    case a do
      1 ->
        :one

      _ ->
        :other
    end

    v = [
      1,
      2
    ]

    m = %{
      a: 1,
      b: 2
    }

    Enum.map(v, fn x ->
      x
    end)
  end

  defp g(x) do
    x
  end
end"#,
        ),
    ];
    for (lang, step, src) in cases {
        let rope = Rope::from_str(src);
        let mut h = Highlighter::for_language(lang).unwrap();
        h.set_text(&rope);
        let mut byte = 0;
        for (row, line) in src.split('\n').enumerate() {
            let lead = line.len() - line.trim_start().len();
            if !line.trim().is_empty() {
                let at = byte + lead;
                assert_eq!(
                    h.indent_level(&rope, at, at, row, Some(at))
                        .map(|l| l * step),
                    Some(lead),
                    "{lang} line {}: {line:?}",
                    row + 1
                );
            }
            byte += line.len() + 1;
        }
    }
}

/// RET at the end of a line (anchor = its last byte, ref = just past it).
#[test]
fn newline_levels_after_terminators_and_labels() {
    let level = |lang: &str, src: &str, after: &str| {
        let rope = Rope::from_str(src);
        let mut h = Highlighter::for_language(lang).unwrap();
        h.set_text(&rope);
        let p = src.find(after).unwrap() + after.len();
        let row = src[..p].matches('\n').count() + 1;
        h.indent_level(&rope, p - 1, p, row, Some(p))
    };
    // A keyword-terminated @extend scope is over after its terminator.
    assert_eq!(
        level("ruby", "def f\n  if x\n    y\n  end\nend\n", "  end"),
        Some(1)
    );
    assert_eq!(level("ruby", "def f\n  x\nend\n", "end"), Some(0));
    assert_eq!(
        level("lua", "repeat\n  a()\nuntil a > 3\n", "a > 3"),
        Some(0)
    );
    assert_eq!(level("ruby", "while x\n  y\nend\n", "end"), Some(0));
    // …but still open before it, body or no body.
    assert_eq!(level("ruby", "def f\n  x\nend\n", "x"), Some(1));
    assert_eq!(level("ruby", "def f\n", "def f"), Some(1));
    // A case label opens its body before any body exists.
    assert_eq!(
        level(
            "c",
            "void f() {\n    switch (a) {\n        case 1:\n    }\n}\n",
            "case 1:"
        ),
        Some(3)
    );
    assert_eq!(
        level("javascript", "switch (a) {\n  case 1:\n}\n", "case 1:"),
        Some(2)
    );
    assert_eq!(level("bash", "case $1 in\n  a)\nesac\n", "a)"), Some(2));
    // A line on its own: does it open a scope / start with a dedent?
    let shape = |lang: &str, line: &str| {
        let mut h = Highlighter::for_language(lang).unwrap();
        h.set_text(&Rope::from_str(""));
        h.line_shape(line).unwrap()
    };
    assert_eq!(shape("ruby", "  def initialize(a)"), (true, false));
    assert_eq!(shape("ruby", "  @a = a"), (false, false));
    assert_eq!(shape("ruby", "[1, 2].each do |i|"), (true, false));
    assert_eq!(shape("ruby", "end"), (false, true));
    assert_eq!(shape("ruby", "else"), (false, true));
    assert_eq!(shape("ruby", "ending = 1"), (false, false));
    assert_eq!(shape("lua", "if a then return end"), (false, false));
    assert_eq!(shape("lua", "until a > 3"), (false, true));
    assert_eq!(shape("python", "if a:"), (true, false));
    assert!(shape("python", "else:").1);
    assert_eq!(shape("bash", "for i in 1 2 3; do"), (true, false));
    assert_eq!(shape("bash", "done"), (false, true));
    assert_eq!(shape("rust", "}"), (false, true));
    // YAML: a scalar pair keeps its level; the root mapping adds none.
    assert_eq!(level("yaml", "a:\n  b: 1\n  c: 2\n", "b: 1"), Some(1));
}

/// Rust: a brace block indents its body one step and dedents on the closer.
#[test]
fn rust_indent_levels() {
    let src = "fn main() {\n    foo();\n}\n";
    let rope = Rope::from_str(src);
    let mut h = Highlighter::for_language("rust").unwrap();
    h.set_text(&rope);
    // The body line sits one step in (reindent: anchor == ref).
    let body = src.find("foo").unwrap();
    assert_eq!(h.indent_level(&rope, body, body, 1, Some(body)), Some(1));
    // The closing brace line dedents back to zero.
    let close = src.rfind('}').unwrap();
    assert_eq!(h.indent_level(&rope, close, close, 2, Some(close)), Some(0));
    // Pressing RET right after the opener indents the new line one step
    // (newline: anchor is the `{`, ref is the position past it).
    let brace = src.find('{').unwrap();
    assert_eq!(
        h.indent_level(&rope, brace, brace + 1, 1, Some(brace + 1)),
        Some(1)
    );
    // Nested: a body inside two blocks sits two steps in.
    let nested = "fn f() {\n    if x {\n        y();\n    }\n}\n";
    let nrope = Rope::from_str(nested);
    h.set_text(&nrope);
    let y = nested.find("y()").unwrap();
    assert_eq!(h.indent_level(&nrope, y, y, 2, Some(y)), Some(2));
}

/// OCaml's indent query covers the keyword-delimited forms (`let =`,
/// `match with`, `struct`/`sig`/`do`, records), not just brackets — so a body
/// line indents one step and the closing token dedents. Each program lists the
/// expected per-line level (the `reindent` path: anchor == first non-blank).
#[test]
fn ocaml_indent_covers_keyword_forms() {
    let cases: &[(&str, &[usize])] = &[
        ("let f x =\n  x + 1\n", &[0, 1]),
        ("let a = 1\nlet b = 2\n", &[0, 0]), // sibling bindings don't indent
        // `match`/`try` arms align with the keyword (ocamlformat style).
        ("match x with\n| 1 -> a\n| _ -> b\n", &[0, 0, 0]),
        ("module M = struct\n  let x = 1\nend\n", &[0, 1, 0]),
        ("try f () with\n| Not_found -> 0\n", &[0, 0]),
        ("let r = { base with\n  a = 1;\n}\n", &[0, 1, 0]),
        // Nested match: arms sit at the match's column (1), not one deeper.
        (
            "let f x =\n  match x with\n  | 0 -> a\n  | _ -> b\n",
            &[0, 1, 1, 1],
        ),
    ];
    let mut h = Highlighter::for_language("ocaml").unwrap();
    for (prog, expected) in cases {
        let rope = Rope::from_str(prog);
        h.set_text(&rope);
        let mut off = 0usize;
        for (row, (line, want)) in prog.lines().zip(expected.iter()).enumerate() {
            let first = line.len() - line.trim_start().len();
            let b = off + first;
            assert_eq!(
                h.indent_level(&rope, b, b, row, Some(b)),
                Some(*want),
                "line {row} of {prog:?}"
            );
            off += line.len() + 1;
        }
    }

    // Pressing RET into a still-empty body (closer not yet typed) indents via
    // the opener-keyword captures, since the enclosing node hasn't formed.
    for (opener, want) in [
        ("module M = struct", 1),
        ("type t = {", 1),
        ("let f x =", 1),
    ] {
        let src = format!("{opener}\n\n");
        let rope = Rope::from_str(&src);
        h.set_text(&rope);
        let anchor = src.trim_end().len() - 1;
        assert_eq!(
            h.indent_level(&rope, anchor, opener.len(), 1, Some(opener.len())),
            Some(want),
            "RET after {opener:?}"
        );
    }
}

/// Pressing RET at the end of a line: reproduce the newline handler exactly —
/// the buffer holds the text BEFORE the newline is inserted (no trailing
/// newline), anchor = last non-whitespace byte, target_row = current row + 1.
/// This is the path the user drives when writing OCaml top-to-bottom.
#[test]
fn ocaml_newline_indents_after_openers() {
    let cases: &[(&str, usize)] = &[
        ("let f x =", 1),
        ("module M = struct", 1),
        ("type t = {", 1),
        ("let x = 1\nlet f y =", 1), // a prior binding above doesn't confuse it
        ("let () =\n  foo ();", 1),  // continuing a let body keeps its indent
        // `match`/`try` arms align with the keyword, not one step in.
        ("match x with", 0),
        ("match x with\n| 0 -> a", 0), // RET after a complete arm → next arm, col 0
        ("let f x =\n  match x with\n  | 0 -> a", 1), // nested → next arm aligns at col 2
        ("let f = function\n  | 0 -> a", 1), // function arms DO indent one step
    ];
    let mut h = Highlighter::for_language("ocaml").unwrap();
    for (src, want) in cases {
        let rope = Rope::from_str(src);
        h.set_text(&rope);
        let p = src.len();
        let anchor = src
            .char_indices()
            .rev()
            .find(|(_, c)| !c.is_whitespace())
            .map(|(i, _)| i)
            .unwrap_or(0);
        let target_row = src.matches('\n').count() + 1;
        assert_eq!(
            h.indent_level(&rope, anchor, p, target_row, Some(p)),
            Some(*want),
            "RET at end of {src:?}"
        );
    }
}

/// `let … in` bodies align with the binding (no extra step), both top-level
/// and nested — the RET path with `tail` already present on the next line.
#[test]
fn ocaml_letin_body_aligns_with_binding() {
    let cases: &[(&str, &str, usize)] = &[
        // (head-before-RET, tail-already-below, expected level)
        ("let x = 1 in", "\nbody", 0),
        ("let f x =\n  let y = 2 in", "\n  body", 1),
        ("let () =\n  let x = 1 in", "\n  body", 1),
        ("let x = 1 in\nlet y = 2 in", "\nbody", 0),
    ];
    let mut h = Highlighter::for_language("ocaml").unwrap();
    for (head, tail, want) in cases {
        let src = format!("{head}{tail}");
        let rope = Rope::from_str(&src);
        h.set_text(&rope);
        let p = head.len();
        let anchor = head
            .char_indices()
            .rev()
            .find(|(_, c)| !c.is_whitespace())
            .map(|(i, _)| i)
            .unwrap_or(0);
        let row = head.matches('\n').count() + 1;
        assert_eq!(
            h.indent_level(&rope, anchor, p, row, Some(p)),
            Some(*want),
            "RET after {head:?}"
        );
    }
}

/// `let open … in` (and `let … in`) bodies sit at ONE structural level under
/// the enclosing binding — the reported `let main_loop … =` case. The
/// per-language 2-space step (not this level) is what makes it render as 2
/// columns; see `language_indent_width`.
#[test]
fn ocaml_let_open_in_is_one_level() {
    let mut h = Highlighter::for_language("ocaml").unwrap();
    let src = "let main_loop state : unit Fiber.t =\n  let open Fiber.O in\n  body";
    let rope = Rope::from_str(src);
    h.set_text(&rope);
    // RET at the end of line 2 (`let open Fiber.O in`).
    let p = src.find(" in").unwrap() + 3;
    let anchor = p - 1; // the `n` of `in`
    assert_eq!(h.indent_level(&rope, anchor, p, 2, Some(p)), Some(1));
}

/// `@align`/`@anchor`: continuation lines align under the anchored node's
/// column instead of stepping in. Uses a synthetic query (no bundled grammar
/// ships one yet) — align args under the first argument.
#[test]
fn align_column_aligns_under_anchor() {
    let mut h = Highlighter::for_language("rust").unwrap();
    h.indent = build_indent(&h.language, "(arguments . (_) @anchor) @align");
    assert!(h.indent.is_some(), "align query should compile");
    // `bar` starts at column 4; `baz` on the next line aligns to it.
    let src = "foo(bar,\n    baz)\n";
    let rope = Rope::from_str(src);
    h.set_text(&rope);
    let baz = src.find("baz").unwrap();
    assert_eq!(h.align_column(&rope, baz, baz, 1), Some(4));
    // Outside any `@align` scope → None, so the caller uses the step model.
    let plain = Rope::from_str("let x = 1;\n");
    h.set_text(&plain);
    assert_eq!(h.align_column(&plain, 0, 0, 0), None);
}

/// A query with no `@align`/`@anchor` captures never reports alignment.
#[test]
fn align_column_absent_without_captures() {
    let mut h = Highlighter::for_language("rust").unwrap();
    let src = "fn f() {\n    g();\n}\n";
    let rope = Rope::from_str(src);
    h.set_text(&rope);
    let g = src.find("g()").unwrap();
    assert_eq!(h.align_column(&rope, g, g, 1), None);
}

/// Python: `@extend` indents the body of a compound statement even though
/// there is no brace token to open a block — including an empty body.
#[test]
fn python_indent_uses_extend() {
    let mut h = Highlighter::for_language("python").unwrap();

    // Non-empty body indents one step under the def.
    let src = "def f():\n    pass\n";
    let rope = Rope::from_str(src);
    h.set_text(&rope);
    let body = src.find("pass").unwrap();
    assert_eq!(h.indent_level(&rope, body, body, 1, Some(body)), Some(1));

    // Empty body: RET right after the header colon still indents — anchoring
    // on the colon finds the compound statement the bare position would miss.
    let empty = "def f():\n";
    let erope = Rope::from_str(empty);
    h.set_text(&erope);
    let colon = empty.find(':').unwrap();
    assert_eq!(
        h.indent_level(&erope, colon, colon + 1, 1, Some(colon + 1)),
        Some(1)
    );
}

/// Spot-check the other indent-query styles actually produce levels (not
/// just compile): a JS statement block, a JSON object, and Ruby's
/// keyword-delimited `def … end` (an `@extend` body with an `end` outdent).
#[test]
fn other_languages_indent() {
    // JavaScript: function body indents, `}` dedents.
    let mut h = Highlighter::for_language("javascript").unwrap();
    let js = "function f() {\n  go();\n}\n";
    let jr = Rope::from_str(js);
    h.set_text(&jr);
    let go = js.find("go(").unwrap();
    assert_eq!(h.indent_level(&jr, go, go, 1, Some(go)), Some(1));
    let jclose = js.rfind('}').unwrap();
    assert_eq!(
        h.indent_level(&jr, jclose, jclose, 2, Some(jclose)),
        Some(0)
    );

    // JSON: a value inside an object sits one step in.
    let mut h = Highlighter::for_language("json").unwrap();
    let json = "{\n  \"a\": 1\n}\n";
    let jsr = Rope::from_str(json);
    h.set_text(&jsr);
    let key = json.find("\"a\"").unwrap();
    assert_eq!(h.indent_level(&jsr, key, key, 1, Some(key)), Some(1));

    // Ruby: method body indents via @extend; `end` dedents to zero.
    let mut h = Highlighter::for_language("ruby").unwrap();
    let rb = "def f\n  x\nend\n";
    let rr = Rope::from_str(rb);
    h.set_text(&rr);
    let x = rb.find("x").unwrap();
    assert_eq!(h.indent_level(&rr, x, x, 1, Some(x)), Some(1));
    let end = rb.find("end").unwrap();
    assert_eq!(h.indent_level(&rr, end, end, 2, Some(end)), Some(0));
}

/// Functional check for the newly-added indent queries: each indents a body
/// one step and dedents the closing line back to zero.
#[test]
fn added_languages_indent() {
    // (language, source, body-needle, closer-needle)
    let cases = [
        ("r", "f <- function(x) {\n  g(x)\n}\n", "g(x)", "}"),
        ("elixir", "def f do\n  x\nend\n", "x", "end"),
        ("html", "<div>\n  <p>hi</p>\n</div>\n", "<p>", "</div>"),
        ("bash", "if true; then\n  echo hi\nfi\n", "echo", "fi"),
        ("ocaml", "let r = {\n  a = 1;\n}\n", "a = 1", "}"),
        (
            "haskell",
            "main = do\n  putStrLn \"hi\"\n  pure ()\n",
            "putStrLn",
            "",
        ),
    ];
    for (lang, src, body, closer) in cases {
        let mut h = Highlighter::for_language(lang).unwrap();
        let rope = Rope::from_str(src);
        h.set_text(&rope);
        let b = src.find(body).unwrap();
        let brow = src[..b].matches('\n').count();
        assert_eq!(
            h.indent_level(&rope, b, b, brow, Some(b)),
            Some(1),
            "{lang}: body line should indent one step"
        );
        if !closer.is_empty() {
            let c = src.rfind(closer).unwrap();
            let crow = src[..c].matches('\n').count();
            assert_eq!(
                h.indent_level(&rope, c, c, crow, Some(c)),
                Some(0),
                "{lang}: closing line should dedent to zero"
            );
        }
    }
}

/// `bracket_match` pairs delimiters via the tree, from either side, and
/// ignores a bracket that lives inside a string literal (it isn't a token).
#[test]
fn bracket_match_pairs_and_skips_strings() {
    let src = "fn f() { g([1, 2]); }\n";
    let rope = Rope::from_str(src);
    let mut h = Highlighter::for_language("rust").unwrap();
    h.set_text(&rope);
    // Outer braces pair, from both directions.
    let open = src.find('{').unwrap();
    let close = src.rfind('}').unwrap();
    assert_eq!(h.bracket_match(open), Some(close));
    assert_eq!(h.bracket_match(close), Some(open));
    // The square brackets pair.
    let lb = src.find('[').unwrap();
    let rb = src.find(']').unwrap();
    assert_eq!(h.bracket_match(lb), Some(rb));
    assert_eq!(h.bracket_match(rb), Some(lb));
    // A non-bracket byte has no match.
    assert_eq!(h.bracket_match(src.find('g').unwrap()), None);

    // A `)` inside a string is not a token: the call's `(` matches the real
    // closing `)`, skipping the one in the string.
    let s = "fn f() { g(\")\"); }\n";
    let srope = Rope::from_str(s);
    h.set_text(&srope);
    let call_open = s.find("g(").unwrap() + 1; // the call paren, not `f()`
    let real_close = s.rfind(')').unwrap(); // the call's closer, after the string
    assert_eq!(h.bracket_match(call_open), Some(real_close));

    // Extreme byte offsets (including `usize::MAX`) must return `None` without
    // overflowing `byte + 1`.
    assert_eq!(h.bracket_match(s.len()), None);
    assert_eq!(h.bracket_match(usize::MAX), None);
}

/// A non-Scheme grammar actually colors tokens (Rust here).
#[test]
fn rust_grammar_colors() {
    let mut h = Highlighter::for_language("rust").unwrap();
    let rope = Rope::from_str("fn main() { let x = 1; }");
    h.set_text(&rope);
    let spans = h.spans_in(&rope, 0..rope.len_bytes());
    let names = faces(&spans);
    assert!(
        names.contains(&"keyword"),
        "expected a keyword face, got {names:?}"
    );
}

/// The three newest grammars (LaTeX/Typst via the `codebook-*` crates,
/// Mermaid vendored + compiled by build.rs) parse and emit colored spans.
/// Catches a grammar that loads but whose vendored query matches nothing.
#[test]
fn latex_typst_mermaid_grammars_color() {
    let cases = [
        ("latex", "\\section{Hi}\n% a comment\n", "comment"),
        ("typst", "= Heading\n#let x = 1\n", "keyword"),
        (
            "mermaid",
            "sequenceDiagram\n  Alice->>John: hi\n",
            "keyword",
        ),
    ];
    for (lang, src, want) in cases {
        let mut h = Highlighter::for_language(lang).unwrap();
        let rope = Rope::from_str(src);
        h.set_text(&rope);
        let spans = h.spans_in(&rope, 0..rope.len_bytes());
        let names = faces(&spans);
        assert!(
            names.contains(&want),
            "{lang}: expected a {want} face, got {names:?}"
        );
    }
}

/// The `markup.*` aliases (used by the LaTeX/Typst/Mermaid queries) resolve.
#[test]
fn markup_captures_alias_to_faces() {
    assert_eq!(
        face_for_capture("markup.heading.1").map(Face::name),
        Some("keyword")
    );
    assert_eq!(
        face_for_capture("markup.strong").map(Face::name),
        Some("keyword")
    );
    assert_eq!(
        face_for_capture("markup.italic").map(Face::name),
        Some("type")
    );
    assert_eq!(
        face_for_capture("markup.raw.block").map(Face::name),
        Some("string")
    );
    assert_eq!(
        face_for_capture("markup.link.url").map(Face::name),
        Some("constant")
    );
    assert_eq!(
        face_for_capture("markup.link.label").map(Face::name),
        Some("variable")
    );
}

/// Guard: every bundled grammar's highlight captures must resolve to a face,
/// except a small set of capture names that are deliberately not visible
/// faces (spell/region markers). Catches a future grammar (or one whose
/// query changes) using capture names we don't map — the bug that left
/// markdown, HTML, CSS, YAML, Lua, etc. effectively uncolored.
#[test]
fn every_grammar_capture_resolves_to_a_face() {
    // Not visible faces: injected-region and spellcheck markers, error nodes,
    // PowerShell's whole-span `@array` / `@assignvalue` markers (coloring those
    // would paint an entire `@(...)` or assignment right-hand side), and
    // tree-sitter-make's `@clean` predicate-helper capture (always paired with
    // `@string.regex` or `@constant.builtin`).
    const ALLOWED_UNMAPPED: &[&str] = &[
        "embedded",
        "spell",
        "nospell",
        "conceal",
        "error",
        "array",
        "assignvalue",
        "clean",
    ];
    for lang in BUNDLED_LANGUAGES {
        let lang = *lang;
        let (langfn, query_src) = grammar(lang).unwrap();
        let language: Language = langfn.into();
        let query = Query::new(&language, query_src).unwrap();
        let bad: Vec<&str> = query
            .capture_names()
            .iter()
            .copied()
            .filter(|n| {
                // `none` explicitly disables highlighting; bare `markup` is
                // XML's `(CharData) @markup` body text (rendered in default
                // foreground — `markup.*` sub-captures must still map).
                *n != "none"
                    && *n != "markup"
                    && !n.starts_with('_')
                    && !ALLOWED_UNMAPPED.contains(&n.split('.').next().unwrap_or(n))
                    && face_for_capture(n).is_none()
            })
            .collect();
        assert!(
            bad.is_empty(),
            "{lang}: capture names resolve to no face (would render uncolored): {bad:?}"
        );
    }
}

/// Markdown headings and fenced code must color: the grammar's `text.*`
/// captures are aliased onto existing faces (regression for no-highlight).
#[test]
fn markdown_grammar_colors() {
    let mut h = Highlighter::for_language("markdown").unwrap();
    let rope = Rope::from_str("# Title\n\n```\ncode\n```\n");
    h.set_text(&rope);
    let spans = h.spans_in(&rope, 0..rope.len_bytes());
    let names = faces(&spans);
    assert!(
        names.contains(&"keyword"),
        "expected a heading (keyword) face, got {names:?}"
    );
    assert!(
        names.contains(&"string"),
        "expected a code (string) face, got {names:?}"
    );
}

/// A fenced ```rust block is highlighted with Rust's own grammar
/// (injection): the `fn`/`let` keywords inside the block produce a `keyword`
/// face, which the markdown grammar alone never emits.
#[test]
fn markdown_injects_fenced_code_language() {
    let mut h = Highlighter::for_language("markdown").unwrap();
    let src = "# Title\n\n```rust\nfn main() { let x = 1; }\n```\n";
    let rope = Rope::from_str(src);
    h.set_text(&rope);
    let spans = h.spans_in(&rope, 0..rope.len_bytes());

    // The `fn`/`let` keywords sit inside the code block; find a keyword span
    // whose range is within the fenced content (after the ```rust line).
    let code_start = src.find("fn main").unwrap();
    let keyword_in_code = spans
        .iter()
        .any(|s| s.face.map(Face::name) == Some("keyword") && s.range.start >= code_start);
    assert!(
        keyword_in_code,
        "expected Rust keyword highlighting inside the fenced block, got {:?}",
        shape(&spans)
    );
}

/// Injected blocks are parsed once and reused across paints; editing the
/// buffer prunes entries for blocks whose content changed.
#[test]
fn markdown_injection_spans_are_cached_per_block_content() {
    let mut h = Highlighter::for_language("markdown").unwrap();
    let src = "```rust\nfn a() {}\n```\n\n```python\ndef b(): pass\n```\n";
    let rope = Rope::from_str(src);
    h.set_text(&rope);
    let cached = |h: &Highlighter| h.injection.as_ref().unwrap().spans.borrow().len();
    let first = shape(&h.spans_in(&rope, 0..rope.len_bytes()));
    assert_eq!(cached(&h), 2);
    // A repaint hits the cache and yields identical spans.
    assert_eq!(shape(&h.spans_in(&rope, 0..rope.len_bytes())), first);
    assert_eq!(cached(&h), 2);

    // Edit the rust block: its new content is a new entry; the stale one is
    // pruned on the next change, while the untouched python block survives.
    let edited = src.replace("fn a() {}", "fn a() { let x = 1; }");
    let rope2 = Rope::from_str(&edited);
    h.set_text(&rope2);
    let spans = h.spans_in(&rope2, 0..rope2.len_bytes());
    let in_block = edited.find("let").unwrap();
    assert!(
        spans
            .iter()
            .any(|s| s.face.map(Face::name) == Some("keyword") && s.range.start == in_block),
        "edited block must be re-highlighted, got {:?}",
        shape(&spans)
    );
    h.set_text(&rope2);
    assert_eq!(cached(&h), 2, "stale rust entry pruned, live ones kept");
}

/// An unknown / untagged fence is left to the markdown grammar (no panic, no
/// injection) — only the base `text.literal`→string face applies.
#[test]
fn markdown_unknown_fence_has_no_injection() {
    let mut h = Highlighter::for_language("markdown").unwrap();
    let rope = Rope::from_str("```nonsense-lang\nx y z\n```\n");
    h.set_text(&rope);
    let spans = h.spans_in(&rope, 0..rope.len_bytes());
    let names = faces(&spans);
    assert!(
        !names.contains(&"keyword"),
        "unknown fence should not inject any grammar, got {names:?}"
    );
}

/// The `text.*` capture aliases resolve; `none` stays unmapped.
#[test]
fn markdown_text_captures_alias_to_faces() {
    assert_eq!(
        face_for_capture("text.title").map(Face::name),
        Some("keyword")
    );
    assert_eq!(
        face_for_capture("text.literal").map(Face::name),
        Some("string")
    );
    assert_eq!(
        face_for_capture("text.uri").map(Face::name),
        Some("constant")
    );
    assert_eq!(
        face_for_capture("text.reference").map(Face::name),
        Some("variable")
    );
    assert_eq!(face_for_capture("none"), None);
    // Existing dotted captures still resolve by prefix.
    assert_eq!(
        face_for_capture("punctuation.special").map(Face::name),
        Some("punctuation")
    );
}

fn shape(spans: &[HlSpan]) -> Vec<(usize, usize, Option<Face>)> {
    spans
        .iter()
        .map(|s| (s.range.start, s.range.end, s.face))
        .collect()
}

#[test]
fn scheme_grammar_loads_and_colors() {
    let rope = Rope::from_str("; a comment\n(define x \"hi\")\n");
    let mut highlighter = Highlighter::scheme().expect("Scheme grammar/query should load");
    highlighter.set_text(&rope);
    let spans = highlighter.spans_in(&rope, 0..rope.len_bytes());

    let faces = faces(&spans);
    assert!(!spans.is_empty(), "expected contiguous spans");
    assert!(
        faces.contains(&"comment"),
        "expected a comment face, got {faces:?}"
    );
    assert!(
        faces.contains(&"string"),
        "expected a string face, got {faces:?}"
    );
}

/// The Steel-aware query colors *roles*, not call position (the classic
/// Emacs/DrRacket convention): a special form (`require`) as a keyword, the
/// name a `define` introduces as a function, a Steel builtin (`displayln`)
/// as a function, a `#:kw` argument as a constant, and parens as the dim
/// `bracket` face. An ordinary, unknown call head (`bind-key`) is left
/// uncaptured so it paints with the plain foreground, same as its arguments.
#[test]
fn scheme_highlights_steel_forms() {
    let src =
        "(require \"x\")\n(define (greet n) (displayln n #:end \"!\"))\n(bind-key \"m\" 'greet)\n";
    let rope = Rope::from_str(src);
    let mut h = Highlighter::scheme().unwrap();
    h.set_text(&rope);
    let spans = h.spans_in(&rope, 0..rope.len_bytes());

    // Map: for a substring, the face covering its first byte.
    let face_at = |needle: &str| {
        let at = src.find(needle).unwrap();
        spans
            .iter()
            .find(|s| s.range.contains(&at))
            .and_then(|s| s.face.map(Face::name))
    };

    assert_eq!(face_at("require"), Some("keyword"), "Steel special form");
    assert_eq!(face_at("greet"), Some("function"), "defined name");
    assert_eq!(face_at("displayln"), Some("function"), "Steel builtin");
    assert_eq!(face_at("#:end"), Some("constant"), "keyword argument");
    assert_eq!(face_at("("), Some("bracket"), "dim bracket face");
    // An unknown user-defined call head is NOT painted as a function.
    assert_eq!(face_at("bind-key"), None, "ordinary call head stays plain");
}

/// The vendored Racket grammar loads and its query colors the same roles as
/// the Scheme one: `#lang`, special forms, defined names, builtins, keyword
/// args, and dim brackets — while ordinary call heads stay plain.
#[test]
fn racket_highlights_roles() {
    let src = "#lang racket\n(define (greet n) (printf \"~a\" n))\n(my-call 1 #:x 2)\n";
    let rope = Rope::from_str(src);
    let mut h = Highlighter::for_language("racket").expect("racket grammar/query loads");
    h.set_text(&rope);
    let spans = h.spans_in(&rope, 0..rope.len_bytes());

    let face_at = |needle: &str| {
        let at = src.find(needle).unwrap();
        spans
            .iter()
            .find(|s| s.range.contains(&at))
            .and_then(|s| s.face.map(Face::name))
    };

    assert_eq!(face_at("racket"), Some("keyword"), "#lang name");
    assert_eq!(face_at("define"), Some("keyword"), "special form");
    assert_eq!(face_at("greet"), Some("function"), "defined name");
    assert_eq!(face_at("printf"), Some("function"), "builtin");
    assert_eq!(face_at("#:x"), Some("constant"), "keyword argument");
    assert_eq!(face_at("("), Some("bracket"), "dim bracket face");
    assert_eq!(face_at("my-call"), None, "ordinary call head stays plain");
}

#[test]
fn query_captures_finds_brackets_skipping_strings() {
    // A "(" inside a string must NOT be reported as a bracket node — the
    // whole reason a script can trust the tree over raw character scanning.
    let rope = Rope::from_str("(define x \"a ( b\")\n");
    let mut h = Highlighter::scheme().unwrap();
    h.set_text(&rope);

    let caps = h
        .query_captures(&rope, "[\"(\" \")\"] @b")
        .expect("query should compile");
    // Two real parens: the opening at 0 and the closing at 17. The "(" at
    // byte 13 lives inside the string and is not a node.
    let starts: Vec<usize> = caps.iter().map(|(_, s, _, _)| *s).collect();
    assert_eq!(starts, vec![0, 17], "got {caps:?}");
    assert!(
        caps.iter()
            .all(|(name, _, _, kind)| name == "b" && (kind == "(" || kind == ")"))
    );

    // A malformed query reports failure rather than panicking.
    assert!(h.query_captures(&rope, "(((").is_none());
}

#[test]
fn node_at_reports_enclosing_chain() {
    let rope = Rope::from_str("(define x 1)\n");
    let mut h = Highlighter::scheme().unwrap();
    h.set_text(&rope);
    // Byte 8 is the `x` symbol; its chain should climb to the list and root.
    let chain = h.node_at(8);
    let kinds: Vec<&str> = chain.iter().map(|(k, _, _)| k.as_str()).collect();
    assert!(
        kinds.contains(&"list"),
        "expected a list ancestor, got {kinds:?}"
    );
    // Innermost is first, the document root last.
    assert_eq!(chain.last().map(|(k, _, _)| k.as_str()), Some("program"));
}

#[test]
fn incremental_reparse_matches_full_parse() {
    let before = Rope::from_str("(define x 1)\n");
    let after = Rope::from_str("(define x 1)\n(define y 2)\n");

    let mut h = Highlighter::scheme().unwrap();
    h.set_text(&before);
    h.apply_edit(&Edit {
        start_byte: before.len_bytes(),
        old_end_byte: before.len_bytes(),
        new_end_byte: after.len_bytes(),
        start_point: (1, 0),
        old_end_point: (1, 0),
        new_end_point: (2, 0),
    });
    h.reparse(&after);
    let incremental = h.spans_in(&after, 0..after.len_bytes());

    let mut fresh = Highlighter::scheme().unwrap();
    fresh.set_text(&after);
    let full = fresh.spans_in(&after, 0..after.len_bytes());

    assert_eq!(
        shape(&incremental),
        shape(&full),
        "incremental must match full parse"
    );
}

#[test]
fn range_restricted_query_matches_the_full_slice() {
    // Querying just the second line should give the same spans (offset-wise)
    // as slicing the full-buffer spans to that range.
    let rope = Rope::from_str("(define x 1)\n; comment here\n(define y 2)\n");
    let mut h = Highlighter::scheme().unwrap();
    h.set_text(&rope);

    let line2 = 13..28; // the comment line's byte range
    let restricted = h.spans_in(&rope, line2.clone());
    assert!(
        faces(&restricted).contains(&"comment"),
        "range query should still see the comment"
    );
    // Spans stay within the requested range.
    assert!(
        restricted
            .iter()
            .all(|s| s.range.start >= line2.start && s.range.end <= line2.end)
    );
}

#[test]
fn tree_comment_ranges_extracts_and_clips_comments_across_languages() {
    let rust_src =
        "fn foo() {}\n// line comment\nlet x = \"not // a comment\";\n/* block\ncomment */\n";
    let rust_tree = parse_tree("rust", rust_src).unwrap();
    let all = tree_comment_ranges(&rust_tree, 0, rust_src.len());
    let texts: Vec<&str> = all.iter().map(|&(s, e)| &rust_src[s..e]).collect();
    assert_eq!(texts, vec!["// line comment", "/* block\ncomment */"]);

    // Range pruning & clamping: only the overlapping slice of the block comment.
    let block_start = rust_src.find("/* block").unwrap();
    let partial = tree_comment_ranges(&rust_tree, block_start + 3, rust_src.len());
    assert_eq!(partial.len(), 1);
    assert_eq!(&rust_src[partial[0].0..partial[0].1], "block\ncomment */");

    let py_src = "def f():\n    # python comment\n    return '# not a comment'\n";
    let py_tree = parse_tree("python", py_src).unwrap();
    let py_comments: Vec<&str> = tree_comment_ranges(&py_tree, 0, py_src.len())
        .into_iter()
        .map(|(s, e)| &py_src[s..e])
        .collect();
    assert_eq!(py_comments, vec!["# python comment"]);

    let scm_src = "(define x 1)\n;; scheme comment\n";
    let scm_tree = parse_tree("scheme", scm_src).unwrap();
    let scm_comments: Vec<&str> = tree_comment_ranges(&scm_tree, 0, scm_src.len())
        .into_iter()
        .map(|(s, e)| &scm_src[s..e])
        .collect();
    assert_eq!(scm_comments, vec![";; scheme comment"]);
}

/// Regression test for a `tree-sitter-ruby` 0.23.1 external-scanner bug found
/// by `parse_and_highlight` fuzzing: a heredoc delimiter >= 256 bytes overflowed
/// the u8 length field in `serialize()` and triggered `assert(size == length)`
/// (SIGABRT) in `deserialize()`.
#[test]
fn ruby_long_heredoc_delimiter_does_not_abort() {
    let mut h = Highlighter::for_language("ruby").unwrap();

    // Bare >255-byte heredoc delimiter.
    let delim = "A".repeat(300);
    let src = format!("<<~{delim}\ncontent\n{delim}\n");
    let rope = Rope::from_str(&src);
    h.set_text(&rope);
    let spans = h.spans_in(&rope, 0..rope.len_bytes());
    assert!(!spans.is_empty());

    // Multi-line backtick-quoted delimiter >255 bytes (shape of fuzz crash).
    let long_backtick = format!("<<`s?l\n{}\n`", "\u{FFFD}".repeat(120));
    let rope2 = Rope::from_str(&long_backtick);
    h.set_text(&rope2);
    let spans2 = h.spans_in(&rope2, 0..rope2.len_bytes());
    assert!(!spans2.is_empty());
}
