//! LSP wire-type parsing (diagnostics, completion, hover, symbols, edits, actions, tokens).

use serde::Deserialize;
use serde_json::Value;

use super::Severity;
use super::capabilities::RawDiagnostic;
use super::uri::normalize_uri;

/// An LSP `Position`: a line and a UTF-16 column. On the wire, missing
/// fields default to 0 (the same lossy behavior as the manual
/// `as_u64().unwrap_or(0)` digs this replaced).
#[derive(serde::Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct Position {
    #[serde(default)]
    pub line: usize,
    #[serde(default)]
    pub character: usize,
}

impl Position {
    pub const fn new(line: usize, character: usize) -> Self {
        Position { line, character }
    }
}

/// From a [`Buffer::byte_to_position`](crate::buffer::Buffer::byte_to_position)
/// `(line, utf16_col)` pair.
impl From<(usize, usize)> for Position {
    fn from((line, character): (usize, usize)) -> Self {
        Position { line, character }
    }
}

/// An LSP `Range` on the wire. `start`/`end` default so a missing or malformed
/// endpoint becomes `(0, 0)` — matching the old per-field `unwrap_or(0)` digs.
#[derive(serde::Deserialize, Default)]
struct WireRange {
    #[serde(default)]
    start: Position,
    #[serde(default)]
    end: Position,
}

impl From<WireRange> for (Position, Position) {
    fn from(r: WireRange) -> (Position, Position) {
        (r.start, r.end)
    }
}

/// A `Diagnostic` on the wire — just the fields we consume. A missing/malformed
/// field takes its default, matching the old per-field `unwrap_or` digs.
#[derive(serde::Deserialize, Default)]
struct WireDiagnostic {
    #[serde(default)]
    range: WireRange,
    severity: Option<u64>,
    #[serde(default)]
    message: String,
}

/// Parse a `textDocument/publishDiagnostics` params object into `(uri, diags)`.
pub fn parse_diagnostics(params: &Value) -> (String, Vec<RawDiagnostic>) {
    let uri = normalize_uri(params["uri"].as_str().unwrap_or_default());
    let diagnostics = params["diagnostics"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .map(|d| {
                    let wire: WireDiagnostic = WireDiagnostic::deserialize(d).unwrap_or_default();
                    let (start, end) = wire.range.into();
                    RawDiagnostic {
                        start,
                        end,
                        severity: wire.severity.map_or(Severity::Error, Severity::from_wire),
                        message: wire.message,
                        raw: d.clone(),
                    }
                })
                .collect()
        })
        .unwrap_or_default();
    (uri, diagnostics)
}

/// A completion candidate with the extra metadata servers provide.
#[derive(Clone, Debug)]
pub struct CompletionItem {
    /// What the user sees / filters on.
    pub label: String,
    /// What's inserted on accept (often the same as `label`).
    pub insert_text: String,
    /// Signature / parameters / type, e.g. `(x: i32) -> bool` (from
    /// `labelDetails` or `detail`).
    pub detail: Option<String>,
    /// A short kind tag, e.g. `fn`, `var`, `kw`, `type`.
    pub kind: Option<String>,
    /// Documentation (plain text), filled in by `completionItem/resolve`.
    pub documentation: Option<String>,
    /// Edits applied alongside the insertion on accept — e.g. an auto-added
    /// `use`/import. May arrive in the initial response or via resolve.
    pub additional_edits: Vec<TextEdit>,
    /// The raw item JSON, echoed back verbatim to `completionItem/resolve`
    /// (kept as a `Value` so integer fields stay integers).
    pub data: Value,
    /// Whether this item has been through `completionItem/resolve`.
    pub resolved: bool,
}

/// Extract completion items from a `textDocument/completion` result.
pub fn parse_completion(result: &Value) -> Vec<CompletionItem> {
    // Result is either `CompletionItem[]` or `{ items: CompletionItem[] }`.
    result
        .as_array()
        .or_else(|| result["items"].as_array())
        .map(|arr| arr.iter().filter_map(parse_completion_item).collect())
        .unwrap_or_default()
}

/// A `CompletionItem` on the wire — the fields we consume, typed. Two fields
/// stay raw `Value`s because they're genuinely polymorphic: `documentation`
/// (string-or-`MarkupContent`) and `additionalTextEdits` (parsed by the shared
/// [`parse_text_edits`]). The original JSON is kept separately as
/// [`CompletionItem::data`] to echo back to `completionItem/resolve`.
#[derive(serde::Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct WireCompletionItem {
    label: Option<String>,
    insert_text: Option<String>,
    /// `TextEdit` or `InsertReplaceEdit` — both carry `newText`.
    text_edit: Option<WireNewText>,
    kind: Option<u64>,
    #[serde(default)]
    documentation: Value,
    #[serde(default)]
    additional_text_edits: Value,
    #[serde(default)]
    label_details: WireLabelDetails,
    detail: Option<String>,
}

#[derive(serde::Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct WireNewText {
    new_text: Option<String>,
}

#[derive(serde::Deserialize, Default)]
struct WireLabelDetails {
    detail: Option<String>,
    description: Option<String>,
}

impl WireCompletionItem {
    /// The signature/type annotation, preferring `labelDetails` (params +
    /// return or module) and falling back to `detail`.
    fn signature(&self) -> Option<String> {
        let detail = self.label_details.detail.as_deref().unwrap_or("");
        let description = self.label_details.description.as_deref().unwrap_or("");
        let combined = format!("{detail} {description}");
        let combined = combined.trim();
        if !combined.is_empty() {
            return Some(combined.to_string());
        }
        self.detail.clone().filter(|s| !s.is_empty())
    }
}

fn parse_completion_item(item: &Value) -> Option<CompletionItem> {
    // Completion labels and detail annotations render as a single popup line
    // (`shape_line`, which panics on an embedded newline) — and servers like
    // ocamllsp put multi-line type signatures in `detail`.
    use crate::util::single_line;
    let wire: WireCompletionItem = WireCompletionItem::deserialize(item).ok()?;
    let detail = wire.signature().map(|d| single_line(&d));
    let raw_label = wire.label?;
    // `insert_text` goes into the buffer, so fall back to the *raw* label; the
    // display `label` is collapsed to a single line for the popup.
    // Per the spec, `textEdit` wins over `insertText` when both are present.
    let insert_text = wire
        .text_edit
        .and_then(|e| e.new_text)
        .or(wire.insert_text)
        .unwrap_or_else(|| raw_label.clone());
    let label = single_line(&raw_label);
    let kind = wire.kind.and_then(completion_kind).map(str::to_string);
    Some(CompletionItem {
        label,
        insert_text,
        detail,
        kind,
        documentation: parse_documentation(&wire.documentation),
        additional_edits: parse_text_edits(&wire.additional_text_edits),
        data: item.clone(),
        resolved: false,
    })
}

/// Merge a `completionItem/resolve` result into `item` — servers fill in
/// `documentation` and `additionalTextEdits` (auto-imports) lazily.
pub fn merge_resolved_completion(item: &mut CompletionItem, resolved: &Value) {
    let wire: WireCompletionItem = WireCompletionItem::deserialize(resolved).unwrap_or_default();
    if let Some(doc) = parse_documentation(&wire.documentation) {
        item.documentation = Some(doc);
    }
    let edits = parse_text_edits(&wire.additional_text_edits);
    if !edits.is_empty() {
        item.additional_edits = edits;
    }
    if let Some(detail) = wire.signature() {
        // Same single-line rule as `parse_completion_item`: the popup can't
        // render an embedded newline.
        item.detail = Some(crate::util::single_line(&detail));
    }
    item.resolved = true;
}

/// Plain text of a `documentation` field (a string or a `MarkupContent`).
pub fn parse_documentation(value: &Value) -> Option<String> {
    let text = match value {
        Value::String(s) => s.clone(),
        Value::Object(_) => value["value"].as_str().unwrap_or("").to_string(),
        _ => String::new(),
    };
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_string())
}

/// The result of `textDocument/prepareRename`: whether the position is
/// renameable, and the server's placeholder/range if given.
#[derive(Clone, Debug, PartialEq)]
pub struct PrepareRename {
    pub placeholder: Option<String>,
    pub range: Option<(Position, Position)>,
}

/// A `prepareRename` result on the wire (`null` fails every variant).
#[derive(serde::Deserialize)]
#[serde(untagged)]
enum WirePrepareRename {
    /// `{ defaultBehavior }` — renameable, the client picks the range.
    #[serde(rename_all = "camelCase")]
    Default { default_behavior: bool },
    /// `{ range?, placeholder }`.
    Placeholder {
        placeholder: String,
        range: Option<WireRange>,
    },
    /// A bare `Range`.
    Range {
        start: Position,
        #[serde(default)]
        end: Position,
    },
}

/// Parse a `prepareRename` result: `Range` | `{range, placeholder}` |
/// `{defaultBehavior:true}` | `null`. `None` ⇒ not renameable here.
pub fn parse_prepare_rename(result: &Value) -> Option<PrepareRename> {
    match WirePrepareRename::deserialize(result).ok()? {
        WirePrepareRename::Default { default_behavior } => {
            default_behavior.then_some(PrepareRename {
                placeholder: None,
                range: None,
            })
        }
        WirePrepareRename::Placeholder { placeholder, range } => Some(PrepareRename {
            placeholder: Some(placeholder),
            range: range.map(Into::into),
        }),
        WirePrepareRename::Range { start, end } => Some(PrepareRename {
            placeholder: None,
            range: Some((start, end)),
        }),
    }
}

/// A code lens: where it sits, its title (if the command is already present),
/// and the raw lens (echoed to `codeLens/resolve` when the command is missing).
#[derive(Clone, Debug)]
pub struct CodeLens {
    pub line: usize,
    pub character: usize,
    pub title: Option<String>,
    pub data: Value,
}

/// A `CodeLens` on the wire — position plus the (possibly absent) command title.
#[derive(serde::Deserialize, Default)]
struct WireCodeLens {
    #[serde(default)]
    range: WireRange,
    command: Option<WireCommandTitle>,
}

#[derive(serde::Deserialize, Default)]
struct WireCommandTitle {
    title: Option<String>,
}

/// Parse a `textDocument/codeLens` result.
pub fn parse_code_lenses(result: &Value) -> Vec<CodeLens> {
    result
        .as_array()
        .map(|arr| {
            arr.iter()
                .map(|lens| {
                    let wire: WireCodeLens = WireCodeLens::deserialize(lens).unwrap_or_default();
                    CodeLens {
                        line: wire.range.start.line,
                        character: wire.range.start.character,
                        title: wire.command.and_then(|c| c.title),
                        data: lens.clone(),
                    }
                })
                .collect()
        })
        .unwrap_or_default()
}

/// The title of a resolved code lens (`codeLens/resolve` fills in `command`).
pub fn parse_code_lens_title(resolved: &Value) -> Option<String> {
    WireCodeLens::deserialize(resolved).ok()?.command?.title
}

/// Map an LSP `CompletionItemKind` to a short tag.
fn completion_kind(kind: u64) -> Option<&'static str> {
    Some(match kind {
        2 | 3 => "fn",           // Method / Function
        4 => "ctor",             // Constructor
        5 | 10 => "field",       // Field / Property
        6 => "var",              // Variable
        7 | 8 | 22 => "type",    // Class / Interface / Struct
        9 => "mod",              // Module
        14 => "kw",              // Keyword
        21 => "const",           // Constant
        12 | 13 | 20 => "value", // Value / Enum / EnumMember
        _ => return None,
    })
}

/// A source location: a document URI and a `(line, utf16-col)` range. Used for
/// go-to-definition and friends, references, and symbols.
#[derive(Clone, Debug, PartialEq)]
pub struct Location {
    pub uri: String,
    pub start: Position,
    pub end: Position,
}

/// One definition/references/etc. target on the wire.
#[derive(serde::Deserialize)]
#[serde(untagged)]
enum WireAnyLocation {
    /// `LocationLink` (link-support responses): `targetUri` plus a
    /// `targetSelectionRange` (the identifier) / `targetRange` (the whole def).
    #[serde(rename_all = "camelCase")]
    Link {
        target_uri: String,
        target_selection_range: Option<WireRange>,
        #[serde(default)]
        target_range: WireRange,
    },
    /// Plain `Location`.
    Plain {
        uri: String,
        #[serde(default)]
        range: WireRange,
    },
}

impl From<WireAnyLocation> for Location {
    fn from(wire: WireAnyLocation) -> Location {
        let (uri, range) = match wire {
            WireAnyLocation::Link {
                target_uri,
                target_selection_range,
                target_range,
            } => (target_uri, target_selection_range.unwrap_or(target_range)),
            WireAnyLocation::Plain { uri, range } => (uri, range),
        };
        let (start, end) = range.into();
        Location { uri, start, end }
    }
}

/// Parse a definition/references/etc. result, which may be `null`, a single
/// `Location`, an array of `Location`, or an array of `LocationLink`. A
/// malformed array entry is skipped.
pub fn parse_locations(result: &Value) -> Vec<Location> {
    let one = |v: &Value| WireAnyLocation::deserialize(v).ok().map(Location::from);
    match result {
        Value::Array(arr) => arr.iter().filter_map(one).collect(),
        v => one(v).into_iter().collect(),
    }
}

/// Hover `contents` on the wire: a string, a `MarkupContent` /
/// `MarkedString` object, or an array of those. Anything else renders empty.
#[derive(serde::Deserialize)]
#[serde(untagged)]
enum WireHoverContents {
    Plain(String),
    Many(Vec<WireHoverContents>),
    /// `MarkupContent { kind, value }` or `MarkedString { language, value }`.
    Markup {
        #[serde(default)]
        value: String,
    },
    Other(serde::de::IgnoredAny),
}

impl WireHoverContents {
    fn render(self) -> String {
        match self {
            WireHoverContents::Plain(s) | WireHoverContents::Markup { value: s } => s,
            WireHoverContents::Many(items) => items
                .into_iter()
                .map(WireHoverContents::render)
                .collect::<Vec<_>>()
                .join("\n"),
            WireHoverContents::Other(_) => String::new(),
        }
    }
}

/// Plain-text rendering of a `Hover` result (`contents` may be a string, a
/// `MarkupContent`, a `MarkedString`, or an array of those). `None` when empty.
pub fn parse_hover(result: &Value) -> Option<String> {
    let text = WireHoverContents::deserialize(&result["contents"])
        .map_or_else(|_| String::new(), WireHoverContents::render);
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_string())
}

/// A document/workspace symbol, flattened from the (possibly nested) response.
#[derive(Clone, Debug, PartialEq)]
pub struct SymbolInfo {
    pub name: String,
    pub kind: u64,
    pub uri: String,
    pub start: Position,
    pub container: String,
    /// Nesting depth (0 = top level) — for indentation in the list.
    pub depth: usize,
}

/// A `DocumentSymbol | SymbolInformation` on the wire: a flat
/// `SymbolInformation` carries its own `location`, a hierarchical
/// `DocumentSymbol` only ranges + `children`.
#[derive(serde::Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct WireSymbol {
    #[serde(default)]
    name: String,
    #[serde(default)]
    kind: u64,
    location: Option<WireLocation>,
    container_name: Option<String>,
    #[serde(default)]
    range: WireRange,
    selection_range: Option<WireRange>,
    #[serde(default)]
    children: Vec<WireSymbol>,
}

#[derive(serde::Deserialize, Default)]
struct WireLocation {
    uri: Option<String>,
    #[serde(default)]
    range: WireRange,
}

/// Parse a `documentSymbol` (nested `DocumentSymbol[]` or flat
/// `SymbolInformation[]`) or `workspace/symbol` result. `fallback_uri` is used
/// for `DocumentSymbol`s, which carry only ranges, not URIs.
pub fn parse_symbols(result: &Value, fallback_uri: &str) -> Vec<SymbolInfo> {
    fn push(
        item: WireSymbol,
        fallback_uri: &str,
        container: &str,
        depth: usize,
        out: &mut Vec<SymbolInfo>,
    ) {
        if let Some(loc) = item.location {
            // `SymbolInformation`: a flat item carrying its own location.
            out.push(SymbolInfo {
                name: item.name,
                kind: item.kind,
                uri: loc.uri.unwrap_or_else(|| fallback_uri.to_string()),
                start: loc.range.start,
                container: item.container_name.unwrap_or_else(|| container.to_string()),
                depth,
            });
        } else {
            // `DocumentSymbol`: hierarchical, ranges only. Prefer the narrower
            // `selectionRange` (the identifier) over the whole definition.
            let range = item.selection_range.unwrap_or(item.range);
            out.push(SymbolInfo {
                name: item.name.clone(),
                kind: item.kind,
                uri: fallback_uri.to_string(),
                start: range.start,
                container: container.to_string(),
                depth,
            });
            for child in item.children {
                push(child, fallback_uri, &item.name, depth + 1, out);
            }
        }
    }
    let mut out = Vec::new();
    if let Some(arr) = result.as_array() {
        for item in arr {
            if let Ok(sym) = WireSymbol::deserialize(item) {
                push(sym, fallback_uri, "", 0, &mut out);
            }
        }
    }
    out
}

/// A short name for an LSP `SymbolKind`, for display in the symbol list.
pub fn symbol_kind_name(kind: u64) -> &'static str {
    match kind {
        1 => "file",
        2 => "module",
        3 => "namespace",
        4 => "package",
        5 => "class",
        6 => "method",
        7 => "property",
        8 => "field",
        9 => "ctor",
        10 => "enum",
        11 => "interface",
        12 => "fn",
        13 => "var",
        14 => "const",
        15 => "string",
        16 => "number",
        17 => "bool",
        18 => "array",
        23 => "struct",
        26 => "type",
        _ => "sym",
    }
}

/// A single text edit in LSP `(line, utf16-col)` coordinates.
#[derive(Clone, Debug, PartialEq)]
pub struct TextEdit {
    pub start: Position,
    pub end: Position,
    pub new_text: String,
}

/// A `TextEdit` on the wire. `range` is required (an edit without one is
/// meaningless and is skipped, as before); a missing `newText` deletes.
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireTextEdit {
    range: WireRange,
    #[serde(default)]
    new_text: String,
}

fn parse_one_edit(v: &Value) -> Option<TextEdit> {
    let edit: WireTextEdit = WireTextEdit::deserialize(v).ok()?;
    let (start, end) = edit.range.into();
    Some(TextEdit {
        start,
        end,
        new_text: edit.new_text,
    })
}

/// Parse a `TextEdit[]` (e.g. a `formatting` response).
pub fn parse_text_edits(result: &Value) -> Vec<TextEdit> {
    result
        .as_array()
        .map(|arr| arr.iter().filter_map(parse_one_edit).collect())
        .unwrap_or_default()
}

/// A workspace edit: per-document text edits. File create/rename/delete
/// operations in `documentChanges` are ignored (we only apply text edits).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct WorkspaceEdit {
    pub changes: Vec<(String, Vec<TextEdit>)>,
}

/// Parse a `WorkspaceEdit` from either the newer `documentChanges` array or the
/// older `changes` map.
pub fn parse_workspace_edit(result: &Value) -> WorkspaceEdit {
    let mut changes = Vec::new();
    if let Some(arr) = result["documentChanges"].as_array() {
        for dc in arr {
            // Only `TextDocumentEdit`s have an `edits` array; skip file ops.
            if let Some(uri) = dc["textDocument"]["uri"].as_str() {
                let edits = parse_text_edits(&dc["edits"]);
                if !edits.is_empty() {
                    changes.push((uri.to_string(), edits));
                }
            }
        }
    } else if let Some(map) = result["changes"].as_object() {
        for (uri, edits) in map {
            let edits = parse_text_edits(edits);
            if !edits.is_empty() {
                changes.push((uri.clone(), edits));
            }
        }
    }
    WorkspaceEdit { changes }
}

/// A code action: a title plus an optional inline `WorkspaceEdit` and/or a
/// server `command` to run via `workspace/executeCommand`.
#[derive(Clone, Debug, PartialEq)]
pub struct CodeAction {
    pub title: String,
    pub edit: Option<WorkspaceEdit>,
    /// `(command, arguments)` for `workspace/executeCommand`.
    pub command: Option<(String, Value)>,
    /// The raw `CodeAction` literal when it arrived without an `edit`: the
    /// server may fill the edit in lazily, so applying it first round-trips
    /// this through `codeAction/resolve`. `None` for bare `Command`s and for
    /// actions that already carry their edit.
    pub resolve: Option<Value>,
}

/// A `Command | CodeAction` on the wire. `edit` (a `WorkspaceEdit`, itself two
/// shapes — see [`parse_workspace_edit`]) and `command` (a bare string on a
/// `Command`, a nested object on a `CodeAction`) are genuinely polymorphic, so
/// they stay raw `Value`s.
#[derive(serde::Deserialize, Default)]
struct WireCodeAction {
    title: Option<String>,
    #[serde(default)]
    edit: Value,
    #[serde(default)]
    command: Value,
    #[serde(default)]
    arguments: Value,
}

/// Parse a `(Command | CodeAction)[]` result.
pub fn parse_code_actions(result: &Value) -> Vec<CodeAction> {
    let Some(arr) = result.as_array() else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|item| {
            let wire: WireCodeAction = WireCodeAction::deserialize(item).ok()?;
            let title = wire.title?;
            // A bare `Command` has a string `command`; a `CodeAction` may have an
            // `edit` and/or a nested `command` object.
            let (edit, command, resolve) = if let Value::String(cmd) = &wire.command {
                (None, Some((cmd.clone(), wire.arguments)), None)
            } else {
                let edit = (!wire.edit.is_null()).then(|| parse_workspace_edit(&wire.edit));
                let command = wire.command["command"]
                    .as_str()
                    .map(|c| (c.to_string(), wire.command["arguments"].clone()));
                let resolve = edit.is_none().then(|| item.clone());
                (edit, command, resolve)
            };
            Some(CodeAction {
                title,
                edit,
                command,
                resolve,
            })
        })
        .collect()
}

/// One decoded semantic token: `(line, start_char, length, type_name)` in LSP
/// coordinates (UTF-16 column).
pub type SemanticToken = (usize, usize, usize, String);

/// Decode a `semanticTokens/full` result. The `data` array is groups of five
/// integers — `[deltaLine, deltaStartChar, length, tokenType, tokenModifiers]`
/// — delta-encoded against the previous token (same line ⇒ delta column adds,
/// new line ⇒ column resets). `legend` maps `tokenType` ids to names.
/// Decode an already-extracted packed `data` array (used after a delta merge).
pub fn decode_semantic_data(data: &[i64], legend: &[String]) -> Vec<SemanticToken> {
    let mut tokens = Vec::new();
    let (mut line, mut col) = (0usize, 0usize);
    for group in data.as_chunks::<5>().0 {
        let delta_line = group[0].max(0) as usize;
        let delta_start = group[1].max(0) as usize;
        let length = group[2].max(0) as usize;
        let token_type = group[3].max(0) as usize;
        if delta_line > 0 {
            line += delta_line;
            col = delta_start;
        } else {
            col += delta_start;
        }
        let name = legend.get(token_type).cloned().unwrap_or_default();
        tokens.push((line, col, length, name));
    }
    tokens
}

/// The packed `data` integer array from a `semanticTokens` result.
pub fn semantic_data(result: &Value) -> Vec<i64> {
    result["data"]
        .as_array()
        .map(|a| a.iter().map(|v| v.as_i64().unwrap_or(0)).collect())
        .unwrap_or_default()
}

/// A `semanticTokens` result's `resultId` (for follow-up delta requests).
pub fn semantic_result_id(result: &Value) -> Option<String> {
    result["resultId"].as_str().map(str::to_string)
}

/// Apply a `semanticTokens/full/delta` result to the previous packed `data`.
/// A delta result has `edits: [{start, deleteCount, data}]` splicing the array;
/// a full result (no `edits`) just carries fresh `data`.
pub fn apply_semantic_delta(prev: &[i64], result: &Value) -> Vec<i64> {
    let Some(edits) = result["edits"].as_array() else {
        return semantic_data(result); // server sent a full set instead
    };
    let mut data = prev.to_vec();
    // Apply edits high-offset-first so earlier splices don't shift later ones.
    let mut edits: Vec<&Value> = edits.iter().collect();
    edits.sort_by_key(|e| std::cmp::Reverse(e["start"].as_u64().unwrap_or(0)));
    for edit in edits {
        let start = edit["start"].as_u64().unwrap_or(0) as usize;
        let delete = edit["deleteCount"].as_u64().unwrap_or(0) as usize;
        let new: Vec<i64> = edit["data"]
            .as_array()
            .map(|a| a.iter().map(|v| v.as_i64().unwrap_or(0)).collect())
            .unwrap_or_default();
        // Both counts are the server's: saturate so a bogus `deleteCount`
        // (u64::MAX) clamps to the end instead of wrapping below `start`.
        let start = start.min(data.len());
        let end = start.saturating_add(delete).min(data.len());
        data.splice(start..end, new);
    }
    data
}

/// Which way a call hierarchy is walked: callers (`incomingCalls`) or callees
/// (`outgoingCalls`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CallDirection {
    Incoming,
    Outgoing,
}

impl CallDirection {
    /// The field of each call holding the other end's `CallHierarchyItem`.
    pub fn key(self) -> &'static str {
        match self {
            CallDirection::Incoming => "from",
            CallDirection::Outgoing => "to",
        }
    }

    /// Title-case name, for the results buffer header.
    pub fn label(self) -> &'static str {
        match self {
            CallDirection::Incoming => "Incoming",
            CallDirection::Outgoing => "Outgoing",
        }
    }

    /// The second-leg request method.
    pub fn method(self) -> &'static str {
        match self {
            CallDirection::Incoming => "callHierarchy/incomingCalls",
            CallDirection::Outgoing => "callHierarchy/outgoingCalls",
        }
    }
}

/// Extract call locations from a `callHierarchy/incomingCalls` or
/// `outgoingCalls` result. Each call's item contributes a
/// `Location` (its `selectionRange`, falling back to `range`) plus name via the
/// returned `(name, Location)` pairs.
pub fn parse_call_hierarchy(result: &Value, direction: CallDirection) -> Vec<(String, Location)> {
    /// The `CallHierarchyItem` inside an incoming/outgoing call.
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct WireHierarchyItem {
        name: Option<String>,
        #[serde(default)]
        uri: String,
        #[serde(default)]
        range: WireRange,
        selection_range: Option<WireRange>,
    }

    let Some(arr) = result.as_array() else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|call| {
            let item: WireHierarchyItem =
                WireHierarchyItem::deserialize(call.get(direction.key())?).ok()?;
            // Prefer the narrower `selectionRange` (the identifier).
            let range = item.selection_range.unwrap_or(item.range);
            Some((
                item.name.unwrap_or_else(|| "?".to_string()),
                Location {
                    uri: item.uri,
                    start: range.start,
                    end: range.end,
                },
            ))
        })
        .collect()
}

/// The active signature from a `signatureHelp` result, as a single line. `None`
/// when there are no signatures.
pub fn parse_signature_help(result: &Value) -> Option<String> {
    let sigs = result["signatures"].as_array()?;
    if sigs.is_empty() {
        return None;
    }
    let active = result["activeSignature"].as_u64().unwrap_or(0) as usize;
    let sig = sigs.get(active).or_else(|| sigs.first())?;
    sig["label"].as_str().map(str::to_string)
}

/// Apply LSP `TextEdit`s to `text`, returning the new text. Edits are applied
/// last-position-first so earlier byte offsets stay valid as we splice.
pub fn apply_edits_to_text(text: &str, edits: &[TextEdit]) -> String {
    let buf = crate::buffer::Buffer::new(text);
    let mut spans: Vec<(usize, usize, usize, &str)> = edits
        .iter()
        .enumerate()
        .map(|(i, e)| {
            let a = buf.position_to_byte(e.start.line, e.start.character);
            let b = buf.position_to_byte(e.end.line, e.end.character);
            (a.min(b), a.max(b), i, e.new_text.as_str())
        })
        .collect();
    // One forward pass over the original text, ascending by start. Ties (e.g.
    // several inserts at one position, or a replace and an insert sharing a
    // start) go in array order, so the result reads in array order, as the LSP
    // spec requires — in either order of the replace and the insert. A span
    // overlapping one already applied (a server bug) is clipped to the text
    // after it rather than splicing into replaced text (which could split a
    // UTF-8 sequence and panic).
    spans.sort_by(|a, b| a.0.cmp(&b.0).then(a.2.cmp(&b.2)));
    let mut out = String::with_capacity(text.len());
    let mut cursor = 0;
    for (start, end, _, new) in spans {
        let start = start.clamp(cursor, text.len());
        let end = end.clamp(start, text.len());
        out.push_str(&text[cursor..start]);
        out.push_str(new);
        cursor = end;
    }
    out.push_str(&text[cursor..]);
    out
}
