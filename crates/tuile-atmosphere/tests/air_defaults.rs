// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! `air-defaults.toml` took every default out of the engine's sources. These
//! tests hold each one to the bits it had before, written here as the
//! sources wrote it — the same literal, the same expression, in the same
//! type — so the move changed nothing, and any later change to the file is
//! seen. A fitted default that moves one of them moves this test with it, in
//! the same change, with its reason.

use tuile_atmosphere::air_defaults as d;
use tuile_atmosphere::{aerial, hillaire, illumination, limb, look, params, refraction, tuning};
use tuile_atmosphere::{AerialAir, AtmosphereParams, LutAtmosphere, SkyLook};

trait Bits {
    fn bits(&self) -> Vec<u64>;
}

impl Bits for f64 {
    fn bits(&self) -> Vec<u64> {
        vec![self.to_bits()]
    }
}

impl Bits for f32 {
    fn bits(&self) -> Vec<u64> {
        vec![self.to_bits() as u64]
    }
}

impl Bits for u32 {
    fn bits(&self) -> Vec<u64> {
        vec![*self as u64]
    }
}

impl<T: Bits, const N: usize> Bits for [T; N] {
    fn bits(&self) -> Vec<u64> {
        self.iter().flat_map(Bits::bits).collect()
    }
}

#[track_caller]
fn same<T: Bits + std::fmt::Debug>(name: &str, built: T, today: T) {
    assert_eq!(
        built.bits(),
        today.bits(),
        "{name}: built {built:?}, the sources had {today:?}"
    );
}

/// The molecules derived (Bodhaine et al. 1999's cross-section, 415 ppm
/// CO₂, over the U.S. Standard Atmosphere 1976's column), at the model's
/// three wavelengths.
const DERIVED_RAYLEIGH: [f64; 3] = [
    4.848246566425812e-6,
    1.148872132165559e-5,
    2.871394074125588e-5,
];
/// The standard atmosphere's column from 0 to 86 km held by an exponential.
const DERIVED_RAYLEIGH_SCALE_HEIGHT: f64 = 8453.986219618873;
/// Ozone: Serdyuchenko et al.'s cross-sections at 223 K, the channels'
/// ratios to the green, the green kept.
const DERIVED_OZONE: [f64; 3] = [7.592101418462987e-7, 1.881e-6, 7.312499732432274e-8];
/// The aerosols the sky scans of 2013 support (H6 at 8°, 800 evaluations,
/// the two days' mean): depth 0.08458 in the green as a turbidity over the
/// derived molecules, and the anisotropy.
const FITTED_TURBIDITY: f64 = 1.8708709106343004;
const FITTED_ANISOTROPY: f64 = 0.5739159591621354;

/// The default medium and planet: derived and fitted where the calibration
/// moved them, as `params.rs` and `refraction.rs` wrote them elsewhere.
fn calibrated() -> [(&'static str, Vec<u64>); 13] {
    [
        ("rayleigh scattering", DERIVED_RAYLEIGH.bits()),
        (
            "rayleigh scale height",
            DERIVED_RAYLEIGH_SCALE_HEIGHT.bits(),
        ),
        ("aerosol turbidity", FITTED_TURBIDITY.bits()),
        ("aerosol scale height", 1_200.0f64.bits()),
        ("aerosol albedo", (3.996f64 / 4.440).bits()),
        ("aerosol anisotropy", FITTED_ANISOTROPY.bits()),
        ("ozone absorption", DERIVED_OZONE.bits()),
        ("ozone centre", 25_000.0f64.bits()),
        ("ozone half width", 15_000.0f64.bits()),
        ("refractivity", 2.87e-4f64.bits()),
        ("refractivity scale height", 9_600.0f64.bits()),
        ("thickness", 100_000.0f64.bits()),
        ("ground albedo", 0.3f64.bits()),
    ]
}

/// The medium and the planet as `params.rs` and `refraction.rs` wrote them
/// before the calibration: the frozen reference's.
fn before() -> [(&'static str, Vec<u64>); 13] {
    [
        ("rayleigh scattering", [5.802e-6, 13.558e-6, 33.1e-6].bits()),
        ("rayleigh scale height", 8_000.0f64.bits()),
        ("aerosol turbidity", 2.0f64.bits()),
        ("aerosol scale height", 1_200.0f64.bits()),
        ("aerosol albedo", (3.996f64 / 4.440).bits()),
        ("aerosol anisotropy", 0.8f64.bits()),
        ("ozone absorption", [0.650e-6, 1.881e-6, 0.085e-6].bits()),
        ("ozone centre", 25_000.0f64.bits()),
        ("ozone half width", 15_000.0f64.bits()),
        ("refractivity", 2.87e-4f64.bits()),
        ("refractivity scale height", 9_600.0f64.bits()),
        ("thickness", 100_000.0f64.bits()),
        ("ground albedo", 0.3f64.bits()),
    ]
}

fn medium(prefix: &str, m: [(&str, Vec<u64>); 13], today: [(&str, Vec<u64>); 13]) {
    for ((name, built), (today_name, bits)) in m.into_iter().zip(today) {
        assert_eq!(name, today_name);
        assert_eq!(built, bits, "{prefix} {name}");
    }
}

#[test]
fn the_default_medium_is_todays_to_the_bit() {
    medium(
        "medium",
        [
            (
                "rayleigh scattering",
                d::MEDIUM_RAYLEIGH_SCATTERING_PER_M.bits(),
            ),
            (
                "rayleigh scale height",
                d::MEDIUM_RAYLEIGH_SCALE_HEIGHT_M.bits(),
            ),
            ("aerosol turbidity", d::MEDIUM_AEROSOL_TURBIDITY.bits()),
            (
                "aerosol scale height",
                d::MEDIUM_AEROSOL_SCALE_HEIGHT_M.bits(),
            ),
            (
                "aerosol albedo",
                d::MEDIUM_AEROSOL_SINGLE_SCATTERING_ALBEDO.bits(),
            ),
            ("aerosol anisotropy", d::MEDIUM_AEROSOL_ANISOTROPY.bits()),
            ("ozone absorption", d::MEDIUM_OZONE_ABSORPTION_PER_M.bits()),
            ("ozone centre", d::MEDIUM_OZONE_CENTRE_M.bits()),
            ("ozone half width", d::MEDIUM_OZONE_HALF_WIDTH_M.bits()),
            ("refractivity", d::MEDIUM_REFRACTION_REFRACTIVITY.bits()),
            (
                "refractivity scale height",
                d::MEDIUM_REFRACTION_SCALE_HEIGHT_M.bits(),
            ),
            ("thickness", d::PLANET_THICKNESS_M.bits()),
            ("ground albedo", d::PLANET_GROUND_ALBEDO.bits()),
        ],
        calibrated(),
    );
    // And the modules' names for them, which a host reads.
    same(
        "RAYLEIGH_SCATTERING",
        params::RAYLEIGH_SCATTERING,
        DERIVED_RAYLEIGH,
    );
    same(
        "RAYLEIGH_SCALE_HEIGHT",
        params::RAYLEIGH_SCALE_HEIGHT,
        DERIVED_RAYLEIGH_SCALE_HEIGHT,
    );
    same("MIE_SCALE_HEIGHT", params::MIE_SCALE_HEIGHT, 1_200.0);
    same("MIE_ANISOTROPY", params::MIE_ANISOTROPY, FITTED_ANISOTROPY);
    same(
        "MIE_SINGLE_SCATTERING_ALBEDO",
        params::MIE_SINGLE_SCATTERING_ALBEDO,
        3.996 / 4.440,
    );
    same("OZONE_ABSORPTION", params::OZONE_ABSORPTION, DERIVED_OZONE);
    same("OZONE_CENTRE", params::OZONE_CENTRE, 25_000.0);
    same("OZONE_HALF_WIDTH", params::OZONE_HALF_WIDTH, 15_000.0);
    same(
        "ATMOSPHERE_THICKNESS",
        params::ATMOSPHERE_THICKNESS,
        100_000.0,
    );
    same("GROUND_ALBEDO", params::GROUND_ALBEDO, 0.3);
    same("CLEAR_TURBIDITY", params::CLEAR_TURBIDITY, FITTED_TURBIDITY);
    same("AIR_REFRACTIVITY", refraction::AIR_REFRACTIVITY, 2.87e-4);
    same(
        "AIR_REFRACTIVITY_SCALE_HEIGHT",
        refraction::AIR_REFRACTIVITY_SCALE_HEIGHT,
        9_600.0,
    );
    same(
        "RGB_WAVELENGTHS_UM",
        limb::RGB_WAVELENGTHS_UM,
        [0.680, 0.550, 0.440],
    );
}

#[test]
fn the_presets_are_todays_to_the_bit() {
    same("clear", d::PRESET_CLEAR_MEDIUM_AEROSOL_TURBIDITY, 1.3);
    same("hazy", d::PRESET_HAZY_MEDIUM_AEROSOL_TURBIDITY, 4.0);
    let clear = AtmosphereParams::default().with_turbidity(1.3);
    let hazy = AtmosphereParams::default().with_turbidity(4.0);
    assert_eq!(AtmosphereParams::clear(), clear);
    assert_eq!(AtmosphereParams::hazy(), hazy);
}

#[test]
fn the_reference_atmosphere_is_todays_and_the_baked_tables_are_its() {
    medium(
        "reference",
        [
            (
                "rayleigh scattering",
                d::REFERENCE_MEDIUM_RAYLEIGH_SCATTERING_PER_M.bits(),
            ),
            (
                "rayleigh scale height",
                d::REFERENCE_MEDIUM_RAYLEIGH_SCALE_HEIGHT_M.bits(),
            ),
            (
                "aerosol turbidity",
                d::REFERENCE_MEDIUM_AEROSOL_TURBIDITY.bits(),
            ),
            (
                "aerosol scale height",
                d::REFERENCE_MEDIUM_AEROSOL_SCALE_HEIGHT_M.bits(),
            ),
            (
                "aerosol albedo",
                d::REFERENCE_MEDIUM_AEROSOL_SINGLE_SCATTERING_ALBEDO.bits(),
            ),
            (
                "aerosol anisotropy",
                d::REFERENCE_MEDIUM_AEROSOL_ANISOTROPY.bits(),
            ),
            (
                "ozone absorption",
                d::REFERENCE_MEDIUM_OZONE_ABSORPTION_PER_M.bits(),
            ),
            ("ozone centre", d::REFERENCE_MEDIUM_OZONE_CENTRE_M.bits()),
            (
                "ozone half width",
                d::REFERENCE_MEDIUM_OZONE_HALF_WIDTH_M.bits(),
            ),
            (
                "refractivity",
                d::REFERENCE_MEDIUM_REFRACTION_REFRACTIVITY.bits(),
            ),
            (
                "refractivity scale height",
                d::REFERENCE_MEDIUM_REFRACTION_SCALE_HEIGHT_M.bits(),
            ),
            ("thickness", d::REFERENCE_PLANET_THICKNESS_M.bits()),
            ("ground albedo", d::REFERENCE_PLANET_GROUND_ALBEDO.bits()),
        ],
        before(),
    );
    // The renderer's units are calibrated against the baked tables'
    // atmosphere: it is the reference's.
    let baked = *LutAtmosphere::today().params();
    let mut reference = AtmosphereParams::default();
    reference.rayleigh_scattering = d::REFERENCE_MEDIUM_RAYLEIGH_SCATTERING_PER_M;
    reference.rayleigh_scale_height = d::REFERENCE_MEDIUM_RAYLEIGH_SCALE_HEIGHT_M;
    reference.mie_scale_height = d::REFERENCE_MEDIUM_AEROSOL_SCALE_HEIGHT_M;
    reference.mie_anisotropy = d::REFERENCE_MEDIUM_AEROSOL_ANISOTROPY;
    reference.mie_albedo = d::REFERENCE_MEDIUM_AEROSOL_SINGLE_SCATTERING_ALBEDO;
    reference.ozone_absorption = d::REFERENCE_MEDIUM_OZONE_ABSORPTION_PER_M;
    reference.ozone_centre = d::REFERENCE_MEDIUM_OZONE_CENTRE_M;
    reference.ozone_half_width = d::REFERENCE_MEDIUM_OZONE_HALF_WIDTH_M;
    reference.thickness = d::REFERENCE_PLANET_THICKNESS_M;
    reference.ground_albedo = d::REFERENCE_PLANET_GROUND_ALBEDO;
    reference.refractivity = d::REFERENCE_MEDIUM_REFRACTION_REFRACTIVITY;
    reference.refractivity_scale_height = d::REFERENCE_MEDIUM_REFRACTION_SCALE_HEIGHT_M;
    let reference = reference.with_turbidity(d::REFERENCE_MEDIUM_AEROSOL_TURBIDITY);
    assert_eq!(baked, reference);
}

#[test]
fn the_sun_and_the_moon_are_todays_to_the_bit() {
    same("sun radius", d::SUN_ANGULAR_RADIUS_RAD, 0.004_652);
    same(
        "SUN_ANGULAR_RADIUS",
        hillaire::SUN_ANGULAR_RADIUS,
        0.004_652,
    );
    same("limb a", d::SUN_LIMB_DARKENING_A, -0.023);
    same("limb b", d::SUN_LIMB_DARKENING_B_UM, 0.292);
    // The limb law as `limb.rs` computed it.
    let limb::LimbDarkening::Power { alpha } = limb::LimbDarkening::sun() else {
        panic!("the sun's limb law is the power law");
    };
    same(
        "limb alpha",
        alpha,
        [0.680f64, 0.550, 0.440].map(|l| -0.023 + 0.292 / l),
    );
    same("sun B-V", d::SUN_COLOUR_B_V, 0.65);
    same("sun V-R", d::SUN_COLOUR_V_R, 0.36);
    same("full Moon", d::MOON_FULL_MOON_MAGNITUDE, -12.73);
    same("sun magnitude", d::MOON_SUN_MAGNITUDE, -26.74);
    // The phase law fitted against ROLO 311g at 553.8 nm (Kieffer & Stone
    // 2005), its quartic held at nought or above.
    same(
        "phase linear",
        d::MOON_PHASE_LAW_LINEAR_PER_DEG,
        0.03342498269783866,
    );
    same("phase quartic", d::MOON_PHASE_LAW_QUARTIC_PER_DEG4, 0.0);
    same("Moon B-V", d::MOON_COLOUR_B_V, 0.92);
    same("Moon V-R", d::MOON_COLOUR_V_R, 0.48);
    same("Earth albedo", d::MOON_EARTH_GEOMETRIC_ALBEDO, 0.434);
    same(
        "EARTH_GEOMETRIC_ALBEDO",
        tuile_atmosphere::moon_light::EARTH_GEOMETRIC_ALBEDO,
        0.434,
    );
}

/// The shader holds its own copy of the sun's radius: it is the file's.
#[test]
fn the_shaders_sun_radius_is_the_files() {
    let line = hillaire::WGSL
        .lines()
        .find(|l| l.starts_with("const SUN_ANGULAR_RADIUS: f32 ="))
        .expect("hillaire.wgsl states the sun's radius");
    let written: f32 = line
        .trim_start_matches("const SUN_ANGULAR_RADIUS: f32 =")
        .trim()
        .trim_end_matches(';')
        .parse()
        .unwrap();
    same("hillaire.wgsl", written, d::SUN_ANGULAR_RADIUS_RAD as f32);
}

#[test]
fn the_viewer_is_todays_to_the_bit() {
    same(
        "RAYLEIGH_SCATTERING f32",
        aerial::RAYLEIGH_SCATTERING,
        DERIVED_RAYLEIGH.map(|v| v as f32),
    );
    same(
        "RAYLEIGH_SCALE_HEIGHT f32",
        aerial::RAYLEIGH_SCALE_HEIGHT,
        DERIVED_RAYLEIGH_SCALE_HEIGHT as f32,
    );
    same("MIE_SCATTERING f32", aerial::MIE_SCATTERING, 21.0e-6f32);
    same("MIE_SCALE_HEIGHT f32", aerial::MIE_SCALE_HEIGHT, 1_200.0f32);
    same("MIE_ANISOTROPY f32", aerial::MIE_ANISOTROPY, 0.76f32);
    same("strength", AerialAir::default().strength, 1.0f32);
}

#[test]
fn the_look_and_the_camera_are_todays_to_the_bit() {
    let look = SkyLook::default();
    // `look.rs`'s own expressions: the film's `Vec3 × f32`.
    same(
        "sun light",
        look.calibration.sun,
        [1.0f32 * 2.5, 0.98 * 2.5, 0.92 * 2.5],
    );
    same(
        "sky light",
        look.calibration.sky,
        [0.9f32 * 0.8, 0.95 * 0.8, 1.0 * 0.8],
    );
    same("reflectance", look.calibration.reflectance, 6.5f32);
    same("exposure", look.exposure_ev, 1.0f32);
    same("knee", tuning::DEFAULT_HIGHLIGHT_KNEE, 0.5f32);
    // The veil's law as `veil.rs` fitted it: no bound, a release of one.
    same("veil bound", tuning::DEFAULT_VEIL_BOUND, 0.0f32);
    same("veil release", tuning::DEFAULT_VEIL_RELEASE, 1.0f32);
    same("march steps", tuning::DEFAULT_MARCH_STEPS, [12u32, 24]);
    same("follows", illumination::EXPOSURE_FOLLOWS, 0.75f32);
    same("night depth", illumination::NIGHT_DEPTH_EV, 3.0f32);
    same(
        "white adaptation",
        illumination::ReferenceIllumination::WHITE_ADAPTATION,
        0.35f32,
    );
    same("meter reflectance", hillaire::METER_REFLECTANCE, 0.18f64);
    same("meter floor", illumination::METER_FLOOR, 1.0f64);
    let _ = look::LUMA;
}

/// The tuning values' documentation shows the file's values.
#[test]
fn the_tuning_values_show_the_files_defaults() {
    let shown = |name: &str| {
        tuning::KNOBS
            .iter()
            .find(|k| k.name == name)
            .unwrap_or_else(|| panic!("{name}"))
            .default
    };
    let number = |name: &str| -> f64 { shown(name).split(' ').next().unwrap().parse().unwrap() };
    assert_eq!(number("TUILE_AIR_TURBIDITY"), d::MEDIUM_AEROSOL_TURBIDITY);
    assert_eq!(
        number("TUILE_AIR_MIE_ALBEDO"),
        d::MEDIUM_AEROSOL_SINGLE_SCATTERING_ALBEDO
    );
    assert_eq!(number("TUILE_AIR_VEIL_BOUND") as f32, d::LOOK_VEIL_BOUND);
    assert_eq!(
        number("TUILE_AIR_VEIL_RELEASE") as f32,
        d::LOOK_VEIL_RELEASE
    );
    assert_eq!(
        number("TUILE_AIR_MARCH_STEPS") as u32,
        d::LOOK_MARCH_STEPS[0]
    );
    assert_eq!(
        number("TUILE_AIR_MARCH_STEPS_HIGH") as u32,
        d::LOOK_MARCH_STEPS[1]
    );
    let colour: Vec<f32> = shown("TUILE_LOOK_SKY_LIGHT")
        .split(',')
        .map(|x| x.parse().unwrap())
        .collect();
    assert_eq!(colour, d::LOOK_CALIBRATION_SKY_RGB.to_vec());
}
