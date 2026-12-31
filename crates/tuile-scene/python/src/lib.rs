// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

#![doc = include_str!("../README.md")]
// `#[pyclass]`, `#[pyfunction]` and `#[pymodule]` expand to the CPython
// registration, which is `unsafe` code of the macros'; this crate writes none.
#![allow(unsafe_code)]

use pyo3::exceptions::PyException;
use pyo3::prelude::*;
#[cfg(feature = "stubs")]
use pyo3_stub_gen::derive::{gen_stub_pyclass, gen_stub_pyfunction};

/// One document the model read: its canonical JSON (RFC 8785), its digest
/// (``sha256:`` and the hexadecimal SHA-256 of the canonical JSON) and the
/// same document written in the YAML profile.
#[cfg_attr(feature = "stubs", gen_stub_pyclass)]
#[pyclass(module = "tuile_scene._native", frozen, get_all)]
pub struct Checked {
    /// The canonical JSON.
    canonical: String,
    /// ``sha256:`` and 64 lowercase hexadecimal digits.
    digest: String,
    /// The document in the YAML profile.
    yaml: String,
}

pyo3::create_exception!(
    tuile_scene._native,
    SceneRefusal,
    PyException,
    "A document the model refuses: raised by every reading function. \
     ``path`` is the node refused, as a JSON Pointer (``/look/contrast``); \
     ``code`` is the refusal's name, stable across versions \
     (``out-of-range``); ``message`` and ``str()`` are the model's sentence, \
     starting with the path."
);

// The exception's attributes in its stub. An exception cannot be a
// `#[pyclass]` under the stable ABI before CPython 3.12, so the derive cannot
// read them: they are declared here, beside the three `setattr`s of `read`.
#[cfg(feature = "stubs")]
mod refusal_stub {
    use pyo3_stub_gen::type_info::{MemberInfo, PyClassInfo};
    use pyo3_stub_gen::PyStubType;

    use super::SceneRefusal;

    impl PyStubType for SceneRefusal {
        fn type_output() -> pyo3_stub_gen::TypeInfo {
            pyo3_stub_gen::TypeInfo::locally_defined("SceneRefusal", "tuile_scene._native".into())
        }
    }

    pyo3_stub_gen::impl_py_runtime_type!(SceneRefusal);

    const fn text(name: &'static str, doc: &'static str) -> MemberInfo {
        MemberInfo {
            name,
            r#type: <String as PyStubType>::type_output,
            doc,
            default: None,
            deprecated: None,
        }
    }

    pyo3_stub_gen::inventory::submit! {
        PyClassInfo {
            pyclass_name: "SceneRefusal",
            struct_id: std::any::TypeId::of::<SceneRefusal>,
            getters: &[
                text("message", "The model's sentence, starting with the node's path."),
                text("path", "The node refused, as a JSON Pointer (``/look/contrast``)."),
                text("code", "The refusal's name, stable across versions (``out-of-range``)."),
            ],
            setters: &[],
            module: Some("tuile_scene._native"),
            doc: "A document the model refuses: raised by every reading function.",
            bases: &[|| <pyo3::exceptions::PyException as PyStubType>::type_output()],
            has_eq: false,
            has_ord: false,
            has_hash: false,
            has_str: false,
            subclass: true,
        }
    }
}

/// One reading of the model's surface: `check` (the language alone) or
/// `drawn` (the language, and what the engine draws of it).
type Reading =
    fn(&str, &str) -> Result<tuile_scene::surface::Checked, tuile_scene::surface::Refusal>;

fn read(py: Python<'_>, text: &str, notation: &str, reading: Reading) -> PyResult<Checked> {
    match reading(text, notation) {
        Ok(checked) => Ok(Checked {
            canonical: checked.canonical,
            digest: checked.digest,
            yaml: checked.yaml,
        }),
        Err(refusal) => {
            let error = SceneRefusal::new_err(refusal.message.clone());
            let value = error.value(py);
            value.setattr("message", refusal.message)?;
            value.setattr("path", refusal.path)?;
            value.setattr("code", refusal.code)?;
            Err(error)
        }
    }
}

/// Reads, validates and digests a document given as data (dicts, lists,
/// strings, numbers). Raises ``SceneRefusal``; a value JSON cannot hold (an
/// infinity, NaN, an object of another kind) raises ``ValueError`` or
/// ``TypeError`` before the model.
// The stub's signature is written out because its parameter's type is the
// document's, generated beside it (`tuile_scene.types`), which the derive
// cannot name from `&PyAny`.
#[cfg_attr(
    feature = "stubs",
    gen_stub_pyfunction(
        module = "tuile_scene._native",
        python = r#"
    import tuile_scene.types

    def check(document: types.Document) -> Checked:
        """
        Reads, validates and digests a document given as data (dicts, lists,
        strings, numbers). Raises ``SceneRefusal``; a value JSON cannot hold (an
        infinity, NaN, an object of another kind) raises ``ValueError`` or
        ``TypeError`` before the model.
        """
"#
    )
)]
#[pyfunction]
fn check(py: Python<'_>, document: &Bound<'_, PyAny>) -> PyResult<Checked> {
    let text = written(py, document)?;
    read(py, &text, "json", tuile_scene::surface::check)
}

/// Reads and digests a document as ``check`` does, and refuses besides what
/// the engine does not draw of its sky, its air and its look: the Sun set by
/// hand, the Moon switched off, an air or a look that changes with time. The
/// refusal's ``code`` is then ``not-drawn``. What every host of the engine
/// refuses, whether it makes a window, a page or a film — seen here rather
/// than when a render is launched; a host's own refusals stay the host's.
#[cfg_attr(
    feature = "stubs",
    gen_stub_pyfunction(
        module = "tuile_scene._native",
        python = r#"
    import tuile_scene.types

    def drawn(document: types.Document) -> Checked:
        """
        Reads and digests a document as ``check`` does, and refuses besides what
        the engine does not draw of its sky, its air and its look: the Sun set by
        hand, the Moon switched off, an air or a look that changes with time. The
        refusal's ``code`` is then ``not-drawn``. What every host of the engine
        refuses, whether it makes a window, a page or a film — seen here rather
        than when a render is launched; a host's own refusals stay the host's.
        """
"#
    )
)]
#[pyfunction]
fn drawn(py: Python<'_>, document: &Bound<'_, PyAny>) -> PyResult<Checked> {
    let text = written(py, document)?;
    read(py, &text, "json", tuile_scene::surface::drawn)
}

/// A document given as data, written as JSON by Python's own `json`: a
/// value JSON cannot hold is refused there, before the model.
fn written(py: Python<'_>, document: &Bound<'_, PyAny>) -> PyResult<String> {
    let json = py.import("json")?;
    let kwargs = pyo3::types::PyDict::new(py);
    kwargs.set_item("allow_nan", false)?;
    json.call_method("dumps", (document,), Some(&kwargs))?
        .extract()
}

/// Reads, validates and digests a document written in JSON. Raises
/// ``SceneRefusal``.
#[cfg_attr(feature = "stubs", gen_stub_pyfunction(module = "tuile_scene._native"))]
#[pyfunction]
fn from_json(py: Python<'_>, text: &str) -> PyResult<Checked> {
    read(py, text, "json", tuile_scene::surface::check)
}

/// Reads, validates and digests a document written in the YAML profile.
/// Raises ``SceneRefusal``.
#[cfg_attr(feature = "stubs", gen_stub_pyfunction(module = "tuile_scene._native"))]
#[pyfunction]
fn from_yaml(py: Python<'_>, text: &str) -> PyResult<Checked> {
    read(py, text, "yaml", tuile_scene::surface::check)
}

/// The JSON Schema the model emits, as text.
#[cfg_attr(feature = "stubs", gen_stub_pyfunction(module = "tuile_scene._native"))]
#[pyfunction]
fn schema() -> String {
    tuile_scene::schema::json_schema_text()
}

/// The ``scene`` number this model reads.
#[cfg_attr(feature = "stubs", gen_stub_pyfunction(module = "tuile_scene._native"))]
#[pyfunction]
fn language_version() -> u32 {
    tuile_scene::LANGUAGE_VERSION
}

#[pymodule]
#[pyo3(name = "_native")]
fn tuile_scene_python(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<Checked>()?;
    m.add("SceneRefusal", m.py().get_type::<SceneRefusal>())?;
    m.add_function(wrap_pyfunction!(check, m)?)?;
    m.add_function(wrap_pyfunction!(drawn, m)?)?;
    m.add_function(wrap_pyfunction!(from_json, m)?)?;
    m.add_function(wrap_pyfunction!(from_yaml, m)?)?;
    m.add_function(wrap_pyfunction!(schema, m)?)?;
    m.add_function(wrap_pyfunction!(language_version, m)?)?;
    Ok(())
}

// The package `tuile_scene` is this module's items: its `__init__.py` is
// written from this declaration by pyo3-stub-gen, as the stubs are.
#[cfg(feature = "stubs")]
pyo3_stub_gen::reexport_module_members!("tuile_scene", "tuile_scene._native");

#[cfg(feature = "stubs")]
pyo3_stub_gen::define_stub_info_gatherer!(stub_info);
