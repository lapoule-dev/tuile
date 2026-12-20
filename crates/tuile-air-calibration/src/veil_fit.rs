// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The veil over the ground (`tuile_atmosphere::veil`): its law's two
//! parameters, the bound's strength and the release's power, fitted by
//! CMA-ES against Koschmieder's contrast transmittance (a dark object's
//! contrast against the horizon sky, C = C0·T, from 2 m and 300 m, 1 to 60
//! km, five suns, three azimuths) and as penalties the steps the law adds
//! at depth steps (ridges before ridges and before the plain, from 2 m to
//! 214 km) and any contrast growing with distance. Three seeds, 400
//! evaluations each at most.

use cmaes::{CMAESOptions, DVector};
use glam::DVec3;
use tuile_atmosphere::hillaire::LUT_RADIUS;
use tuile_atmosphere::veil::{VeilLaw, BOUND_REFLECTANCE};
use tuile_atmosphere::{AtmosphereParams, LutAtmosphere, REC709_LUMA};

fn luma(c: [f64; 3]) -> f64 {
    c[0] * REC709_LUMA[0] + c[1] * REC709_LUMA[1] + c[2] * REC709_LUMA[2]
}

#[derive(Clone, Copy)]
struct Pt {
    veil: [f64; 3],
    through: f64,
    light: f64,
}

fn point(air: &LutAtmosphere, height: f64, dir: DVec3, sun: DVec3, d: f64) -> Pt {
    let ray = air.march(height, dir, sun, Some(d), 256, false);
    let p = DVec3::new(0.0, 0.0, LUT_RADIUS + height) + dir * d;
    let up = p.normalize();
    let mu = up.dot(sun);
    let beam = air.sunlight(p.length(), mu);
    let sky = air.level_irradiance(p.length() - LUT_RADIUS, mu);
    Pt {
        veil: ray.inscattered,
        through: luma(ray.transmittance),
        light: luma([0, 1, 2].map(|c| beam[c] * mu.max(0.0) + sky[c])),
    }
}

struct Kosch {
    pts: Vec<Pt>,
    sky: f64,
}
struct Step {
    front: Pt,
    back: Pt,
}

fn law_of(z: &[f64]) -> VeilLaw {
    VeilLaw {
        strength: 0.5 * (z[0].tanh() + 1.0),
        release: (5.0 * z[1].tanh()).exp(),
    }
}

fn drawn(law: VeilLaw, p: &Pt, reflectance: f64) -> f64 {
    reflectance * p.light / std::f64::consts::PI * p.through
        + luma(law.over_ground(p.veil, p.through, p.light))
}

fn parts(law: VeilLaw, k: &[Kosch], s: &[Step]) -> (f64, f64, f64, f64) {
    let (mut a, mut c, mut m, mut worst) = (0.0, 0.0, 0.0, 0.0f64);
    for g in k {
        let mut last = f64::INFINITY;
        for p in &g.pts {
            let contrast = drawn(law, p, 0.0) / g.sky - 1.0;
            a += ((contrast + p.through) / 0.02).powi(2);
            let mag = contrast.abs();
            if mag > last {
                m += ((mag - last) / 0.01).powi(2);
            }
            last = mag;
        }
    }
    for st in s {
        let free = |p: &Pt| drawn(VeilLaw::PHYSICAL, p, BOUND_REFLECTANCE);
        let added = (drawn(law, &st.front, BOUND_REFLECTANCE)
            / drawn(law, &st.back, BOUND_REFLECTANCE))
        .ln()
            - (free(&st.front) / free(&st.back)).ln();
        worst = worst.max(added.abs());
        c += (added / 0.1).powi(2);
    }
    (a, c, m, worst)
}

/// The fit: its lines printed.
pub fn fit() {
    let air = LutAtmosphere::of(AtmosphereParams::default());
    let mut k = Vec::new();
    let mut s = Vec::new();
    let mut kosch_free = 0.0f64;
    for sun_el in [60.0_f64, 20.0, 5.0, 0.0, -4.0] {
        for sun_az in [0.0_f64, 90.0, 176.0] {
            let (a, e) = (sun_az.to_radians(), sun_el.to_radians());
            let sun = DVec3::new(e.cos() * a.cos(), e.cos() * a.sin(), e.sin());
            for h in [2.0, 300.0] {
                let dir = DVec3::X;
                let sky = luma(air.march(h, dir, sun, None, 512, false).inscattered);
                let pts: Vec<Pt> = [1e3, 2e3, 5e3, 1e4, 2e4, 4e4, 6e4]
                    .iter()
                    .map(|&d| point(&air, h, dir, sun, d))
                    .collect();
                for p in &pts {
                    kosch_free = kosch_free.max((luma(p.veil) / sky - 1.0 + p.through).abs());
                }
                k.push(Kosch { pts, sky });
            }
            for h in [2.0, 300.0, 3_000.0, 36_000.0, 214_000.0] {
                let dip = (LUT_RADIUS / (LUT_RADIUS + h)).acos();
                for under in [0.01_f64, 0.1, 1.0, 10.0] {
                    let el = -dip - under.to_radians();
                    let dir = DVec3::new(el.cos(), 0.0, el.sin());
                    let r0 = LUT_RADIUS + h;
                    let sn = el.sin();
                    let disc = r0 * r0 * sn * sn - (r0 * r0 - LUT_RADIUS * LUT_RADIUS);
                    if disc < 0.0 {
                        continue;
                    }
                    let far = -r0 * sn - disc.sqrt();
                    // ridges one behind another along the line, and the plain behind
                    let at: Vec<Pt> = [0.1, 0.3, 0.6, 0.9, 1.0]
                        .iter()
                        .map(|&f| point(&air, h, dir, sun, far * f))
                        .collect();
                    for i in 0..at.len() {
                        for j in i + 1..at.len() {
                            let ok = |p: &Pt| {
                                drawn(VeilLaw::PHYSICAL, p, BOUND_REFLECTANCE) > 1e-12
                                    && p.light > 1e-12
                            };
                            if ok(&at[i]) && ok(&at[j]) {
                                s.push(Step {
                                    front: at[i],
                                    back: at[j],
                                });
                            }
                        }
                    }
                }
            }
        }
    }
    println!("{} Koschmieder lines ({} points), {} depth steps; the free model's largest |C + T| {kosch_free:.4}", k.len(), k.len() * 7, s.len());
    let objective = |z: &DVector<f64>| {
        let (a, c, m, _) = parts(law_of(z.as_slice()), &k, &s);
        a + c + m
    };
    let mut evals = 0usize;
    let mut best = (f64::INFINITY, vec![0.0, 0.0]);
    for seed in [20261220u64, 1, 2] {
        let mut st = CMAESOptions::new(vec![0.0, 0.0], 0.8)
            .seed(seed)
            .max_function_evals(400)
            .tol_fun(1e-9)
            .build(|z: &DVector<f64>| objective(z))
            .expect("two coordinates and a positive step");
        let r = st.run();
        evals += st.function_evals();
        if let Some(b) = r.overall_best {
            if b.value < best.0 {
                best = (b.value, b.point.as_slice().to_vec());
            }
        }
        println!("seed {seed}: reasons {:?}", r.reasons);
    }
    let law = law_of(&best.1);
    let (a, c, m, worst) = parts(law, &k, &s);
    println!("best z {:?}: strength {:.3e} (B {:.3e}), release {:.3}; objective {:.4} = koschmieder {a:.4} + steps {c:.4} + monotone {m:.4}; worst added step {worst:.4}; {evals} evaluations", best.1, law.strength, 1.0 / law.strength, law.release, best.0);
    for (name, l) in [
        ("physical", VeilLaw::PHYSICAL),
        (
            "B6 linear",
            VeilLaw {
                strength: 1.0 / 6.0,
                release: 1.0,
            },
        ),
        (
            "B6 never released",
            VeilLaw {
                strength: 1.0 / 6.0,
                release: 1e-6,
            },
        ),
        (
            "B20 linear",
            VeilLaw {
                strength: 0.05,
                release: 1.0,
            },
        ),
        (
            "B100 p3",
            VeilLaw {
                strength: 0.01,
                release: 3.0,
            },
        ),
    ] {
        let (a, c, m, w) = parts(l, &k, &s);
        println!("{name:<20} objective {:>12.4}: koschmieder {a:.4} steps {c:.4} monotone {m:.4}; worst added step {w:.4}", a + c + m);
    }
    // the release's profile at the optimum: does it move the objective?
    for q in [-3.0, -1.0, 0.0, 1.0, 3.0] {
        let l = law_of(&[best.1[0], q]);
        let (a, c, m, _) = parts(l, &k, &s);
        println!(
            "release {:.3} at the fitted strength: objective {:.6}",
            l.release,
            a + c + m
        );
    }
}

/// The contrast of ridge tops against the horizon sky by distance, from
/// the three acceptance views, against C0·T.
pub fn ridges() {
    let air = LutAtmosphere::of(AtmosphereParams::default());
    for (name, h, sun_el, sun_rel) in [
        ("v3km", 3754.86, 3.24, 121.34),
        ("v36km", 36090.0, 6.58, 176.03),
        ("v214km", 214169.36, 23.76, 144.94),
    ] {
        let (a, e) = (f64::to_radians(sun_rel), f64::to_radians(sun_el));
        let sun = DVec3::new(e.cos() * a.cos(), e.cos() * a.sin(), e.sin());
        let r0 = LUT_RADIUS + h;
        let dip = (LUT_RADIUS / r0).acos();
        let sky = luma(
            air.march(
                h,
                DVec3::new((-dip + 0.002).cos(), 0.0, (-dip + 0.002).sin()),
                sun,
                None,
                512,
                false,
            )
            .inscattered,
        );
        println!("\n{name}: sky just over the horizon {sky:.4e}; ridge tops 1 500 m");
        println!(
            "{:>8} {:>8} {:>8} {:>9} {:>9} {:>9}",
            "dist_km", "T", "C0", "C0*T", "C_free", "C_B6never"
        );
        let rr = LUT_RADIUS + 1500.0;
        for d in [
            5e3, 10e3, 20e3, 40e3, 80e3, 120e3, 160e3, 200e3, 300e3, 500e3, 800e3, 1200e3,
        ] {
            // the line from the eye to a point at 1 500 m, d away along the ground
            let ang = d / LUT_RADIUS;
            let p = DVec3::new(rr * ang.sin(), 0.0, rr * ang.cos());
            let eye = DVec3::new(0.0, 0.0, r0);
            let v = p - eye;
            let dist = v.length();
            let dir = v / dist;
            // skip points hidden behind the planet
            let b = eye.dot(dir);
            let disc = b * b - (r0 * r0 - LUT_RADIUS * LUT_RADIUS);
            if disc > 0.0 && -b - disc.sqrt() < dist && -b - disc.sqrt() > 0.0 {
                continue;
            }
            let pt = point(&air, h, dir, sun, dist);
            let ground = BOUND_REFLECTANCE * pt.light / std::f64::consts::PI;
            let c0 = ground / sky - 1.0;
            let c = |l: VeilLaw| {
                (ground * pt.through + luma(l.over_ground(pt.veil, pt.through, pt.light))) / sky
                    - 1.0
            };
            println!(
                "{:8.0} {:8.4} {:8.3} {:9.4} {:9.4} {:9.4}",
                d / 1e3,
                pt.through,
                c0,
                c0 * pt.through,
                c(VeilLaw::PHYSICAL),
                c(VeilLaw {
                    strength: 1.0 / 6.0,
                    release: 1e-6
                })
            );
        }
    }
}
