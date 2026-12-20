// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! What follows from published formulas and laboratory tables, with no
//! fit: the molecules' scattering and scale height, and the ozone's
//! absorption in each channel.
//!
//! - The molecules: the scattering cross-section per molecule of Bodhaine
//!   et al. 1999 (their equations 2, 4, 5, 6, 19 and 23: the refractive
//!   index of air and the King factor of its gases, CO₂ at 415 ppm), times
//!   the number density at sea level of the U.S. Standard Atmosphere 1976;
//!   the scale height is the one whose exponential holds the same column
//!   as the standard atmosphere's profile from the ground to 86 km, so the
//!   optical depth straight up is the standard's.
//! - The ozone: the absorption cross-sections of Serdyuchenko et al. 2014
//!   at 223 K (the stratosphere), averaged over ±5 nm around each channel's
//!   wavelength; the green's absorption is kept (it sets the column), the
//!   red's and the blue's follow it by the cross-sections' ratios.

use std::path::Path;

/// Boltzmann's constant, J/K (exact, SI 2019).
const BOLTZMANN: f64 = 1.380_649e-23;

/// The U.S. Standard Atmosphere 1976 up to 86 km: its defining constants
/// (NOAA/NASA/USAF 1976, §1.2 and table 4).
mod standard {
    pub const G0: f64 = 9.806_65;
    pub const MOLAR_MASS: f64 = 0.028_964_4;
    pub const GAS_CONSTANT: f64 = 8.314_32;
    pub const EARTH_RADIUS: f64 = 6_356_766.0;
    pub const SEA_LEVEL_PRESSURE: f64 = 101_325.0;
    pub const SEA_LEVEL_TEMPERATURE: f64 = 288.15;
    /// Geopotential height of each layer's base (m') and its lapse rate
    /// (K/m').
    pub const LAYERS: [(f64, f64); 7] = [
        (0.0, -6.5e-3),
        (11_000.0, 0.0),
        (20_000.0, 1.0e-3),
        (32_000.0, 2.8e-3),
        (47_000.0, 0.0),
        (51_000.0, -2.8e-3),
        (71_000.0, -2.0e-3),
    ];
    pub const TOP: f64 = 84_852.0;
}

/// Temperature (K) and pressure (Pa) of the standard atmosphere at
/// geometric height `z` (m), up to 86 km.
pub fn standard_atmosphere(z: f64) -> (f64, f64) {
    use standard::*;
    let h = (EARTH_RADIUS * z / (EARTH_RADIUS + z)).clamp(0.0, TOP);
    let k = G0 * MOLAR_MASS / GAS_CONSTANT;
    let (mut p, mut t) = (SEA_LEVEL_PRESSURE, SEA_LEVEL_TEMPERATURE);
    for (i, &(base, lapse)) in LAYERS.iter().enumerate() {
        let top = LAYERS.get(i + 1).map_or(TOP, |l| l.0);
        let hh = h.min(top);
        let t_top = t + lapse * (hh - base);
        p *= if lapse == 0.0 {
            (-k * (hh - base) / t).exp()
        } else {
            (t / t_top).powf(k / lapse)
        };
        if h <= top {
            return (t_top, p);
        }
        t = t_top;
    }
    (t, p)
}

/// Molecules per cubic metre of the standard atmosphere at `z`.
pub fn standard_number_density(z: f64) -> f64 {
    let (t, p) = standard_atmosphere(z);
    p / (BOLTZMANN * t)
}

/// The refractive index of dry air at 288.15 K and 1013.25 hPa, CO₂ at
/// `co2` (a volume fraction), wavelength `um`: Bodhaine et al. 1999,
/// equations 4 and 19.
pub fn refractive_index(um: f64, co2: f64) -> f64 {
    let s = 1.0 / (um * um);
    let n300 = 1e-8 * (8060.51 + 2_480_990.0 / (132.274 - s) + 17_455.7 / (39.329_57 - s));
    1.0 + n300 * (1.0 + 0.54 * (co2 - 0.0003))
}

/// The King factor of dry air: Bodhaine et al. 1999, equations 5, 6 and
/// 23 (argon 1.00, CO₂ 1.15).
pub fn king_factor(um: f64, co2: f64) -> f64 {
    let s = 1.0 / (um * um);
    let n2 = 1.034 + 3.17e-4 * s;
    let o2 = 1.096 + 1.385e-3 * s + 1.448e-4 * s * s;
    let c = co2 * 100.0;
    (78.084 * n2 + 20.946 * o2 + 0.934 + c * 1.15) / (78.084 + 20.946 + 0.934 + c)
}

/// The number density the refractive index is given at (288.15 K,
/// 1013.25 hPa), per m³: Bodhaine et al. 1999, below equation 22.
const BODHAINE_DENSITY: f64 = 2.546_899e25;

/// The Rayleigh scattering cross-section of one molecule of dry air, m²:
/// Bodhaine et al. 1999, equation 2.
pub fn rayleigh_cross_section(um: f64, co2: f64) -> f64 {
    let n2 = refractive_index(um, co2).powi(2);
    let m = um * 1e-6;
    24.0 * std::f64::consts::PI.powi(3) * (n2 - 1.0).powi(2)
        / (m.powi(4) * BODHAINE_DENSITY.powi(2) * (n2 + 2.0).powi(2))
        * king_factor(um, co2)
}

/// The CO₂ the cross-sections take: 415 ppm, the 2021 annual mean at
/// Mauna Loa.
pub const CO2: f64 = 415e-6;

/// The molecules, derived.
#[derive(Debug, Clone, Copy, serde::Serialize)]
pub struct Molecules {
    pub scattering_per_m: [f64; 3],
    pub scale_height_m: f64,
    /// Straight up, in the green.
    pub depth_550: f64,
}

/// The molecules at the channels' wavelengths `um`.
pub fn molecules(um: [f64; 3]) -> Molecules {
    let n0 = standard_number_density(0.0);
    let scattering_per_m = um.map(|l| rayleigh_cross_section(l, CO2) * n0);
    // The column from 0 to 86 km, by the trapezoid rule on 10 m steps.
    let step = 10.0;
    let steps = (86_000.0 / step) as usize;
    let column: f64 = (0..steps)
        .map(|i| {
            let z = i as f64 * step;
            0.5 * (standard_number_density(z) + standard_number_density(z + step)) * step
        })
        .sum();
    let scale_height_m = column / n0;
    Molecules {
        scattering_per_m,
        scale_height_m,
        depth_550: scattering_per_m[1] * scale_height_m,
    }
}

/// The ozone, derived.
#[derive(Debug, Clone, Copy, serde::Serialize)]
pub struct Ozone {
    /// Cross-sections at 223 K, m², per channel.
    pub cross_section_m2: [f64; 3],
    pub absorption_per_m: [f64; 3],
}

/// The column of the table at 223 K: wavelength is column 0, 293 K column
/// 1, then by 10 K down to 193 K.
const COLUMN_223_K: usize = 8;

/// Read the cross-sections' table (text: 45 header lines, then a
/// wavelength in nm and eleven cross-sections in cm² per line) and derive
/// the ozone's absorption, the green's `green` kept.
pub fn ozone(table: &Path, um: [f64; 3], green: f64) -> Result<Ozone, String> {
    let text = std::fs::read_to_string(table).map_err(|e| format!("{}: {e}", table.display()))?;
    let mut sums = [(0.0f64, 0usize); 3];
    for line in text.lines().skip(45) {
        let mut cols = line.split_whitespace().map(str::parse::<f64>);
        let (Some(Ok(nm)), Some(Ok(sigma))) = (cols.next(), cols.nth(COLUMN_223_K - 1)) else {
            continue;
        };
        for (c, l) in um.iter().enumerate() {
            if (nm - l * 1000.0).abs() <= 5.0 && sigma.is_finite() {
                sums[c].0 += sigma;
                sums[c].1 += 1;
            }
        }
    }
    if sums.iter().any(|s| s.1 < 100) {
        return Err(format!(
            "{}: too few lines near the channels",
            table.display()
        ));
    }
    let cross_section_m2 = sums.map(|(s, n)| s / n as f64 * 1e-4);
    let absorption_per_m = cross_section_m2.map(|s| green * s / cross_section_m2[1]);
    Ok(Ozone {
        cross_section_m2,
        absorption_per_m,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_standard_atmosphere_is_its_tables() {
        // U.S. Standard Atmosphere 1976, table I (geometric heights).
        for (z, t, p) in [
            (0.0, 288.150, 101_325.0),
            (5_000.0, 255.676, 54_048.0),
            (11_000.0, 216.774, 22_700.0),
            (20_000.0, 216.650, 5_529.3),
            (32_000.0, 228.490, 889.06),
        ] {
            let (tt, pp) = standard_atmosphere(z);
            assert!((tt - t).abs() < 0.01, "{z} m: {tt} K, the table's {t}");
            assert!(
                (pp / p - 1.0).abs() < 2e-4,
                "{z} m: {pp} Pa, the table's {p}"
            );
        }
    }

    #[test]
    fn the_molecules_are_bodhaines() {
        // Bodhaine et al. 1999, table 3 (360 ppm, 1013.25 hPa): the
        // cross-section at 0.55 µm is 4.5105e-31 m² and the depth 0.097069.
        let s = rayleigh_cross_section(0.55, 360e-6);
        assert!((s / 4.5105e-31 - 1.0).abs() < 1e-3, "{s}");
        let m = molecules([0.68, 0.55, 0.44]);
        assert!((m.depth_550 - 0.097069).abs() < 5e-4, "{m:?}");
        assert!((m.scale_height_m - 8454.0).abs() < 5.0, "{m:?}");
        // λ⁻⁴ and a little more.
        assert!(m.scattering_per_m[2] / m.scattering_per_m[1] > (0.55f64 / 0.44).powi(4));
    }
}
