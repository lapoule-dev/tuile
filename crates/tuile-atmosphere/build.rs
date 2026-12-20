// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! Reads `air-defaults.toml` and writes its values as Rust `const`s into
//! `OUT_DIR/air_defaults.rs`, which `src/air_defaults.rs` includes.
//!
//! The schema is the table below: every key it lists must be in the file,
//! with its type, and the file holds no key it does not list. Anything else
//! fails the build, so the engine never runs on a default it did not mean.
//!
//! Floats are exact both ways: `toml` parses a decimal to the nearest f64
//! (correctly rounded), and `{:?}` writes the shortest decimal that parses
//! back to the same bits. An f32 key is the f64 cast to f32, and the file
//! writes it as the f32's own shortest decimal, so the cast lands on it.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::PathBuf;

const SCHEMA: &str = "tuile-air-defaults/1";

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    F64,
    F32,
    F64x3,
    F32x3,
    U32x2,
}

/// The medium and the planet, `[medium.*]` and `[planet]`: the default air,
/// which the renderer's units follow too (its baked tables, `today.tables`).
const MEDIUM: [(&str, Kind); 13] = [
    ("medium.rayleigh.scattering_per_m", Kind::F64x3),
    ("medium.rayleigh.scale_height_m", Kind::F64),
    ("medium.aerosol.turbidity", Kind::F64),
    ("medium.aerosol.scale_height_m", Kind::F64),
    ("medium.aerosol.single_scattering_albedo", Kind::F64),
    ("medium.aerosol.anisotropy", Kind::F64),
    ("medium.ozone.absorption_per_m", Kind::F64x3),
    ("medium.ozone.centre_m", Kind::F64),
    ("medium.ozone.half_width_m", Kind::F64),
    ("medium.refraction.refractivity", Kind::F64),
    ("medium.refraction.scale_height_m", Kind::F64),
    ("planet.thickness_m", Kind::F64),
    ("planet.ground_albedo", Kind::F64),
];

/// Every other value.
const OTHERS: [(&str, Kind); 34] = [
    ("medium.channel_wavelengths_um", Kind::F64x3),
    ("sun.angular_radius_rad", Kind::F64),
    ("sun.limb_darkening.a", Kind::F64),
    ("sun.limb_darkening.b_um", Kind::F64),
    ("sun.colour_b_v", Kind::F64),
    ("sun.colour_v_r", Kind::F64),
    ("moon.full_moon_magnitude", Kind::F64),
    ("moon.sun_magnitude", Kind::F64),
    ("moon.phase_law.linear_per_deg", Kind::F64),
    ("moon.phase_law.quartic_per_deg4", Kind::F64),
    ("moon.colour_b_v", Kind::F64),
    ("moon.colour_v_r", Kind::F64),
    ("moon.earth_geometric_albedo", Kind::F64),
    ("viewer.mie_scattering_per_m", Kind::F32),
    ("viewer.mie_scale_height_m", Kind::F32),
    ("viewer.mie_anisotropy", Kind::F32),
    ("viewer.strength", Kind::F32),
    ("look.calibration_sun_rgb", Kind::F32x3),
    ("look.calibration_sky_rgb", Kind::F32x3),
    ("look.reflectance", Kind::F32),
    ("look.exposure_ev", Kind::F32),
    ("look.highlight_knee", Kind::F32),
    ("look.veil_bound", Kind::F32),
    ("look.veil_release", Kind::F32),
    ("look.local_tone_strength", Kind::F32),
    ("look.local_tone_clamp", Kind::F32),
    ("look.local_tone_latitude", Kind::F32),
    ("look.march_steps", Kind::U32x2),
    ("camera.exposure_follows", Kind::F32),
    ("camera.night_depth_ev", Kind::F32),
    ("camera.white_adaptation", Kind::F32),
    ("camera.meter_reflectance", Kind::F64),
    ("camera.meter_floor", Kind::F64),
    // Not a number: checked, not written.
    ("sun.limb_darkening.law", Kind::F64),
];

/// The keys a preset may set, version 1: the aerosols' load.
const PRESET_KEYS: [&str; 1] = ["medium.aerosol.turbidity"];

/// The only limb-darkening law the engine draws.
const LIMB_LAW: &str = "power";

fn main() {
    let dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let path = dir.join("air-defaults.toml");
    println!("cargo:rerun-if-changed={}", path.display());
    println!("cargo:rerun-if-changed=build.rs");
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let file: toml::Table = text
        .parse()
        .unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let out = generate(&file).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let target = PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("air_defaults.rs");
    std::fs::write(&target, out).unwrap_or_else(|e| panic!("{}: {e}", target.display()));
}

fn generate(file: &toml::Table) -> Result<String, String> {
    match file.get("schema").and_then(toml::Value::as_str) {
        Some(SCHEMA) => {}
        other => return Err(format!("schema {other:?}: this engine reads {SCHEMA:?}")),
    }
    let mut values = BTreeMap::new();
    for (key, value) in file {
        match key.as_str() {
            "schema" | "provenance" => {}
            "preset" => {}
            _ => flatten(key, value, &mut values),
        }
    }
    let schema: Vec<(String, Kind)> = MEDIUM
        .iter()
        .chain(OTHERS.iter())
        .map(|(k, kind)| (k.to_string(), *kind))
        .collect();
    for key in values.keys() {
        if !schema.iter().any(|(k, _)| k == key) {
            return Err(format!("{key}: no such key in {SCHEMA}"));
        }
    }
    let mut out = String::from("// Generated by build.rs from air-defaults.toml: do not edit.\n\n");
    let mut texts = String::from("macro_rules! air_default_text {\n");
    for (key, kind) in &schema {
        let value = values
            .get(key)
            .ok_or_else(|| format!("{key}: missing, and {SCHEMA} needs it"))?;
        if key == "sun.limb_darkening.law" {
            if value.as_str() != Some(LIMB_LAW) {
                return Err(format!("{key} = {value}: the engine draws {LIMB_LAW:?}"));
            }
            continue;
        }
        let (ty, literal, items) = written(key, value, *kind)?;
        writeln!(out, "pub const {}: {ty} = {literal};", name(key)).unwrap();
        writeln!(texts, "    (\"{key}\") => {{ \"{}\" }};", items.join(",")).unwrap();
        if items.len() > 1 {
            for (i, item) in items.iter().enumerate() {
                writeln!(texts, "    (\"{key}\", {i}) => {{ \"{item}\" }};").unwrap();
            }
        }
    }
    if let Some(presets) = file.get("preset") {
        let presets = presets.as_array().ok_or("preset: an array of tables")?;
        for preset in presets {
            let table = preset.as_table().ok_or("preset: a table")?;
            let label = table
                .get("name")
                .and_then(toml::Value::as_str)
                .ok_or("preset: needs a name")?;
            let mut overlay = BTreeMap::new();
            for (key, value) in table {
                if key != "name" {
                    flatten(key, value, &mut overlay);
                }
            }
            for (key, value) in &overlay {
                if !PRESET_KEYS.contains(&key.as_str()) {
                    return Err(format!(
                        "preset {label}: {key} is not a preset's in {SCHEMA}"
                    ));
                }
                let (ty, literal, _) = written(key, value, Kind::F64)?;
                writeln!(
                    out,
                    "pub const PRESET_{}_{}: {ty} = {literal};",
                    label.to_uppercase(),
                    name(key)
                )
                .unwrap();
            }
        }
    }
    texts.push_str("}\n");
    out.push('\n');
    out.push_str(&texts);
    Ok(out)
}

fn flatten(prefix: &str, value: &toml::Value, into: &mut BTreeMap<String, toml::Value>) {
    match value {
        toml::Value::Table(t) => {
            for (k, v) in t {
                flatten(&format!("{prefix}.{k}"), v, into);
            }
        }
        v => {
            into.insert(prefix.to_string(), v.clone());
        }
    }
}

fn name(key: &str) -> String {
    key.replace('.', "_").to_uppercase()
}

fn float(key: &str, value: &toml::Value) -> Result<f64, String> {
    match value {
        toml::Value::Float(f) => Ok(*f),
        toml::Value::Integer(i) => Ok(*i as f64),
        v => Err(format!("{key} = {v}: a number")),
    }
}

fn floats<const N: usize>(key: &str, value: &toml::Value) -> Result<[f64; N], String> {
    let items = value
        .as_array()
        .filter(|a| a.len() == N)
        .ok_or_else(|| format!("{key} = {value}: {N} numbers"))?;
    let mut out = [0.0; N];
    for (o, v) in out.iter_mut().zip(items) {
        *o = float(key, v)?;
    }
    Ok(out)
}

/// The Rust type, the literal, and the text of each number as a tuning
/// value's documentation shows it.
fn written(
    key: &str,
    value: &toml::Value,
    kind: Kind,
) -> Result<(&'static str, String, Vec<String>), String> {
    Ok(match kind {
        Kind::F64 => {
            let v = float(key, value)?;
            ("f64", format!("{v:?}"), vec![format!("{v:?}")])
        }
        Kind::F32 => {
            let v = float(key, value)? as f32;
            ("f32", format!("{v:?}"), vec![format!("{v:?}")])
        }
        Kind::F64x3 => {
            let v = floats::<3>(key, value)?;
            let t = v.map(|x| format!("{x:?}"));
            ("[f64; 3]", format!("[{}]", t.join(", ")), t.to_vec())
        }
        Kind::F32x3 => {
            let v = floats::<3>(key, value)?.map(|x| x as f32);
            let t = v.map(|x| format!("{x:?}"));
            ("[f32; 3]", format!("[{}]", t.join(", ")), t.to_vec())
        }
        Kind::U32x2 => {
            let v = floats::<2>(key, value)?;
            let mut t = [0u32; 2];
            for (o, x) in t.iter_mut().zip(v) {
                if x.fract() != 0.0 || !(0.0..=u32::MAX as f64).contains(&x) {
                    return Err(format!("{key} = {value}: whole numbers"));
                }
                *o = x as u32;
            }
            let t = t.map(|x| x.to_string());
            ("[u32; 2]", format!("[{}]", t.join(", ")), t.to_vec())
        }
    })
}
