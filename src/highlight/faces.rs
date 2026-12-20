//! Syntax highlight face taxonomy and tree-sitter capture mapping.

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum Face {
    Comment,
    String,
    Keyword,
    Function,
    Number,
    Constant,
    Type,
    Operator,
    Punctuation,
    Variable,
    /// Brackets/parens. Distinct from `Punctuation` so themes can render the
    /// structural delimiters a touch dimmer than ordinary punctuation. Fed by
    /// the `@punctuation.bracket` capture (see `face_for_capture`).
    Bracket,
}

impl Face {
    /// The theme face name.
    pub fn name(self) -> &'static str {
        match self {
            Face::Comment => "comment",
            Face::String => "string",
            Face::Keyword => "keyword",
            Face::Function => "function",
            Face::Number => "number",
            Face::Constant => "constant",
            Face::Type => "type",
            Face::Operator => "operator",
            Face::Punctuation => "punctuation",
            Face::Variable => "variable",
            Face::Bracket => "bracket",
        }
    }

    /// The face a capture's base name (`string` of `string.special`) names
    /// directly, if any.
    pub(super) fn from_base(base: &str) -> Option<Face> {
        Some(match base {
            "comment" => Face::Comment,
            "string" => Face::String,
            "keyword" => Face::Keyword,
            "function" => Face::Function,
            "number" => Face::Number,
            "constant" => Face::Constant,
            "type" => Face::Type,
            "operator" => Face::Operator,
            "punctuation" => Face::Punctuation,
            "variable" => Face::Variable,
            "bracket" => Face::Bracket,
            _ => return None,
        })
    }
}
