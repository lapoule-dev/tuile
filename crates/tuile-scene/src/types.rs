// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The document's types in the languages of its surfaces, derived from the
//! model's own Rust types and their serde attributes — never written by hand
//! and never generated from the JSON Schema. The committed copies are held
//! equal to these by `tests/types.rs`.
//!
//! One derive, `specta::Type`, sits beside `Serialize` on every type of the
//! document (behind this crate's `types` feature, off by default and never in
//! the wasm build). `specta-serde` turns what it collects into the shapes the
//! serde attributes give on the wire: untagged unions, words, omitted
//! optional fields, transparent newtypes. This module walks that collection
//! once into a small tree of its own and writes each language from it.
//!
//! Why not specta's own TypeScript exporter: it writes every float as
//! `number | null` and every omittable key as `T | null` (JSON's `null` for
//! NaN, serde's `None`), and the language has no `null` anywhere — a document
//! holding one is refused. Its generic types come out as
//! `Expr<number | null>`, never under a name. Here a generic type is written
//! once per value it is used with, named by that value (`ExprNumber`,
//! `ExprAngle`, `ExprTriple`, `KeysNumber`…), as the schema names them.
//!
//! A model type the languages cannot write (a `null`, an intersection, a
//! generic type holding a value with no name here) stops the generation
//! with a panic naming it: this runs in a test, never in a build.

#![expect(
    clippy::panic,
    reason = "the generator runs in a test only, and a type outside the language must stop it by name"
)]

use std::collections::BTreeMap;
use std::fmt::Write as _;

use specta::datatype::{
    DataType, Enum, Fields, NamedDataType, NamedReferenceType, Primitive, Reference,
};
use specta::Types;

use crate::document::Document;

/// How to regenerate the committed files.
const REGENERATE: &str =
    "TUILE_SCENE_WRITE_TYPES=1 cargo test -p tuile-scene --features types --test types";

/// A type of the document, as the languages write it.
#[derive(Debug, Clone, PartialEq)]
enum Ty {
    Number,
    Integer,
    Text,
    Bool,
    /// A word: the one string it may be.
    Word(String),
    /// A declaration, by name.
    Named(String),
    List(Box<Ty>),
    Tuple(Vec<Ty>),
    /// An object with any keys, each holding this.
    Map(Box<Ty>),
    /// One of these, each with its documentation.
    Union(Vec<(Ty, String)>),
    /// An object with these keys and no other.
    Object(Vec<Prop>),
    /// Any value: the authoring tool's own (`crate::document::Authoring`).
    Any,
}

/// The mark of a type the languages write as any value: the authoring
/// tool's, whose shape the language does not say.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct AnyValue;

/// A key of an object.
#[derive(Debug, Clone, PartialEq)]
struct Prop {
    name: String,
    ty: Ty,
    optional: bool,
    docs: String,
}

/// A named type of the document.
#[derive(Debug, Clone, PartialEq)]
struct Decl {
    name: String,
    docs: String,
    ty: Ty,
}

/// A generic parameter bound to a value: its type and the word naming it.
type Env = BTreeMap<String, (Ty, &'static str)>;

/// The document's declarations, generic ones written once per value.
struct Walk<'a> {
    types: &'a Types,
    done: BTreeMap<String, Decl>,
    pending: Vec<(String, NamedDataType, Env)>,
}

impl Walk<'_> {
    fn queue(&mut self, name: String, ndt: &NamedDataType, env: Env) {
        if !self.done.contains_key(&name) && !self.pending.iter().any(|(n, ..)| *n == name) {
            self.pending.push((name, ndt.clone(), env));
        }
    }

    fn run(mut self) -> Vec<Decl> {
        while let Some((name, ndt, env)) = self.pending.pop() {
            let body = ndt
                .ty
                .as_ref()
                .unwrap_or_else(|| panic!("{name} has no body to write"));
            let ty = self.ty(body, &env, &name, true);
            let decl = Decl {
                name: name.clone(),
                docs: docs(&ndt.docs),
                ty,
            };
            self.done.insert(name, decl);
        }
        self.done.into_values().collect()
    }

    /// `hint` names an object met inside a declaration, which is declared on
    /// its own under that name (a language may not write one in place).
    fn ty(&mut self, dt: &DataType, env: &Env, hint: &str, top: bool) -> Ty {
        match dt {
            DataType::Primitive(p) => primitive(p),
            DataType::List(list) => {
                let item = self.ty(&list.ty, env, hint, false);
                match list.length {
                    Some(n) => Ty::Tuple(vec![item; n]),
                    None => Ty::List(Box::new(item)),
                }
            }
            DataType::Map(map) => {
                let key = self.ty(map.key_ty(), env, hint, false);
                assert_eq!(key, Ty::Text, "{hint}: a map's keys are strings");
                Ty::Map(Box::new(self.ty(map.value_ty(), env, hint, false)))
            }
            DataType::Struct(s) => self.fields(&s.fields, env, hint, top),
            DataType::Enum(e) => self.union(e, env, hint),
            DataType::Tuple(t) => {
                assert!(
                    !t.elements.is_empty(),
                    "{hint}: the unit is not in the language"
                );
                Ty::Tuple(
                    t.elements
                        .iter()
                        .map(|e| self.ty(e, env, hint, false))
                        .collect(),
                )
            }
            DataType::Nullable(_) => {
                panic!("{hint}: `null` is not in the language; an absent key is omitted")
            }
            DataType::Intersection(_) => panic!("{hint}: an intersection is not in the language"),
            DataType::Generic(g) => env
                .get(g.name().as_ref())
                .unwrap_or_else(|| panic!("{hint}: generic {} unbound", g.name()))
                .0
                .clone(),
            DataType::Reference(Reference::Named(r)) => match &r.inner {
                NamedReferenceType::Inline { dt, .. } => self.ty(dt, env, hint, top),
                NamedReferenceType::Reference { generics, .. } => {
                    let ndt = self
                        .types
                        .get(r)
                        .unwrap_or_else(|| panic!("{hint}: a reference to no declaration"));
                    let mut bound = Env::new();
                    let mut name = ndt.name.to_string();
                    for (generic, arg) in generics {
                        let ty = self.ty(arg, env, hint, false);
                        let word = self.kind(arg, env, hint);
                        name.push_str(word);
                        bound.insert(generic.name().to_string(), (ty, word));
                    }
                    self.queue(name.clone(), ndt, bound);
                    Ty::Named(name)
                }
                NamedReferenceType::Recursive(_) => {
                    panic!("{hint}: a recursive type is not in the language")
                }
            },
            DataType::Reference(Reference::Opaque(r)) if r.downcast_ref::<AnyValue>().is_some() => {
                Ty::Any
            }
            DataType::Reference(Reference::Opaque(_)) => {
                panic!("{hint}: an opaque type is not in the language")
            }
        }
    }

    /// The word a generic type's name takes for the value it holds.
    fn kind(&self, dt: &DataType, env: &Env, hint: &str) -> &'static str {
        match dt {
            DataType::Generic(g) => env[g.name().as_ref()].1,
            DataType::Primitive(Primitive::f64) => "Number",
            DataType::List(list)
                if list.length == Some(3)
                    && matches!(list.ty.as_ref(), DataType::Primitive(Primitive::f64)) =>
            {
                "Triple"
            }
            DataType::Reference(Reference::Named(r)) => {
                match self.types.get(r).map(|n| n.name.as_ref()) {
                    Some("Degrees") => "Angle",
                    Some("Place") => "Place",
                    Some("When") => "When",
                    _ => panic!("{hint}: no name for a generic type holding {dt:?}; add one here"),
                }
            }
            other => panic!("{hint}: no name for a generic type holding {other:?}; add one here"),
        }
    }

    fn fields(&mut self, fields: &Fields, env: &Env, hint: &str, top: bool) -> Ty {
        match fields {
            Fields::Named(named) => {
                let props = named
                    .fields
                    .iter()
                    .filter_map(|(key, field)| {
                        let dt = field.ty.as_ref()?;
                        let dt = match (field.optional, dt) {
                            (true, DataType::Nullable(inner)) => inner.as_ref(),
                            _ => dt,
                        };
                        let inner_hint = format!("{hint}{}", pascal(key));
                        Some(Prop {
                            name: key.to_string(),
                            ty: self.ty(dt, env, &inner_hint, false),
                            optional: field.optional,
                            docs: docs(&field.docs),
                        })
                    })
                    .collect();
                self.object(props, hint, top)
            }
            Fields::Unnamed(unnamed) => {
                let mut items: Vec<Ty> = unnamed
                    .fields
                    .iter()
                    .filter_map(|f| f.ty.as_ref())
                    .map(|dt| self.ty(dt, env, hint, top))
                    .collect();
                match items.len() {
                    0 => panic!("{hint}: an empty tuple is not in the language"),
                    1 => items.remove(0),
                    _ => Ty::Tuple(items),
                }
            }
            Fields::Unit => panic!("{hint}: a unit struct is not in the language"),
        }
    }

    /// An object in place when it is a declaration's whole body, declared on
    /// its own under `hint` otherwise.
    fn object(&mut self, props: Vec<Prop>, hint: &str, top: bool) -> Ty {
        if top {
            return Ty::Object(props);
        }
        let decl = Decl {
            name: hint.to_owned(),
            docs: String::new(),
            ty: Ty::Object(props),
        };
        self.done.insert(hint.to_owned(), decl);
        Ty::Named(hint.to_owned())
    }

    fn union(&mut self, e: &Enum, env: &Env, hint: &str) -> Ty {
        let mut members = Vec::new();
        for (name, variant) in e.variants.iter().filter(|(_, v)| !v.skip) {
            let variant_hint = format!("{hint}{}", pascal(name));
            let ty = match &variant.fields {
                Fields::Unit => Ty::Word(name.to_string()),
                fields => self.fields(fields, env, &variant_hint, false),
            };
            match ty {
                // A word, which serde's shape writes as a one-word union.
                Ty::Union(inner) if inner.len() == 1 => {
                    let (ty, inner_docs) = inner.into_iter().next().expect("one member");
                    let text = docs(&variant.docs);
                    members.push((ty, if text.is_empty() { inner_docs } else { text }));
                }
                ty => members.push((ty, docs(&variant.docs))),
            }
        }
        Ty::Union(members)
    }
}

fn primitive(p: &Primitive) -> Ty {
    use Primitive::*;
    match p {
        f16 | f32 | f64 | f128 => Ty::Number,
        i8 | i16 | i32 | i64 | i128 | isize | u8 | u16 | u32 | u64 | u128 | usize => Ty::Integer,
        bool => Ty::Bool,
        char | str => Ty::Text,
    }
}

/// Rust's doc comments without the space after `///`.
fn docs(text: &str) -> String {
    text.lines()
        .map(|line| line.strip_prefix(' ').unwrap_or(line))
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_owned()
}

fn pascal(key: &str) -> String {
    key.split(['_', '-', ' '])
        .filter(|part| !part.is_empty())
        .map(|part| {
            let mut chars = part.chars();
            chars
                .next()
                .map(|c| c.to_uppercase().chain(chars).collect::<String>())
                .unwrap_or_default()
        })
        .collect()
}

/// The document's declarations, sorted by name.
fn declarations() -> Vec<Decl> {
    let types = Types::default()
        .register::<Document>()
        .format(&specta_serde::Format)
        .expect("the document's types have a serde shape");
    let root = types
        .iter_sorted()
        .find(|n| n.name == "Document" && n.module_path.starts_with("tuile_scene"))
        .expect("the document is registered")
        .clone();
    let mut walk = Walk {
        types: &types,
        done: BTreeMap::new(),
        pending: Vec::new(),
    };
    walk.queue("Document".to_owned(), &root, Env::new());
    walk.run()
}

fn banner() -> [String; 6] {
    [
        "SPDX-License-Identifier: MIT OR Apache-2.0".to_owned(),
        "Copyright (c) lapoule.dev".to_owned(),
        String::new(),
        "GENERATED from the Rust model: the types of crates/tuile-scene, through".to_owned(),
        "their specta derive (feature `types`). Do not edit: change the model and run".to_owned(),
        format!("  {REGENERATE}"),
    ]
}

/// The document's types as TypeScript declarations.
pub fn typescript() -> String {
    let mut out = String::new();
    for line in banner() {
        let _ = if line.is_empty() {
            writeln!(out, "//")
        } else {
            writeln!(out, "// {line}")
        };
    }
    for decl in declarations() {
        out.push('\n');
        ts_docs(&mut out, &decl.docs, "");
        let body = ts(&decl.ty, "");
        let gap = if body.starts_with('\n') { "" } else { " " };
        let _ = writeln!(out, "export type {} ={gap}{body};", decl.name);
    }
    out
}

fn ts_docs(out: &mut String, text: &str, indent: &str) {
    if text.is_empty() {
        return;
    }
    let _ = writeln!(out, "{indent}/**");
    for line in text.lines() {
        let _ = if line.is_empty() {
            writeln!(out, "{indent} *")
        } else {
            writeln!(out, "{indent} * {}", line.replace("*/", "*\\/"))
        };
    }
    let _ = writeln!(out, "{indent} */");
}

fn ts(ty: &Ty, indent: &str) -> String {
    match ty {
        Ty::Number | Ty::Integer => "number".to_owned(),
        Ty::Text => "string".to_owned(),
        Ty::Bool => "boolean".to_owned(),
        Ty::Any => "unknown".to_owned(),
        Ty::Word(w) => format!("{w:?}"),
        Ty::Named(n) => n.clone(),
        Ty::List(item) => match item.as_ref() {
            Ty::Union(_) => format!("({})[]", ts(item, indent)),
            _ => format!("{}[]", ts(item, indent)),
        },
        Ty::Tuple(items) => {
            let items: Vec<String> = items.iter().map(|i| ts(i, indent)).collect();
            format!("[{}]", items.join(", "))
        }
        Ty::Map(value) => format!("{{ [key: string]: {} }}", ts(value, indent)),
        Ty::Union(members) => {
            if members.iter().all(|(_, d)| d.is_empty()) {
                let members: Vec<String> = members.iter().map(|(t, _)| ts(t, indent)).collect();
                return members.join(" | ");
            }
            let inner = format!("{indent}  ");
            let mut out = String::new();
            for (ty, text) in members {
                out.push('\n');
                ts_docs(&mut out, text, &inner);
                let _ = write!(out, "{inner}| {}", ts(ty, &inner));
            }
            out
        }
        Ty::Object(props) => {
            let inner = format!("{indent}  ");
            let mut out = String::from("{\n");
            for prop in props {
                ts_docs(&mut out, &prop.docs, &inner);
                let key = if is_identifier(&prop.name) {
                    prop.name.clone()
                } else {
                    format!("{:?}", prop.name)
                };
                let mark = if prop.optional { "?" } else { "" };
                let _ = writeln!(out, "{inner}{key}{mark}: {};", ts(&prop.ty, &inner));
            }
            let _ = write!(out, "{indent}}}");
            out
        }
    }
}

fn is_identifier(key: &str) -> bool {
    let mut chars = key.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// The document's types as Python: `TypedDict`s closed to other keys (PEP
/// 728, through `typing_extensions`, for every CPython from 3.10 on) and
/// type aliases, each declared after what it names where that can be done
/// at all.
///
/// It cannot always. An expression names the operators that build one, and
/// each of those names an expression again ([`crate::expr`]) — a cycle, so
/// no order puts every declaration after what it names. Python evaluates
/// an alias and the functional form of a `TypedDict` when the module is
/// imported, so both are written as **strings**, which the type checkers
/// resolve and the interpreter leaves alone. A class body needs no quoting
/// (`from __future__ import annotations`).
pub fn python() -> String {
    let mut out = String::new();
    for line in banner() {
        let _ = if line.is_empty() {
            writeln!(out, "#")
        } else {
            writeln!(out, "# {line}")
        };
    }
    out.push_str(
        "\nfrom __future__ import annotations\n\nfrom typing import Literal\n\n\
         from typing_extensions import NotRequired, TypeAlias, TypedDict\n",
    );
    for decl in in_order_of_use(declarations()) {
        out.push_str("\n\n");
        match &decl.ty {
            Ty::Object(props) => py_class(&mut out, &decl, props),
            ty => {
                // Quoted: an alias is evaluated on import, and an
                // expression's names its operators, which name it back.
                let _ = writeln!(out, "{}: TypeAlias = \"{}\"", decl.name, py(ty));
                py_docstring(&mut out, &alias_docs(&decl.docs, ty), "");
            }
        }
    }
    out
}

/// Each declaration after the ones it names, otherwise by name.
fn in_order_of_use(decls: Vec<Decl>) -> Vec<Decl> {
    fn names(ty: &Ty, into: &mut Vec<String>) {
        match ty {
            Ty::Named(n) => into.push(n.clone()),
            Ty::List(t) | Ty::Map(t) => names(t, into),
            Ty::Tuple(items) => items.iter().for_each(|t| names(t, into)),
            Ty::Union(members) => members.iter().for_each(|(t, _)| names(t, into)),
            Ty::Object(props) => props.iter().for_each(|p| names(&p.ty, into)),
            Ty::Number | Ty::Integer | Ty::Text | Ty::Bool | Ty::Any | Ty::Word(_) => {}
        }
    }
    fn visit(
        name: &str,
        by_name: &BTreeMap<String, Decl>,
        placed: &mut Vec<String>,
        out: &mut Vec<Decl>,
    ) {
        if placed.iter().any(|p| p == name) {
            return;
        }
        placed.push(name.to_owned());
        let decl = &by_name[name];
        let mut used = Vec::new();
        names(&decl.ty, &mut used);
        used.sort();
        for n in used {
            visit(&n, by_name, placed, out);
        }
        out.push(decl.clone());
    }
    let by_name: BTreeMap<String, Decl> = decls.into_iter().map(|d| (d.name.clone(), d)).collect();
    let mut placed = Vec::new();
    let mut out = Vec::new();
    for name in by_name.keys() {
        visit(name, &by_name, &mut placed, &mut out);
    }
    out
}

/// An alias's docstring, with what its documented members mean: a union
/// member carries no docstring of its own in Python.
fn alias_docs(text: &str, ty: &Ty) -> String {
    let mut lines = vec![text.to_owned()];
    if let Ty::Union(members) = ty {
        for (member, member_docs) in members.iter().filter(|(_, d)| !d.is_empty()) {
            let one_line = member_docs.split_whitespace().collect::<Vec<_>>().join(" ");
            lines.push(format!("- ``{}``: {one_line}", py(member)));
        }
    }
    lines.retain(|l| !l.is_empty());
    lines.join("\n\n")
}

fn py_class(out: &mut String, decl: &Decl, props: &[Prop]) {
    let field = |prop: &Prop| {
        let ty = py(&prop.ty);
        if prop.optional {
            format!("NotRequired[{ty}]")
        } else {
            ty
        }
    };
    if props
        .iter()
        .all(|p| is_identifier(&p.name) && !PYTHON_KEYWORDS.contains(&p.name.as_str()))
    {
        let _ = writeln!(out, "class {}(TypedDict, closed=True):", decl.name);
        py_docstring(out, &decl.docs, "    ");
        for prop in props {
            let _ = writeln!(out, "    {}: {}", prop.name, field(prop));
            py_docstring(out, &prop.docs, "    ");
        }
        if decl.docs.is_empty() && props.is_empty() {
            let _ = writeln!(out, "    pass");
        }
    } else {
        // A key that is a Python keyword or no identifier at all (`from`,
        // `asset-service`) needs the functional form, which has no place for
        // docstrings: the declaration's comes after it, its keys' are lost.
        let _ = writeln!(out, "{} = TypedDict(", decl.name);
        let _ = writeln!(out, "    {},", py_string(&decl.name));
        let _ = writeln!(out, "    {{");
        for prop in props {
            // Quoted, for the same reason the aliases are: the dict is
            // built on import, and `lerp`'s arguments are expressions.
            let _ = writeln!(
                out,
                "        {}: {},",
                py_string(&prop.name),
                py_string(&field(prop))
            );
        }
        let _ = writeln!(out, "    }},");
        let _ = writeln!(out, "    closed=True,");
        let _ = writeln!(out, ")");
        py_docstring(out, &decl.docs, "");
    }
}

const PYTHON_KEYWORDS: &[&str] = &[
    "False", "None", "True", "and", "as", "assert", "async", "await", "break", "class", "continue",
    "def", "del", "elif", "else", "except", "finally", "for", "from", "global", "if", "import",
    "in", "is", "lambda", "nonlocal", "not", "or", "pass", "raise", "return", "try", "while",
    "with", "yield",
];

fn py_docstring(out: &mut String, text: &str, indent: &str) {
    if text.is_empty() {
        return;
    }
    let _ = writeln!(out, "{indent}\"\"\"");
    for line in text
        .replace('\\', "\\\\")
        .replace("\"\"\"", "\\\"\\\"\\\"")
        .lines()
    {
        let _ = if line.is_empty() {
            writeln!(out)
        } else {
            writeln!(out, "{indent}{line}")
        };
    }
    let _ = writeln!(out, "{indent}\"\"\"");
}

fn py_string(text: &str) -> String {
    format!("'{}'", text.replace('\\', "\\\\").replace('\'', "\\'"))
}

fn py(ty: &Ty) -> String {
    match ty {
        Ty::Number => "float".to_owned(),
        Ty::Integer => "int".to_owned(),
        Ty::Text => "str".to_owned(),
        Ty::Bool => "bool".to_owned(),
        Ty::Any => "object".to_owned(),
        Ty::Word(w) => format!("Literal[{}]", py_string(w)),
        Ty::Named(n) => n.clone(),
        Ty::List(item) => format!("list[{}]", py(item)),
        Ty::Tuple(items) => {
            let items: Vec<String> = items.iter().map(py).collect();
            format!("tuple[{}]", items.join(", "))
        }
        Ty::Map(value) => format!("dict[str, {}]", py(value)),
        Ty::Union(members) => {
            // The words together, in one `Literal`, where the first stands.
            let words: Vec<String> = members
                .iter()
                .filter_map(|(t, _)| match t {
                    Ty::Word(w) => Some(py_string(w)),
                    _ => None,
                })
                .collect();
            let mut parts = Vec::new();
            let mut words_placed = false;
            for (member, _) in members {
                match member {
                    Ty::Word(_) if words_placed => {}
                    Ty::Word(_) => {
                        parts.push(format!("Literal[{}]", words.join(", ")));
                        words_placed = true;
                    }
                    other => parts.push(py(other)),
                }
            }
            parts.join(" | ")
        }
        Ty::Object(_) => unreachable!("an object in place is declared on its own"),
    }
}
