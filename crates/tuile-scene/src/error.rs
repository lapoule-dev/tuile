// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! Refusals. Each one is typed and names the node it is about, so an
//! author — or a program, or a model correcting a scene — can find the line
//! and the reason without reading prose.

use std::fmt;

use crate::path::Path;

/// A document refused: where, and why.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
#[error("{path}: {kind}")]
pub struct SceneError {
    /// The node refused. For a syntax error, the node being read when the
    /// text stopped making sense, which may be the root.
    pub path: Path,
    pub kind: ErrorKind,
}

impl SceneError {
    pub fn new(path: Path, kind: ErrorKind) -> Self {
        Self { path, kind }
    }
}

/// The two notations of a document.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Notation {
    Json,
    Yaml,
}

impl Notation {
    /// The notation a file's name says: `.json`, or `.yaml` and `.yml`.
    pub fn of_file(path: &std::path::Path) -> Option<Self> {
        match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
            "json" => Some(Self::Json),
            "yaml" | "yml" => Some(Self::Yaml),
            _ => None,
        }
    }
}

impl fmt::Display for Notation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Notation::Json => "JSON",
            Notation::Yaml => "YAML",
        })
    }
}

/// What kind of node was found where another was expected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Found {
    Null,
    Bool,
    Number,
    String,
    List,
    Map,
}

impl fmt::Display for Found {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Found::Null => "nothing (null)",
            Found::Bool => "a boolean",
            Found::Number => "a number",
            Found::String => "a string",
            Found::List => "a list",
            Found::Map => "a map",
        })
    }
}

/// Why a document was refused.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
#[non_exhaustive]
pub enum ErrorKind {
    /// The text is not well-formed in its notation.
    #[error("not well-formed {notation}: {message} (line {line}, column {column})")]
    Syntax {
        notation: Notation,
        line: usize,
        column: usize,
        message: String,
    },
    /// A map holds the same key twice — refused in both notations.
    #[error("the key `{key}` is written twice")]
    DuplicateKey { key: String },
    /// A YAML anchor or alias: naming and reuse are `define`'s work.
    #[error("YAML anchors, aliases and merge keys are not in the profile: a part is named and reused with `define`")]
    YamlAnchor,
    /// A YAML tag (`!!str`, `!thing`).
    #[error("YAML tags are not in the profile")]
    YamlTag,
    /// More than one YAML document in the text.
    #[error("one document per file")]
    YamlMultipleDocuments,
    /// A YAML key that is a list or a map.
    #[error("a key is a string, never a list or a map")]
    YamlComplexKey,
    /// `.inf`, `.nan` or a number too large for a double.
    #[error("`{text}` is not a finite number: a document carries none")]
    NotFinite { text: String },
    /// Lists and maps nested deeper than the readers follow.
    #[error("nested deeper than {limit} levels")]
    TooDeep { limit: usize },
    /// A key the model does not know at this place.
    #[error("unknown field `{field}`; expected one of: {}", .expected.join(", "))]
    UnknownField {
        field: String,
        expected: &'static [&'static str],
    },
    /// A key, a word or a form the language's design has, that this
    /// version of the model does not read yet. Refused by capability, not
    /// misread.
    #[error("{what} is in the design of the scene language but not in this version of the model")]
    NotInThisVersion { what: String },
    /// A required key is absent.
    #[error("`{field}` is required here")]
    Missing { field: &'static str },
    /// A node of the wrong kind.
    #[error("expected {expected}, found {found}")]
    WrongType {
        expected: &'static str,
        found: Found,
    },
    /// A number where the schema says a string: a version or an identifier
    /// that looks like a number must be quoted.
    #[error("expected a string, found the number {number}: a value that looks like a number is quoted where the schema says a string")]
    NumberForString { number: String },
    /// A word that is not one of those allowed here.
    #[error("`{found}` is not one of: {}", .expected.join(", "))]
    UnknownWord {
        found: String,
        expected: &'static [&'static str],
    },
    /// `scene:` names a version of the language this model does not read.
    #[error(
        "version {found} of the scene language is not known; this model reads version {supported}"
    )]
    UnsupportedVersion { found: String, supported: u32 },
    /// A number outside the range in which it still means something.
    /// `bound` says where the range comes from.
    #[error("{value} is outside {} ({bound})", range_text(.min, .max))]
    OutOfRange {
        value: f64,
        min: f64,
        max: f64,
        bound: &'static str,
    },
    /// An object where an expression is read that does not have exactly one
    /// key.
    #[error("an expression is a literal or an object with exactly one key, its operator; this object has {count}")]
    NotAnExpression { count: usize },
    /// An operator of the language's design that this version does not
    /// evaluate yet.
    #[error("the operator `{name}` is in the design of the scene language but not in this version of the model, which reads `keys`, `add`, `mul` and `lerp` where an expression is read, and `turn`, `course`, `timed`, `ref` and `offset` where a heading, a place or a gaze is read")]
    OperatorNotInThisVersion { name: String },
    /// An operator of this version written where its value is not read: a
    /// `turn` where no heading is, a `timed` line where no place is.
    #[error("the operator `{name}` is read {place}, not here")]
    OperatorNotHere { name: String, place: &'static str },
    /// An object key that is no operator of the language.
    #[error("`{name}` is not an operator of the scene language")]
    UnknownOperator { name: String },
    /// `keys` with no pair.
    #[error("`keys` needs at least one [time, value] pair")]
    EmptyKeys,
    /// An item of `keys` that is not a list of two, or of three with an
    /// ease.
    #[error("an item of `keys` is a pair [time, value], or [time, value, ease]")]
    NotAPair,
    /// Key times that do not strictly increase.
    #[error("times strictly increase: {time} does not come after {previous}")]
    KeysOutOfOrder { previous: f64, time: f64 },
    /// A sequence that must never go back and does: a keyed pace whose
    /// scene time decreases, stops along a line whose place moves back.
    #[error("{what} never goes back: {value} comes after {previous}")]
    GoesBack {
        what: &'static str,
        previous: f64,
        value: f64,
    },
    /// A date where the scene's clock has no date to count from: `time.at`
    /// is `now` or left out.
    #[error("a date here is counted from `time.at`, which must then be an instant, not `now`")]
    NeedsInstant,
    /// A blend on the first span of `then`, which nothing comes before.
    #[error("the first span starts the film: there is no span before it to blend from")]
    NothingToBlendFrom,
    /// Two keys that say the same thing.
    #[error("says what `{other}` says: write one or the other")]
    Conflict { other: String },
    /// `time.at` is neither `now` nor an RFC 3339 instant.
    #[error("not an instant: {why}")]
    BadInstant { why: String },
    /// A colour that is neither `#rrggbb` nor four numbers.
    #[error("`{text}` is not a colour: a hex string `#rrggbb` is sRGB, four numbers [r, g, b, a] are linear")]
    BadColour { text: String },
    /// A digest that is not `sha256:` and 64 lowercase hexadecimal digits.
    #[error("`{text}` is not a digest: `sha256:` followed by 64 lowercase hexadecimal digits")]
    BadDigest { text: String },
    /// A module declared at a place that takes another interface.
    #[error("a module here implements `{expected}`, not `{found}`")]
    WrongInterface {
        expected: &'static str,
        found: String,
    },
    /// An argument for a parameter the module does not declare.
    #[error("`{name}` is not a parameter the module declares")]
    UnknownParameter { name: String },
    /// An argument of the wrong kind for its declared parameter.
    #[error("the parameter `{name}` is declared as {expected}")]
    ParameterType {
        name: String,
        expected: &'static str,
    },
    /// Two bodies of one sky under one name.
    #[error("the name `{name}` is taken")]
    DuplicateName { name: String },
    /// A node the reader could not read for a reason the model's refusals
    /// do not name: a model type driven by a deserializer other than this
    /// crate's reader.
    #[error("not readable: {message}")]
    Unreadable { message: String },
    /// `atmosphere.use` names no shipped preset.
    #[error("`{name}` is not a shipped atmosphere; the shipped ones are: {}", .known.join(", "))]
    UnknownPreset {
        name: String,
        known: &'static [&'static str],
    },
    /// An address that is not one the providers read.
    #[error("`{text}` is not an address here: {why}")]
    BadAddress { text: String, why: &'static str },
    /// An address that carries a credential: a document is shared, a
    /// credential never is.
    #[error("the address carries a credential ({parameter}): a document never holds one; name it with `credential:` and the host resolves it")]
    CredentialInAddress { parameter: String },
    /// A name or an id outside its alphabet.
    #[error("`{text}` is not a name here: letters, digits, `.`, `_` and `-`, and at least one (a catalogue's ids are in lower case)")]
    BadIdentifier { text: String },
    /// `from` naming more than one provider, or none.
    #[error("a source comes from exactly one provider; this one names {count}")]
    OneProvider { count: usize },
    /// A key or a provider a layer of this kind does not take.
    #[error("`{field}` is not for a layer of kind `{kind}`")]
    NotForThisKind { field: String, kind: &'static str },
    /// A key the first imagery layer, the ground, does not take.
    #[error("the first imagery layer is the ground, drawn whole throughout: `{field}` is for a layer above it")]
    NotForTheGround { field: String },
    /// A `ref` to a name `define` does not hold.
    #[error("`define` holds no `{name}`; it holds: {}", .known.join(", "))]
    UnknownReference { name: String, known: Vec<String> },
    /// A `ref` to a definition of a kind its place does not read.
    #[error("`{name}` is {found}; {expected} is read here")]
    WrongReference {
        name: String,
        expected: &'static str,
        found: &'static str,
    },
    /// A chapter `time.chapters` does not hold.
    #[error("`time.chapters` holds no `{name}`; it holds: {}", .known.join(", "))]
    UnknownChapter { name: String, known: Vec<String> },
    /// An extension's identifier that is not `owner.name`.
    #[error("`{text}` is not an extension's identifier: `owner.name`, each a lowercase letter then lowercase letters, digits and `_`")]
    BadExtensionId { text: String },
    /// A version that is not a major, or a major and a minor.
    #[error("`{text}` is not a version: write `1`, or `1.2` for the least minor")]
    BadVersion { text: String },
    /// An argument with keys for a parameter that is one value throughout.
    #[error("the parameter `{name}` is one value for the whole scene: it takes no keys")]
    ConstantParameter { name: String },
    /// What a host has refused of an extension the scene uses: one it has
    /// not, another version, arguments its declaration does not take.
    #[error("{why}")]
    ExtensionRefused { why: String },
}

impl ErrorKind {
    /// The refusal's name, stable across versions and surfaces: the
    /// variant's, in kebab case (`out-of-range`, `unknown-field`…). The
    /// bindings carry it beside the path and the message.
    pub fn code(&self) -> &'static str {
        match self {
            Self::Syntax { .. } => "syntax",
            Self::DuplicateKey { .. } => "duplicate-key",
            Self::YamlAnchor { .. } => "yaml-anchor",
            Self::YamlTag { .. } => "yaml-tag",
            Self::YamlMultipleDocuments { .. } => "yaml-multiple-documents",
            Self::YamlComplexKey { .. } => "yaml-complex-key",
            Self::NotFinite { .. } => "not-finite",
            Self::TooDeep { .. } => "too-deep",
            Self::UnknownField { .. } => "unknown-field",
            Self::NotInThisVersion { .. } => "not-in-this-version",
            Self::Missing { .. } => "missing",
            Self::WrongType { .. } => "wrong-type",
            Self::NumberForString { .. } => "number-for-string",
            Self::UnknownWord { .. } => "unknown-word",
            Self::UnsupportedVersion { .. } => "unsupported-version",
            Self::OutOfRange { .. } => "out-of-range",
            Self::NotAnExpression { .. } => "not-an-expression",
            Self::OperatorNotInThisVersion { .. } => "operator-not-in-this-version",
            Self::OperatorNotHere { .. } => "operator-not-here",
            Self::UnknownOperator { .. } => "unknown-operator",
            Self::EmptyKeys { .. } => "empty-keys",
            Self::NotAPair { .. } => "not-a-pair",
            Self::KeysOutOfOrder { .. } => "keys-out-of-order",
            Self::GoesBack { .. } => "goes-back",
            Self::NeedsInstant => "needs-instant",
            Self::Conflict { .. } => "conflict",
            Self::NothingToBlendFrom => "nothing-to-blend-from",
            Self::BadInstant { .. } => "bad-instant",
            Self::BadColour { .. } => "bad-colour",
            Self::BadDigest { .. } => "bad-digest",
            Self::WrongInterface { .. } => "wrong-interface",
            Self::UnknownParameter { .. } => "unknown-parameter",
            Self::ParameterType { .. } => "parameter-type",
            Self::DuplicateName { .. } => "duplicate-name",
            Self::UnknownPreset { .. } => "unknown-preset",
            Self::BadAddress { .. } => "bad-address",
            Self::CredentialInAddress { .. } => "credential-in-address",
            Self::BadIdentifier { .. } => "bad-identifier",
            Self::OneProvider { .. } => "one-provider",
            Self::NotForThisKind { .. } => "not-for-this-kind",
            Self::NotForTheGround { .. } => "not-for-the-ground",
            Self::UnknownReference { .. } => "unknown-reference",
            Self::WrongReference { .. } => "wrong-reference",
            Self::UnknownChapter { .. } => "unknown-chapter",
            Self::BadExtensionId { .. } => "bad-extension-id",
            Self::BadVersion { .. } => "bad-version",
            Self::ConstantParameter { .. } => "constant-parameter",
            Self::ExtensionRefused { .. } => "extension-refused",
            Self::Unreadable { .. } => "unreadable",
        }
    }
}

/// A range as a refusal writes it: `[min, max]`, or without the bound that
/// stands for none (`f64::MAX`), or "more than 0" for the smallest positive
/// double.
fn range_text(min: &f64, max: &f64) -> String {
    if *max < f64::MAX {
        format!("[{min}, {max}]")
    } else if *min == f64::MIN_POSITIVE {
        "the numbers more than 0".to_owned()
    } else {
        format!("the numbers from {min} up")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_files_name_says_its_notation() {
        let of = |name: &str| Notation::of_file(std::path::Path::new(name));
        assert_eq!(of("a/valley.yaml"), Some(Notation::Yaml));
        assert_eq!(of("valley.YML"), Some(Notation::Yaml));
        assert_eq!(of("valley.json"), Some(Notation::Json));
        assert_eq!(of("valley.toml"), None);
        assert_eq!(of("valley"), None);
    }

    #[test]
    fn a_code_is_the_variants_name() {
        assert_eq!(ErrorKind::EmptyKeys.code(), "empty-keys");
        assert_eq!(
            ErrorKind::KeysOutOfOrder {
                previous: 1.0,
                time: 1.0
            }
            .code(),
            "keys-out-of-order"
        );
    }

    #[test]
    fn a_range_is_written_without_the_bound_that_stands_for_none() {
        assert_eq!(range_text(&0.0, &1.0), "[0, 1]");
        assert_eq!(range_text(&0.0, &f64::MAX), "the numbers from 0 up");
        assert_eq!(
            range_text(&f64::MIN_POSITIVE, &f64::MAX),
            "the numbers more than 0"
        );
    }
}
