<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->
<!-- Copyright (c) lapoule.dev -->

# Calibrating the atmosphere from public data — a program, its inputs and its TOML

A design study. **Nothing here is implemented, and no default changes with
it.** It designs the program that calibrates the engine's atmosphere — the
medium, the Sun, the Moon, and the few display values that have a physical
reading — against datasets from public sources, under constraints, and writes
a versioned TOML file committed in the repository. Those values become the
engine's defaults: compiled into `tuile-atmosphere`, replaceable by a host's
tuning and by the scene document (`atmosphere.physical`, `sky`, `look`).

The rules that shape it:

1. **The model being fitted is the engine's own CPU code, in f64.** No
   surrogate sky model, no second implementation: if the engine cannot
   compute an observable on the CPU, the gap is closed in the engine first
   (§2.3, lot (b)).
2. **No hand retuning by eye.** A number changes because the program's
   objective, over declared inputs, says so; the program is runnable without
   a person, behind an agent, and the same inputs give the same TOML bit for
   bit.
3. **The calibration sits on top of all atmosphere work in flight.** The
   five-PR atmosphere stack (CPU twins of the disc and roll-off, refraction,
   the Moon's colour and glare), then the apparent-sun lighting (#618:
   refraction field by height, ground and air lit by the lifted sun, aerial
   table widened to 128 azimuth columns), then the horizon fix
   (`fix/horizon-softness`). The forward model is the model *after* those
   land.
4. **No fitted value lands before the horizon fix.** A drawing or integration
   fault must never be absorbed by fitted parameters: a fit run against a
   model that draws the horizon wrong would push the aerosols wherever hides
   the fault, and the fault would then be paid for in every other scene. The
   horizon is measured, diagnosed and fixed in the drawing first, without
   touching the medium's numbers; the aerosol load and scale height are then
   the program's to set (§7.1).
5. **The first TOML changes nothing.** It transcribes today's constants,
   bit for bit; every frozen digest and recorded table stays as it is. Fitted
   values come later, in separate pull requests, each with a GPU run and the
   owner's decision (§8).
6. **Licences are a gate, not a footnote.** Only data whose terms allow it is
   committed; data that may not be redistributed is at most used locally, and
   only where its terms allow publishing what is derived from it (§3).

Notation. A claim about the code is tagged **[code]** (read on `origin/main`
at `eabc2b28`, or on the named branch) or **[inferred]** (a reading of the
code's intent or behaviour not checked by running it). A fact about a dataset
is tagged **[verified: URL]** (its page read on 2026-12-20), **[search]**
(seen in search results, page not opened) or **[memory]** (not checked; to be
read before anything depends on it).

Contents: §1 what exists · §2 the forward model · §3 the datasets and the
licence gate · §4 the parameters · §5 the objective and the constraints ·
§6 the TOML and how the engine loads it · §7 the program · §8 what calibration
cannot fix · §9 effects on what is recorded · §10 the plan in lots · §11
decisions for the owner · Sources.

---

## 1. What exists

**The medium.** `AtmosphereParams` (`params.rs`) [code] is the canonical
description: Rayleigh scattering RGB at sea level (5.802, 13.558, 33.1)·10⁻⁶
/m and its scale height 8 km; aerosol scattering and absorption, scale height
1.2 km, Cornette-Shanks anisotropy 0.8, single-scattering albedo 3.996/4.440;
ozone absorption RGB (0.650, 1.881, 0.085)·10⁻⁶ /m in a tent centred at 25 km,
half-width 15 km; thickness 100 km; ground albedo 0.3. The default's aerosols
are set by `with_turbidity(2.0)`. Presets `clear()` (turbidity 1.3) and
`hazy()` (4) [code]. The stack adds `refractivity` 2.87·10⁻⁴ and its scale
height 9.6 km (`refraction.rs`, `feat/sun-moon-s5`) [code]. The model is
three-channel: the channels are read as the monochromatic wavelengths 680,
550 and 440 nm (Bruneton 2017), a convention the limb-darkening law of the
stack states explicitly (`limb.rs`, `RGB_WAVELENGTHS_UM`) [code].

**The model.** `LutAtmosphere` (`hillaire.rs`) [code] computes Hillaire 2020's
tables on the CPU in f64 — transmittance 256×64, multiple scattering 32×32,
level-ground irradiance 256×16 — and the ray march (`march`, `march_under`)
the sky-view and the aerial perspective are made of. Its unit of radiance is
*per unit of the Sun's irradiance outside the air* [code: module doc]: a
radiance from it is already a normalised radiance in sr⁻¹, which is exactly
what a measured `L / E₀` is. This is the single most useful property for
calibration: the medium can be fitted without any absolute scale, exposure or
display in the loop (§5.1).

**The baked tables.** `today.tables` (252 KB) holds the three tables of
`AtmosphereParams::default()` as little-endian f32, written by
`examples/bake_today_tables.rs`, read by `LutAtmosphere::today()` and chosen by
`LutAtmosphere::of` whenever the params equal the default; the test
`todays_tables_are_what_the_model_computes` says when a rebake is due [code].
They exist because building the tables takes seconds, which a viewer cannot
spend before its first frame [code: doc of `today()`].

**The tuning values.** `tuning.rs` [code] lists 27 values plus one constraint
(`KNOBS`), each with a default written as text, a range and a meaning; a native
host reads them once from the environment (`AirTuning::from_env`), a test from
a lookup. Unset, each is today's constant
(`nothing_set_is_todays_constants_to_the_bit`). `docs/19-sky-atmosphere.md` §8
documents them, and a test holds the documentation to the list.

**The sources.** The Sun: position (`sun.rs`), angular radius 0.004652 rad
(`hillaire.rs`) [code]; on main a grey linear limb darkening `u = 0.6`
(`gpu.rs`), replaced on the stack by Hestroffer & Magnan's power law per
channel (`limb.rs`) [code]. The Moon: position and phase (`moon.rs`), disc
irradiance by Allen's magnitude law (full Moon −12.73, Sun −26.74, phase terms
0.026·α + 4·10⁻⁹·α⁴) [code], Akimov's disk function and earthshine from the
Earth's geometric albedo 0.434 (`moon_light.rs`) [code], an albedo and relief
table reduced from public lunar mosaics (`moon_surface.rs`, inputs named with
SHA-256 in `NOTICE`) [code]; the stack adds the Moon's colour from its colour
indices (`moon_colour`, B−V 0.92) [code].

**The display.** `CameraResponse` (exposure follows 0.75, night depth 3 EV,
white adaptation 0.35, meter reflectance 0.18, meter floor 1) in
`illumination.rs`; `SkyLook` (`look.rs`): the calibration lights the imagery
was graded under (sun 2.5×(1, 0.98, 0.92), sky 0.8×(0.9, 0.95, 1.0)),
reflectance 6.5, exposure 1 EV, knee 0.5, veil bound 6, march steps 12/24
[code]. A film's `Look` (`tuile-film/src/look.rs`) carries the same values and
a preset for imagery read as stored (reflectance 0.7, exposure −1.5+2.3)
[code]. The stack adds CPU twins of the display roll-off and of the sun's disc
(`look::roll_off`, `look::displayed`, `disc.rs`) and `examples/sky_at.rs`,
which prints what a display should show along given lines of sight [code].

**The interactive viewer's closed form.** `AerialAir` (`aerial.rs`): aerosol
scattering 21·10⁻⁶ /m, anisotropy 0.76, strength 1, read by
`tuile-wgpu/src/scene_light.rs` [code]. No multiple scattering and no
absorption [code: docs/19 §8]. Whether every viewer path has moved to the
Hillaire tables (the aerial table, `tests/aerial_table.rs`) or some still draw
the closed form is [inferred] mixed; lot (b) settles it.

**Imagery radiometry** (`tuile-radiometry`) [code] harmonises tiles to one
another (gain fields, levels, a film's grade) and is explicitly *not a look*
(its README). It is not the air, and §10 (g) keeps the line.

**The scene language** (`docs/explorations/scene-language-design.md`, branch
`docs/scene-language-design`) [code] has `sky` (sun, Moon, stars),
`atmosphere` (an author's `clarity`, `haze`, `refraction`, … and, for exact
numbers, `physical:`) and `look` (exposure, contrast, saturation, white
balance). It leaves open "which of the atmosphere's physical numbers are part
of version 1". §6.5 proposes the answer: the TOML's schema.

---

## 2. The forward model

### 2.1 What is fitted

The forward model is a function `F(θ, scene) → observable` built only from
public functions of `tuile-atmosphere`, in f64, with `θ` the parameters of §4
and a scene a place, an eye height, a direction or set of directions, a Sun
(and Moon) position. It is evaluated by building `LutAtmosphere::new(params)`
— never `today()`, whose f32 storage is a transport format — and then querying
it. One `LutAtmosphere` serves every observable of one `θ`.

### 2.2 Observables, and what computes them

| Observable | Unit as fitted | Engine function | State |
|---|---|---|---|
| Sky radiance by direction and Sun elevation (whole dome, almucantar, principal plane) | `L/E₀`, sr⁻¹, per channel | `sky_radiance` / `march` with `None` length | exists [code] |
| Direct-beam transmittance, Sun colour at low elevation | dimensionless; slant optical depth `−ln T` | `transmittance`, `sunlight` | exists [code] |
| Aerosol optical depth at 550 nm | dimensionless | `AtmosphereParams::aerosol_depth` | exists [code]; grey (Ångström 0) |
| Ground irradiance, direct + diffuse, by Sun elevation including below the horizon | `E/E₀` | `sunlight · μ_s` + `level_irradiance` (table spans μ_s ∈ [−1, 1]) | exists [code] |
| Twilight curve: zenith radiance and ground irradiance from Sun +6° to −18° | `log₁₀(E/E₀)` | as above, Sun below horizon | exists [code]; accuracy of the MS approximation in deep twilight is a gap (§8) |
| Aerial perspective by distance: transmittance and veil along a horizontal or slant path | dimensionless, `L/E₀` | `march` with a length | exists [code] |
| **Horizon and limb profile**: luminance across the horizon, by eye altitude — transition width (degrees between 10 % and 90 % of the step) and contrast (log ratio of sky just above to ground just below) | degrees; log ratio | the march across elevations, with model ground below the horizon (`ends_on_ground`), plus the drawn ground's reflectance | **missing as an observable**: the pieces exist [code], the profile extractor does not |
| Refraction at the horizon by eye height | arcminutes | `refraction::refraction`, `RefractionTable` (stack) | exists on the stack [code] |
| Sun disc radiance and limb profile | `L/E₀` | `disc::disc_seen` (stack) | exists on the stack [code] |
| Moon disc-integrated irradiance by phase | Moon/Sun irradiance ratio, log | `moon_irradiance` | exists [code] |
| Moon disc radiance across the disc | `L/E₀` | Akimov + surface table | **missing CPU twin**: `disc.rs` states the reflector branch is not twinned [code] |
| Moonlit sky radiance | `L/E₀` | `march_under` with the Moon's radius × its irradiance | exists [code], not packaged |
| Displayed values after the look (fixed scenes) | sRGB code values | `SkyLook::exposure_scale`, metering in `light`, `look::displayed` (stack) | exists on the stack [code]; used for pictures and checks, **never fitted against** (§4.4) |
| Viewer closed form vs the model | `L/E₀`, transmittance | `AerialPerspective` | exists [code]; model-to-model fit (§4.5) |

### 2.3 What is missing on the CPU side (lot (b))

1. **A horizon/limb profile extractor**: for an eye height, a heading, a Sun
   and a ground reflectance, the displayed and the physical luminance against
   elevation across the horizon, at a resolution finer than any table, and
   the two scalars of the table above. Pure f64 composition of `march`.
2. **The Moon's disc on the CPU**: the reflector branch of `disc_seen`
   (phase, Akimov, surface albedo and relief), held to the shader like the
   emitter's.
3. **A packaged twilight probe** (an `examples/twilight_probe.rs` exists
   [code]; it is turned into a library function returning the curve).
4. **The observable layer itself** lives in the calibration crate, not in
   `tuile-atmosphere`: it composes public functions and adds no dependency.
   Any physics it finds missing goes into `tuile-atmosphere` as a function of
   its own, with a test, before the program uses it.
5. **Evaluation cost.** `LutAtmosphere::new` takes seconds [code: doc]. A fit
   of ten parameters by finite differences builds eleven atmospheres an
   iteration; thirty iterations and a few starts is some thousand builds,
   tens of minutes on one machine with builds run in parallel [inferred]. The
   model is not coarsened to go faster — the fitted model is the shipped one.

---

## 3. The datasets and the licence gate

### 3.1 The gate

Each dataset gets one of four verdicts:

- **C — commit**: the data (or a small extract) may live in the repository
  under `data/`, with its licence and citation. Public domain, US Government
  works, CC0, CC BY, Apache-2.0, MIT.
- **D — derived only**: the data is fetched by digest, never committed; the
  fitted parameters and small derived numbers (a handful of values) are
  committed with the citation. Terms that do not forbid redistribution but do
  not grant it either, or sizes that do not belong in git.
- **L — local only**: terms forbid redistribution or commercial use. Used, if
  at all, on a contributor's machine, and only if its terms allow publishing
  values fitted from it; never in CI, never a required input of the committed
  TOML.
- **X — excluded**: no licence stated, or terms that forbid the use. Not
  used.

A committed TOML must be reproducible from **C** and **D** inputs only, each
fetchable anonymously (§7.4). Anything uncertain is marked **owner** and is
**L** until decided.

### 3.2 The table

| # | Dataset | Measures, units, coverage, format | Licence (as found) | Verdict | Fact status |
|---|---|---|---|---|---|
| 1 | U.S. Standard Atmosphere 1976 (NOAA-S/T 76-1562, NASA-TM-X-74335) | T, p, density vs altitude to 1000 km; closed-form layers + tables; PDF | "Work of the US Gov. Public Use Permitted" | **C** (closed-form constants) | [verified: https://ntrs.nasa.gov/citations/19770009539] |
| 2 | Bodhaine, Wood, Dutton & Slusser 1999, *On Rayleigh optical depth calculations* (JAOT 16) | Rayleigh optical depth by wavelength, pressure and CO₂; King factor; closed-form fit | journal copyright; the formula is a fact | **C** (formula and derived β_R), cite | [memory] |
| 3 | Bucholtz 1995, *Rayleigh-scattering calculations for the terrestrial atmosphere* (Appl. Opt. 34) | τ_R and depolarisation tables for standard atmospheres | journal copyright; values are facts | **D**, cite | [memory] |
| 4 | Serdyuchenko–Gorshelev ozone cross-sections (Zenodo 5793206) | σ_O₃(λ, T), 213–1100 nm, 11 temperatures 193–293 K, 0.01 nm sampling; one 12.5 MB ASCII file | CC BY 4.0 | **C** for three derived cross-sections with attribution; file by manifest (**D**) for size | [verified: https://zenodo.org/record/5793206] |
| 5 | Total-column ozone climatology (Copernicus C3S satellite ozone; or NASA products) | DU by latitude and month; NetCDF; account required | Copernicus licence, free with attribution | **owner** (account; terms not read) | [memory] |
| 6 | OPAC 4.0 (Hess, Koepke & Schult 1998; repacked, Zenodo 7275005) | aerosol components and mixtures: SSA, asymmetry, phase functions, extinction by wavelength and humidity; ~1 MB | "Other (Public Domain)" | **C** (derived per-type ϖ, g, Ångström; the archive by manifest) | [verified: https://zenodo.org/records/7275005]; content of the files not read |
| 7 | AERONET V3 direct-sun AOD and Ångström; V3 almucantar inversions (SSA, asymmetry, phase function, sky radiances) | per-site ASCII; AOD 340–1640 nm | "public domain data … contributed by the International AERONET Federation"; "The PI has priority use … is entitled to be informed of any other use"; cite key papers; redistribution and commercial use not addressed; the items are "recommended guidelines" | **D**: no site files mirrored; derived numbers with citation and acknowledgement; **owner**: whether to inform the site PIs before publishing fitted values | [verified: https://aeronet.gsfc.nasa.gov/new_web/data_usage.html]; inversion product list [search] |
| 8 | TSIS-1 Hybrid Solar Reference Spectrum (Coddington et al. 2021, GRL 48) | extraterrestrial spectral irradiance 202–2730 nm, 0.01–0.001 nm, ~0.3 % uncertainty 460–2365 nm; CEOS-recommended since 2022 | **no terms found** on the LISIRD or CEOS pages | **owner**; **D** at most (three derived band values) pending a statement | [verified: https://calvalportal.ceos.org/tsis-1-hsrs]; LISIRD page returned no text |
| 9 | ASTM G173-03 AM1.5 reference spectra (tables hosted by the US national renewable-energy laboratory) | direct normal and global tilted irradiance, W m⁻² nm⁻¹; one atmosphere: US 1976, air mass 1.5, turbidity 0.084 at 500 nm, 1.42 cm water, 0.34 cm ozone; SMARTS 2.9.2 | data offered freely under the host's data disclaimer (not read); the standard's text is ASTM's | **D**, **owner** (read the disclaimer) | [verified: https://www.nlr.gov/grid/solar-resource/spectra-am1.5.html] |
| 10 | Kider et al. 2014 clear-sky measurements (*A Framework for the Experimental Comparison of Solar and Skydome Illumination*, ACM TOG 33) | spectral sky radiance samples, HDR sky images, pyranometer irradiance; two days in 2013, one rooftop site; .7z archives | Apache-2.0 | **C** for extracts with notice; archives by manifest (**D**) | [verified: https://github.com/spectralskylight/sky-measurements-2014]; sample count and spectral range not on the page |
| 11 | Prague sky model (Wilkie et al. 2021, *A fitted radiance and attenuation model for realistic atmospheres*) | fitted sky radiance and transmittance by altitude, visibility, albedo; data 103 MB (ground) to 2.2 GB (full), on a file-sharing host | code Apache-2.0; **data file's licence not stated separately** | **owner**; **L** until decided (an oracle, never committed) | [verified: https://github.com/PetrVevoda/pragueskymodel], [verified: https://cgg.mff.cuni.cz/publications/skymodel-2021/] |
| 12 | Hosek & Wilkie 2012 sky model, C source and data | analytic sky by turbidity and albedo | **no licence stated** | **X** | [verified: https://cgg.mff.cuni.cz/projects/SkylightModelling/] |
| 13 | libRadtran 2.0.6 (Mayer & Kylling 2005; Emde et al. 2016) as a radiative-transfer oracle | computed radiances, any geometry (incl. spherical, limb) | GPL; run as a separate tool, never linked | **owner**: committing small tables of its *output* with the input files (output is generally not covered by the GPL; bundled data files carry their own terms) | [verified: https://www.libradtran.org/doku.php] |
| 14 | BSRN surface radiation (Driemel et al. 2018) | 1-min direct, diffuse, global irradiance | "must not be passed to a third party without the agreement of the WRMC"; "direct commercial use (selling) … is forbidden"; for bona fide research | **L** at most, **owner**; recommended **X** for an engine others ship commercially | [verified: https://bsrn.awi.de/data/conditions-of-data-release/] |
| 15 | ROLO lunar irradiance model (Kieffer & Stone 2005, AJ 129) | disc-integrated lunar irradiance, 32 bands 350–2450 nm, vs phase and libration; 328 coefficients; ~1 % fit residual, absolute scale 5–10 % | USGS lists usage "Public Domain" | **C** (coefficients), cite | [search]: the USGS media page now returns 404 |
| 16 | Allen's magnitude law of the Moon; Hestroffer & Magnan 1998 solar limb law | already in the code | published facts | **C** (already committed) | [code] |
| 17 | MODIS MCD43 albedo; MERRA-2 aerosol monthly (AOD 550); CALIPSO L3 aerosol profiles | per-place albedo, AOD climatology, aerosol extinction profiles; HDF/NetCDF; free account | NASA Earth science open data policy | **D**, **owner** (account needed: not reproducible anonymously) | [memory]; the policy page refused the fetch (403) |
| 18 | CAMS reanalysis / aerosol climatology | AOD and species, 3-D extinction | Copernicus licence | **owner**, as 17 | [memory]; licence PDF URL tried is gone (404) |
| 19 | Surface visibility (meteorological optical range) from public weather-station archives | km, hourly, worldwide | US Government archives, open | **D**, **owner** (to be read) | [memory] |
| 20 | Limb radiance profiles from orbit (e.g. a NASA limb-profiler's L1 radiances) | radiance vs tangent height, UV–NIR | NASA open data | **D**, **owner** | [memory] |
| 21 | CIE S 011 / ISO 15469 standard general skies | relative luminance gradation and indicatrix by sky type | the standard is sold; coefficient sets are published in papers | **owner**; at most the 15 coefficient sets as facts, never the text | [memory] |

Imagery products (a cloudless mosaic under a non-commercial licence, a global
true-colour composite tone-mapped for display) are **not calibration inputs
of the air** and stay out of this table; they belong to §10 (g).

### 3.3 What each dataset pins

- **Rayleigh column and its spectral shape**: 1 + 2 + 3, derived, not fitted.
  The engine's 13.558·10⁻⁶ /m × 8 km gives τ_R(550) = 0.1085 [code]; the
  standard-atmosphere value is nearer 0.097 [memory]. If confirmed, that ten
  percent is the first finding of lot (d), and it is a per-planet constant.
- **Ozone**: 4 for the ratio between channels, 5 for the column by season.
- **Aerosol type (ϖ, g)**: 6 for priors by type, 7 (inversions) for measured
  values at sites.
- **Aerosol load and its vertical spread**: 7 (AOD), 17 (profiles), 19
  (surface extinction: `β = 3.912 / MOR`, Koschmieder [memory]) — the pair
  AOD/scale height is identifiable only from two of these together (§5.3).
- **Sky radiance shape**: 10 (measured dome), 7 (almucantar), 13 and 11
  (computed oracles at any geometry, any Sun elevation).
- **Sun**: 8 (spectral weights at the three wavelengths, the photometric
  scale of `E₀`), 9 (end-to-end ground irradiance in one defined atmosphere).
- **Moon**: 15.
- **Horizon and limb**: 13 in spherical geometry, 19 for the contrast of
  far ground, 20 for the limb from orbit.

---

## 4. The parameters

### 4.1 Medium

| Parameter | Today | Physical bounds | Identifiable from | Kind |
|---|---|---|---|---|
| Rayleigh scattering RGB | 5.802, 13.558, 33.1 ·10⁻⁶ /m | derived: ±5 % of the standard-atmosphere value | 1–3 (derived); checked by zenith sky colour and direct-beam colour | **per-planet constant**, not fitted |
| Rayleigh scale height | 8 000 m | 7 000–9 000 (US 1976: ~8.4 km at 288 K [memory]) | 1 (derived); horizon/limb profiles weakly | per-planet constant |
| Aerosol optical depth at 550 nm (or turbidity) | 0.1085 (T = 2) | 0.01–1.5 for "clear" to "hazy" presets | 7, 19, sky aureole (with g), aerial perspective | **condition** → presets |
| Aerosol scale height | 1 200 m | 300–4 000, under the Rayleigh's | 17; aerial perspective at two eye heights; horizon width by altitude | condition |
| Aerosol single-scattering albedo ϖ | 0.9 | 0.80–0.99 (Dubovik 2002: 0.88–0.98 [memory: docs/19]) | 6, 7; ground irradiance diffuse/direct split | condition (aerosol type) |
| Aerosol anisotropy g | 0.8 | 0.55–0.85 | 7 (phase function), aureole width in 10/13 | condition (type) |
| Ozone absorption RGB at peak | 0.650, 1.881, 0.085 ·10⁻⁶ /m | channel ratios fixed by 4; magnitude from column 250–450 DU [memory] | twilight zenith colour, low-Sun transmittance colour | ratio per-planet, **column** condition |
| Ozone centre, half-width | 25 km, 15 km | 20–30 km, 10–20 km | weakly, twilight only | per-planet constant, not fitted |
| Thickness | 100 km | fixed | — | per-planet, not fitted (table layout) |
| Ground albedo (in the model's multiple scattering) | 0.3 | 0.05–0.9 | diffuse irradiance, horizon brightness | **condition and place** → §10 (g) |
| Refractivity, its scale height (stack) | 2.87·10⁻⁴, 9 600 m | from 1 (density, temperature lapse) | refraction at the horizon | per-planet constant, derived |

### 4.2 Sources

| Parameter | Today | Identifiable from | Kind |
|---|---|---|---|
| Sun angular radius | 0.004652 rad | astronomy | constant, not fitted |
| Solar spectral weights at 680/550/440 nm, `E₀` photometric scale | white (1,1,1) by convention [code: docs/19 §4.1] | 8 | constant, derived (**owner**: keep "outside-air Sun = white" or take 8's colour — this moves the Sun's colour everywhere) |
| Limb darkening power law `α(λ) = a + b/λ` | −0.023, 0.292 (stack) | published (Hestroffer & Magnan); checkable against 8 at disc scale | constant, not fitted |
| Moon: full-Moon magnitude, phase law coefficients | −12.73; 0.026, 4·10⁻⁹ | 15 | constant, **fitted** against ROLO's disc-integrated irradiance at the three wavelengths |
| Moon colour indices | B−V 0.92 (stack) | 15's spectral shape | constant, derived |
| Earth geometric albedo (earthshine) | 0.434 | published; varies ±10 % with clouds [code: module doc] | constant, not fitted |

### 4.3 What calibration may touch

Calibration **sets** the medium's condition parameters, the Moon's photometric
constants, and **derives** (by formula from cited data, not by fitting) the
per-planet constants. It **checks** but does not change what is published
physics already in the code (limb law, Akimov, Allen's form).

### 4.4 Look: out of bounds

Exposure (`exposure_ev`), contrast, saturation, highlight knee, white
adaptation, night depth, exposure follows, `air_ev`, `air_saturation`,
`air_veil`, disc scales, glare, town lights: **artistic or photographic, never
fitted**. They move into the TOML in lot (a) so that one file holds every
default, in a section the program refuses to write (§6.2).

Two look values have a physical reading and are treated apart:

- **The calibration lights** (`LOOK_SUN_LIGHT` 2.5, 2.45, 2.3 and
  `LOOK_SKY_LIGHT` 0.72, 0.76, 0.8) are documented as "what a clear day's sun
  45° up gives level ground" under the physical air [code: `tuning.rs`]. Their
  **ratio and colour** are a function of the reference medium and can be
  derived; their **overall scale** is the imagery's (what an imagery value of
  one means) and belongs to §10 (g).
- **Meter reflectance 0.18** and **EV100 15** are conventions (ISO metering,
  sunny-16), not measurements. Kept, not fitted.

March steps, table sizes and the veil bound are accuracy or drawing, not
calibration: kept in the TOML as today, never written by the fit. The veil
bound is a candidate *cause* of the sharp horizon (§8.1), which is exactly why
the fit must not run before it is diagnosed.

### 4.5 The viewer's closed form

Where the viewer still draws `AerialAir` (§1), its three numbers are fitted
**to the CPU model**, not to data: a second stage, after the medium, that
minimises the difference between the closed form's transmittance and veil and
the model's over the viewer's range of heights and distances. The TOML records
them in their own section with the model-to-model residual. If lot (b) finds
the closed form no longer drawn, the section is dropped instead.

### 4.6 The reference atmosphere

The renderer's units are defined by a *reference* atmosphere — "a clear day's
at today's constants … does not move with the tuning" [code: docs/19 §8].
Calibrating the default medium must not silently change the units every
imagery calibration was made in. The TOML therefore keeps a `[reference]`
section, transcribed in lot (a) and **frozen**: the default medium may change,
the reference stays until the owner moves it (§11).

---

## 5. The objective and the constraints

### 5.1 Residuals, in physical units

- **Sky radiance**: `ln(L_model/E₀) − ln(L_meas/E₀)` per channel and
  direction: relative error, which treats the aureole (hundreds of times the
  anti-solar sky) and the dark sky alike.
- **Transmittance / AOD**: difference of optical depths (dimensionless).
- **Irradiance and twilight**: `log₁₀` of `E/E₀` (twilight spans six decades).
- **Aerial perspective**: transmittance difference and `ln` of the veil.
- **Horizon/limb profile**: transition width in degrees, contrast as a log
  ratio, by eye altitude.
- **Moon**: `ln` of the irradiance ratio.

No residual is taken on displayed sRGB values: the medium is fitted in the
model's own normalised radiance, so exposure, white balance and roll-off can
neither help nor hurt the fit.

### 5.2 Weights and loss

Each residual is divided by its stated measurement uncertainty (dataset σ;
for computed oracles, a declared model-agreement tolerance). Each **group**
(dataset × observable) is weighted by `1/N_group`, so a dense dataset cannot
outvote a sparse one by count. A robust loss (Huber, scale 1 in σ units, by
iteratively reweighted least squares around the least-squares solver) keeps a
cloud-contaminated scan from dragging the fit. Weights are declared in the
program's input file, committed, and part of the provenance.

### 5.3 Identifiability and degeneracies

- **AOD vs aerosol scale height**: a column measurement fixes their product's
  integral; only a second observable separates them — surface extinction
  (visibility), aerial perspective at two eye heights, or the horizon width
  by altitude.
- **AOD vs g**: both brighten the aureole; the angular *shape* of the
  almucantar separates them, its level does not.
- **ϖ vs ground albedo**: both raise diffuse irradiance; the direct/diffuse
  split at two albedos (or the zenith radiance) separates them.
- **Rayleigh column vs scale height**: one is fixed by surface pressure; not
  fitted, so no degeneracy.
- **Ozone column vs Rayleigh** in the twilight colour: the Rayleigh is fixed,
  leaving ozone identifiable.
- **Absolute scale vs exposure**: absent by construction (§5.1).
- **Grey aerosols**: the model has one aerosol depth for all channels [code];
  measured Ångström exponents of ~1.3 [memory] cannot be matched. The fit
  matches 550 nm and reports the red/blue residual as a modelling gap (§8).

The program reports the parameter covariance (from `JᵀJ` at the optimum,
scaled by the residual variance), the correlation matrix, and a profile of
the objective along each pair whose correlation exceeds 0.9. A correlation
above 0.98 fails the run: the data cannot identify that pair, and a value
would be noise presented as calibration.

### 5.4 Hard constraints and priors

- **Bounds** (§4.1), enforced by reparametrisation (log for positive values,
  logistic for bounded ones), not by clamping.
- **Aerosols lie under the molecules**: `H_M < H_R` (the existing constraint in
  `KNOBS`) [code].
- **Energy**: ϖ ≤ 1, albedo ≤ 1; the multiple-scattering factor stays below
  one (it does whenever these hold [inferred]).
- **Monotonic laws**, checked on the candidate: transmittance decreases with
  air mass; ground irradiance decreases with Sun depression; sky radiance is
  positive everywhere (never black: the night floors are not parameters and
  are not touched).
- **The engine's invariants**: the candidate TOML is a pull request, and its
  checks run every engine test; the program additionally runs the
  `tuile-atmosphere` invariants it can call as functions and refuses to write
  a candidate that breaks one.
- **Soft priors**: a Gaussian on each condition parameter centred on its
  climatological or type value (OPAC, AERONET climatology) with a width from
  that source, so a weakly constrained parameter stays physical.

### 5.5 The optimiser

**`levenberg-marquardt`** 0.15.0 (MIT, released 2025-08-03, built on
nalgebra, 1.7 M downloads) for the least squares
[verified: https://crates.io/api/v1/crates/levenberg-marquardt]; the
workspace already has nalgebra 0.35 [code: `Cargo.toml`] — the version match
is to check in lot (d). **`argmin`** 0.11.0 (MIT OR Apache-2.0, released
2025-09-28, 6 M downloads) [verified: https://crates.io/api/v1/crates/argmin]
as the fallback and for derivative-free polishing (Nelder-Mead) where a
residual is not smooth. No optimiser is written here. Jacobian by central
finite differences with steps relative to each parameter's scale.

**Multi-start**: eight starts drawn in the bounds from a seeded generator
(seed in the input file); the best is kept and the spread of the others is
reported — two distinct minima within the noise fail the run, for the same
reason as §5.3.

### 5.6 Determinism

Same inputs, same TOML, bit for bit:

- every input is pinned by SHA-256 and the program refuses a mismatch;
- the seed is an input; evaluations may run in parallel but results are
  gathered in parameter order and reduced serially;
- `f64::exp`/`powf` go to the platform's maths library, which is not
  guaranteed identical across operating systems [inferred]; so **each fitted
  value is written rounded to a declared number of significant digits** (by
  default two digits finer than its 1σ), which absorbs last-bit differences;
  the reference platform is the CI runner (§7.4), whose output is
  authoritative;
- floats are written as the shortest text that reads back to the same value.

Runtime: tens of minutes for the medium on one machine [inferred, §2.3]; the
Moon in seconds.

---

## 6. The TOML and how the engine loads it

### 6.1 Where it lives

`crates/tuile-atmosphere/air-defaults.toml`. Inside the crate's directory
because the crate is published to crates.io (`release-crates.yml`) [code] and
a package can only embed what its own directory holds.

### 6.2 Schema, version 1

```toml
schema = "tuile-air-defaults/1"

[provenance]
written_by   = "transcription"          # or "fit"
program      = "tuile-air-calibration 0.1.0"
commit       = "<the commit the program ran from>"
inputs       = [ { id = "us-standard-atmosphere-1976", sha256 = "…" } ]   # empty for a transcription
fit_config   = { path = "crates/tuile-air-calibration/fit.toml", sha256 = "…" }
objective    = { total = 0.0, groups = {} }

[medium.rayleigh]                        # per-planet; written by "derive"
scattering_per_m = [5.802e-6, 13.558e-6, 33.1e-6]
scale_height_m   = 8000.0

[medium.aerosol]                         # condition; written by "fit"
turbidity        = 2.0                   # exactly one of turbidity, aod_550
scale_height_m   = 1200.0
single_scattering_albedo = 0.8999999999999999   # the bits of 3.996/4.440, not 0.9
anisotropy       = 0.8

[medium.ozone]
absorption_per_m = [0.650e-6, 1.881e-6, 0.085e-6]
centre_m         = 25000.0
half_width_m     = 15000.0

[medium.refraction]
refractivity     = 2.87e-4
scale_height_m   = 9600.0

[planet]
thickness_m      = 100000.0
ground_albedo    = 0.3

[sun]
angular_radius_rad = 0.004652
limb_darkening   = { law = "power", a = -0.023, b_um = 0.292 }

[moon]
full_moon_magnitude = -12.73
sun_magnitude       = -26.74
phase_law           = { linear_per_deg = 0.026, quartic_per_deg4 = 4e-9 }
colour_b_v          = 0.92
earth_geometric_albedo = 0.434

[reference]                              # frozen: defines the renderer's units
# a full copy of [medium.*] and [planet] as of the transcription

[viewer]                                 # model-to-model; f32 in the engine
mie_scattering_per_m = 21e-6
mie_anisotropy       = 0.76
strength             = 1.0

[look]                                   # never written by the fit
calibration_sun_rgb  = [2.5, 2.45, 2.3]  # as the f32 products the code computes (written to round-trip)
calibration_sky_rgb  = [0.72, 0.76, 0.8]
reflectance          = 6.5
exposure_ev          = 1.0
highlight_knee       = 0.5
veil_bound           = 6.0
march_steps          = [12, 24]

[camera]                                 # never written by the fit
exposure_follows = 0.75
night_depth_ev   = 3.0
white_adaptation = 0.35
meter_reflectance = 0.18
meter_floor      = 1.0

[uncertainty]                            # 1σ, same keys; absent for a transcription
"medium.aerosol.scale_height_m" = 0.0

[[preset]]
name = "clear"                           # today's AtmosphereParams::clear
medium.aerosol.turbidity = 1.3
[[preset]]
name = "hazy"
medium.aerosol.turbidity = 4.0
```

Rules of the schema:

- **Units in key names** (`_m`, `_per_m`, `_rad`, `_deg`, `_um`, `_ev`);
  dimensionless keys carry none.
- **Exact bits.** The transcription stores the float each constant *is* today,
  in its type: `MIE_SINGLE_SCATTERING_ALBEDO` is the f64 quotient 3.996/4.440,
  not 0.9; the calibration sun is the f32 product `0.98f32 * 2.5`, not the f32
  nearest 2.45 [code: `look.rs` builds them that way]. Lot (a)'s test catches
  any slip.
- **Sections the fit may write** are listed in the program, and it refuses to
  write any other: `[look]` and `[camera]` are carried over byte for byte.
- **Versioned**: `schema` changes on any incompatible change; the engine
  refuses a schema it does not know, at build time.
- **Presets** are partial overlays of the default, by key path.
- **No defaults inside the engine besides this file**: `params.rs`,
  `tuning.rs` `KNOBS` defaults, `illumination.rs`, `look.rs` and `aerial.rs`
  read their constants from it.

### 6.3 Loading: parsed at build time

Choice: **a `build.rs` in `tuile-atmosphere` parses the TOML and writes the
constants as Rust `const`s** into `OUT_DIR`, which the modules `include!`.
`toml` becomes a *build-dependency* only (it is already in the workspace's
lock, 1.1 in `tuile-viewer` [code]).

Why not `include_str!` and a runtime parse:

- several defaults are `const` today and used in `const` contexts
  (`CameraResponse::TODAY`, `KNOBS`' default texts, `DEFAULT_MARCH_STEPS`)
  [code]; a runtime parse would turn them into lazily initialised statics and
  ripple through every user;
- a runtime parse is a failure path (a panic on first use) in every host,
  including the browser; a build-time parse fails the build instead;
- the wasm binary gains nothing — no parser, no serde, no file I/O — so rule
  2 of `CLAUDE.md` (the core compiles to wasm) and rule 8 (stable wasm crates)
  are untouched;
- float parsing (`str::parse::<f64>`, correctly rounded) and writing
  (shortest round-trip) are exact both ways, so the build-time path is
  bit-identical to a literal.

The `KNOBS` default texts are generated from the same values, so the
documentation of a tuning value cannot drift from its default.

### 6.4 Overrides

Order, last wins: **TOML default → preset → scene document → host tuning**
(environment through `AirTuning`, then a host's flags — today's order between
the last two is kept [code: docs/19 §8]). Hosts that want a file of their own
(the desktop viewer has `toml` already) read one of the same schema; the
schema's types are exposed by `tuile-atmosphere` behind an optional `serde`
feature, so a host parses with its own `toml` and the core stays parser-free.
Nothing is a switch: there is no "use the TOML" flag — the TOML *is* the
defaults (lot (a) deletes the literal constants).

### 6.5 The scene document

`atmosphere.physical` takes the keys of `[medium.*]` and `[planet]` with the
same names and units, each value an expression of time as the scene language
allows; `sky` takes the `[sun]` and `[moon]` keys a scene may set; `look` the
`[look]` and `[camera]` ones. A preset is `atmosphere.use`. The answer to the
scene language's open question "which physical numbers are in version 1" is
proposed as: `[medium.aerosol]`, ozone column, ground albedo — the condition
parameters — and nothing that is a per-planet constant, which a scene changes
only by choosing another planet.

### 6.6 The tests that hold it

1. **The engine's defaults equal the TOML**: one test per module, comparing
   every constant to the file read by the test with `toml` as a
   dev-dependency, bit for bit (`to_bits`).
2. **The committed TOML is what the program writes**: the program's `check`
   command (§7.2) recomputes from the declared inputs and diffs; for a
   transcription it is cheap and runs in CI on every pull request; for a fit
   it runs in the manual workflow (§7.4) and in CI whenever the TOML, the
   inputs manifest or the fit configuration change.
3. **`today.tables` is the default's**: the existing test, unchanged; a fitted
   TOML lands together with its rebaked tables.

---

## 7. The program

### 7.1 Crate

`crates/tuile-air-calibration`, binary `tuile-air-calibration`, `publish =
false`. It depends on `tuile-atmosphere` (public API only), `toml`, `serde`,
the optimiser crates, `nalgebra`, `parquet` and `image` (all in the workspace
already but the optimisers) and an HTTP client for `fetch`. `tuile-atmosphere`
gains no dependency other than the `toml` build-dependency and an optional
`serde` feature.

### 7.2 Commands

All non-interactive; each prints a JSON summary on stdout and exits non-zero
on any refusal, so an agent can drive it.

- `fetch [--only <id>]`: downloads every manifest entry it may (anonymous
  only by default) into the cache, verifies SHA-256, refuses mismatches.
- `verify`: re-hashes the cache and the committed data; reports missing and
  restricted entries.
- `derive`: computes the per-planet constants from their cited formulas and
  data (Rayleigh, refractivity, ozone ratios, solar weights).
- `fit [--stage medium|moon|viewer]`: runs §5 over the declared inputs; writes
  a candidate TOML and the report.
- `report`: rebuilds the report from a candidate.
- `write`: copies an accepted candidate over the committed TOML, carrying
  `[look]` and `[camera]` unchanged, and rebakes `today.tables` with the
  existing example's code path.
- `check`: `derive` + `fit` from scratch and a byte diff against the committed
  TOML; the reproducibility test.
- `transcribe`: writes the TOML from today's constants (lot (a) only).

### 7.3 Data

- `crates/tuile-air-calibration/data/manifest.toml`: per dataset an `id`, the
  URLs, the SHA-256 of each file, the licence as quoted, the verdict of §3.1,
  the citation, and whether it needs an account.
- `data/references/`: small **C** tables (a few KB each: the three ozone
  cross-sections, the OPAC per-type values, the ROLO coefficients, oracle
  output tables if the owner allows them), each beside its licence and
  citation, and each listed in `NOTICE` as the star catalogue and the Moon's
  surface already are [code].
- The cache: outside the repository (the user's cache directory), never
  committed.
- `fit.toml`: the scenes, weights, priors, seed, tolerances — committed and
  digested into the provenance.

### 7.4 Running it

Locally with `cargo run -p tuile-air-calibration -- check`. In CI as a manual
workflow (`air-calibration.yml`, `workflow_dispatch`) that fetches by digest,
runs `check` or `fit`, and uploads the report. It needs no secret: datasets
behind accounts are not inputs of the committed TOML unless the owner decides
otherwise (§11).

### 7.5 The report

- **Tables as Parquet** (never CSV): every residual with its group, weight,
  scene and observable; the parameters with value, 1σ, bounds and prior; the
  correlation matrix; the multi-start spread.
- **Pictures a person opens**: before/after sky pictures of fixed scenes,
  made on the CPU through the model and `look::displayed` (no GPU needed):
  noon over a plain, a low Sun across the solar azimuth, the horizon from
  ground, 3 km, 10 km and orbit, civil and nautical twilight, a full and a
  crescent Moon. Plus the horizon profiles as plotted curves, the almucantar
  fits, the twilight curve. PNG.
- A one-page summary (Markdown beside the Parquet files) of what moved, by how
  much, in which unit.

The GPU pictures of the same scenes are the reviewer's step, on demand
(`gpu-tests.yml`), and the films are opened, as every render is.

---

## 8. What calibration cannot fix

### 8.1 The sharp horizon

A real horizon is soft: distant ground converges to the sky's colour just
above it, and the sky near the horizon brightens and whitens. In the model,
with today's aerosols (β ≈ 9·10⁻⁵ /m at sea level [code]), a horizontal path
of 50 km has an optical depth of about five [inferred], so the model's own
far ground is already all veil: **the CPU model, at ground level, should not
produce a sharp horizon.** If the picture is sharp, the likely causes are in
the drawing and the integration [inferred, to be measured]:

- the **veil's soft cap** (`VEIL_BOUND`, 6 × the light of ground of
  reflectance 0.1) holding far ground darker than the sky it should meet;
- the drawn ground's reflectance (`reflectance` 6.5) against the model's
  ground albedo 0.3 under the horizon in the sky-view: two grounds of
  different brightness meeting at one line;
- the sky-view's rows near the horizon and the aerial table's farthest slice
  and azimuth resolution (being widened by #618);
- the tables' sphere (`LUT_RADIUS` 6 360 km) against the osculating sphere the
  terrain is drawn on: the horizon in the tables falls a little off the
  terrain's;
- the geometric silhouette of the terrain against the sky, not antialiased.

What tells them apart is **the horizon profile of §2.2 computed three ways**:
the CPU model alone, the CPU model composed with the drawn ground, and the
GPU picture. CPU soft and picture sharp: drawing (`fix/horizon-softness`).
CPU sharp against the oracle (libRadtran in spherical geometry) or against
observed contrast (visibility, limb profiles): model or parameters; then the
sensitivity of the width to AOD and scale height within their bounds says
which — if no physical value reaches the observed width, it is a modelling
gap (one exponential aerosol layer with no boundary-layer top, no aerosol
multiple scattering along the aerial path beyond Hillaire's isotropic term).
Only after the drawing fix does the fit hold the profile as an observable.

**Resolved (#620, 2026-12-20).** The first cause was the drawing: the veil's
soft cap. Made a continuous family (`tuile_atmosphere::veil`: bound `B`,
release `1 - T^p`) and fitted by CMA-ES against Koschmieder's contrast
transmittance and the edges a bound draws at depth steps
(`tuile-air-calibration veil`), the bound goes to none and the release is
not identified; the default is the air's whole veil. Ridge tops then follow
`C0 T` within 0.08 from 3.75 km, 36 km and 214 km, each farther ridge paler.

### 8.2 Other gaps

| Gap | Effect | What it would need |
|---|---|---|
| Three monochromatic channels, not spectral | the Sun's colour at the horizon, twilight hues, Rec. 709 luminance of monochromatic channels is not photometric | spectral CPU reference (~16 wavelengths) projected to RGB, as docs/19 §4.1 plans |
| Grey aerosols (Ångström 0) | red/blue balance of haze and of the aureole | aerosol extinction per channel (one more parameter, the Ångström exponent) |
| One exponential aerosol layer | no mixed boundary layer with a top, no elevated layers, no stratospheric background | a layered profile in `AtmosphereParams` (`#[non_exhaustive]` leaves room [code]) |
| Hillaire's isotropic multiple scattering | deep twilight, Earth's shadow, very turbid skies | a higher-order or Monte Carlo reference on the CPU, compared against the oracle |
| No clouds, no volumetric shadows (crepuscular rays) | — | outside this program |
| Table resolutions (256×64, 32×32, 192×108, 256×16) | interpolation error near the horizon and the terminator | measured by comparing table lookups with direct marches; the fit uses direct marches where it can |
| Moon disc not twinned on the CPU | the Moon's appearance cannot be held to data | lot (b) |
| No absolute ground radiometry of imagery | the overall brightness of the ground | §10 (g), the radiometry workstream |

---

## 9. Effects on what is recorded

Frozen film digests (`a_default_films_pictures_are_the_same_to_the_byte`,
`an_atmosphere_films_pictures_are_the_same_to_the_byte`, frozen on one GPU
[code: docs/19 §8]), `today.tables`, the GPU tests' goldens, the stars and
discs pictures, and the film names (`engine::film_prefix` carries the look
[code: docs/19 §8]) **all move when a default moves.**

- **Lot (a) moves none of them.** It is a pure move of constants into the TOML;
  its acceptance is that every digest and `today.tables` are byte-identical.
- **Every later lot that changes a value** lands with: the rebaked
  `today.tables`; a `gpu-tests.yml` run linked in its pull request; the films
  re-rendered and opened; the goldens re-frozen in the same pull request with
  the reason; and the owner's decision. Frozen digests are never edited
  without that.
- **The TOML's digest enters the film's name**, so a film made under other
  defaults is another film, never a cached one (this follows today's rule
  that every value that changes the picture is in the name).

---

## 10. The plan in lots

Order and dependencies:

```
stack (5 PRs) ──> #618 apparent-sun lighting ──> fix/horizon-softness
       │                     │                          │
      (a) prepared now, rebased over them, lands after #618
      (b) after #618 ─────────────────────────────┐     │
      (c) any time (no engine change)             │     │
                                                  v     v
                                     (d) medium fit — only after the horizon fix
                                     (e) Sun and Moon — after (b), (c)
                                     (f) presets — after (d)
                                     (g) per imagery source — after (d), with radiometry
                                     (h) scene document — after (a); values after (f)
```

**Rule: no fitted value lands before `fix/horizon-softness` is merged.**
Lots (a)–(c) change no picture.

### (a) Constants → TOML, bit-identical

Write `air-defaults.toml` by transcription (including the stack's and #618's
constants: refractivity, limb law, Moon colour), the `build.rs`, the generated
constants, and delete the literals. *Acceptance*: every test of the workspace
passes unchanged; `today.tables` byte-identical; the frozen film digests
unchanged on a `gpu-tests.yml` run linked in the PR; wasm check green; the
tests of §6.6 (1) present and seen failing when one value of the TOML is
nudged by one ulp. *A person checks*: the diff deletes literals and adds a
file whose numbers they can read against `docs/19` §8.

### (b) CPU forward-model gaps

The horizon/limb profile extractor; the Moon's disc reflector twin; the
twilight curve as a function; settle whether the viewer's closed form is
still drawn. *Acceptance*: each held to the shader by a test, as the stack's
twins are; no picture moves. *A person checks*: the horizon profiles printed
for ground, 3 km, 10 km and orbit, CPU against the GPU picture of the same
view — the material the horizon fix is diagnosed with.

### (c) Dataset manifest, licence table, fetch/verify

The crate, `manifest.toml` with §3's table, `fetch`, `verify`, `NOTICE`
entries for anything committed. *Acceptance*: `verify` green in the manual
workflow from an empty cache; every entry has a licence quote and verdict; no
**L** or **X** entry is fetchable by default. *A person checks*: the licence
table in the PR body.

### (d) Fit of the medium

`derive` (Rayleigh, refractivity, ozone ratios), then `fit --stage medium`
against AERONET-derived values, the measured dome, the oracle tables, the
horizon profiles. Writes a fitted `[medium.aerosol]`, ozone column and the
derived constants, with uncertainties. *Acceptance*: residuals by group in the
report within declared tolerances; no correlation over 0.98; multi-start
agrees; `check` reproduces the TOML; GPU run, films opened, goldens re-frozen,
owner's go. *A person checks*: the before/after pictures and the one-page
summary.

### (e) Sun and Moon

Solar weights (per the owner's decision on the white convention), Moon
photometry fitted to ROLO, limb law checked. *Acceptance*: Moon irradiance by
phase within ROLO's ~1 % residual plus its declared absolute uncertainty;
pictures of a full and crescent Moon opened.

### (f) Presets by condition

`clear`, `hazy` and today's default rebuilt on physical bases: aerosol types
(OPAC) × AOD quantiles from the climatology; optionally a small table of AOD
and ozone by latitude band and month (owner). *Acceptance*: each preset's
provenance names its inputs; pictures per preset.

### (g) Per imagery source

The atmosphere over one imagery source is not assumed configured like over
another. **The line**: this program owns the air — the medium and the
functions that say what the air does. **The radiometry workstream**
(`tuile-radiometry`, docs/18) owns what an imagery value means — its
reflectance scale (`reflectance` 6.5 / 0.7), whether it is decoded or read as
stored, its tone curve, and whether the air of its capture is already in it
(an uncorrected or display-graded mosaic carries haze; drawing the air again
counts it twice). What this lot adds: a per-source profile key in the TOML
schema holding only *air* values that depend on the source — the ground
albedo under the air for that source's region and season (from a public
albedo product, never from the imagery), and the share of the veil already
baked into it as the radiometry workstream measures it — with the
calibration lights' scale left to radiometry. *Acceptance*: two sources with
different profiles draw different air over the same place, each traced to
its inputs.

### (h) The scene document

`atmosphere.physical`, `sky`, `look` read the schema of §6.5; a preset is
`use:`. *Acceptance*: a scene document that sets every `physical` key to the
TOML's values renders the same digest as no scene document.

---

## 11. Decisions for the owner

1. **Licences marked owner** in §3.2: TSIS-1 (no terms found); ASTM G173 (host
   disclaimer); AERONET (inform the site PIs before publishing fitted values?);
   the Prague model's data; libRadtran output tables committed as fixtures;
   BSRN (recommended excluded); datasets needing accounts (MODIS, MERRA-2,
   CALIPSO, CAMS, C3S) as inputs of a committed TOML or not.
2. **Anonymous reproducibility**: is "the committed TOML is reproducible
   from anonymously fetchable inputs" the rule, or may CI hold account
   credentials?
3. **The reference atmosphere**: frozen at today's values (recommended), or
   moved with the default — which moves every imagery calibration.
4. **The Sun's colour outside the air**: keep the white convention, or take
   the solar spectrum's colour at the three wavelengths.
5. **Spectral convention**: fit the channels as monochromatic 680/550/440 nm
   (recommended, the engine's own convention) or as bands.
6. **Rayleigh column**: derive from the standard atmosphere and pressure
   (recommended), accepting a ~10 % change to today's [memory, to confirm].
7. **Presets**: a handful of named conditions, or a place-and-month
   climatology table.
8. **Override order** between the scene document and the host's tuning.
9. **The viewer's closed form**: fit it to the model, or retire it if lot (b)
   finds it no longer drawn.
10. **Program and crate name**: `tuile-air-calibration` proposed.

---

## 12. The air's state through date, hour and place

The calibration separates three things.

1. **Model shape constants**: what is true of air everywhere: the
   molecules' cross-sections and King factor, the ozone cross-sections, the
   aerosols' phase law (Cornette-Shanks), the multiple-scattering scheme,
   the refraction law. These are validated by reproducing each measured day
   **given that day's air**, never by one compromise air fitted across days.
2. **Air state inputs**: what changes from hour to hour and place to place:
   aerosol optical depth at 550 nm and its type (Angstrom exponent,
   anisotropy, single-scattering albedo, scale height), the ozone column,
   the water-vapour column, and the surface pressure (the molecules' column).
3. **A default state**: a continuous function of day of year, local solar
   hour, latitude, longitude and altitude. It is periodic in the day of
   year (low-order harmonics) and smooth in place (bilinear on a coarse
   grid, or a formula). It never steps: no monthly table read by its index,
   no switch between presets.

### 12.1 Climatology candidates (nothing fetched; each needs the owner's word)

| Quantity | Product | Period, grid | Size of a climatology | Terms |
|---|---|---|---|---|
| AOD 550, Angstrom | MERRA-2 aerosol diagnostics (M2TMNXAER, monthly) | 1980-, 0.5 x 0.625 deg | 12 months x 2 fields, about 20 MB raw; as 3 harmonics on a 5 deg grid, about 100 KB | NASA open data; an Earthdata account to download |
| AOD 550, type | CAMS reanalysis EAC4 (monthly) | 2003-, 0.75 deg | similar to MERRA-2 | Copernicus licence (attribution); an ADS account |
| AOD, type at sites | AERONET Level 2.0 monthly averages, V3 inversions | 1993-, about 500 sites | a few MB of tables | free, acknowledgement asked; no account; used for validation, not as the field |
| Ozone column | a total-ozone climatology from OMI/TOMS (for example the zonal-monthly climatology of McPeters and Labow 2012) | 1978-, 1 deg or zonal | under 1 MB; zonal harmonics a few KB | NASA open data |
| Water vapour column | MERRA-2 TQV or ERA5 monthly means | 1979-/1940-, 0.5 deg / 0.25 deg | about 20 MB raw; harmonics about 100 KB | NASA open data with an account / Copernicus licence with an account |
| Surface pressure | the U.S. Standard Atmosphere 1976 at the ground's height | formula | none | public domain |

The preferred form is formula-like: for each quantity and each cell of a
5 deg grid, a mean and two annual harmonics (five numbers), fitted once by the
program and committed as numbers with their source and digest. Five
quantities on 36 x 72 cells come to about 260 KB of f32 in the engine.
Aerosols have a weak daily cycle in their column; their **scale height**
follows the mixing layer's depth, which follows the local solar hour (a
few hundred metres at night to one or two kilometres in the afternoon).
That is the one hourly term, written as a smooth function of the hour.

### 12.2 In the engine

- **What ships**: the harmonic coefficients (about 260 KB) and the evaluator,
  a few lines of f64 arithmetic in `tuile-atmosphere`. Nothing at run time
  reads a file.
- **How the state enters the scene**: the scene's clock and place already
  give the date, hour and place. The frame's medium is the default state at
  that instant and place, unless the scene states a value, which then wins
  value by value. There is no mode and no switch: a stated value and the
  default are the same kind of input.
- **What rebuilds**: the transmittance, multiple-scattering and irradiance
  tables depend on the medium (3 s on the CPU today, milliseconds as a GPU
  compute pass); the sky-view and aerial tables are already rebuilt every
  frame.
- **Continuous drift without steps**: two sets of medium tables are held.
  The frame's tables are an interpolation between the set built for the
  state at t0 and the set for t1, weighted by time. The set for t2 builds
  in the background while t0 to t1 is drawn. The interval is chosen so
  that the change of a stated observable (the horizon's transmittance, the
  zenith's colour) across it stays under a hundredth. At a fixed place and
  a normal flight speed this is minutes.
- **Graphics budget**: both table sets are GPU memory (about 2 x 0.5 MB) and
  register as scene items in the budget, as the Moon's surface does.

### 12.3 Validation under this design

- Shape constants: each measured day reproduced from that day's own air
  state (the day's AOD and type from the nearest AERONET site and
  instant, its ozone from the column climatology), scored on held-out
  captures and held-out days.
- Default state: its values at the scan sites and instants against the
  measured states; its error stated per quantity as a spread, not a single
  number.
- Engine: the interpolated tables against tables built for the
  intermediate state, within the observable tolerance above.

---

## 13. The verdict (21 Dec. 2026)

The criterion is fidelity to the measurements, held-out included; no
aesthetic adjustment sits on top. Every hypothesis was fitted by
`tuile-air-calibration hypotheses` (CMA-ES, seed 20261220, 2 threads) on
the sky scans of 2013 (two days, 27 May and 24 Sep., one site), shape only:
log radiance with each capture's and channel's mean taken out, directions
within the aureole cut of the sun left out. Code at
`feat/air-calibration-fit` 2bd4f390 (the fitted crates are byte-identical
to 809abdc4, where the binary was built).

### 13.1 The table, aureole 8°, 200 evaluations, held-out refits

| hyp | what is free | k | BIC | ΔBIC | fit rms | held captures | held day Sep / May |
|---|---|---|---|---|---|---|---|
| H7 | H6 + albedo, molecules, ozone (priors) | 9 | −20594 | 0 | 0.1166 | 0.1185 | 0.135 / 0.106 |
| H6 | H3 + scanner azimuth per day | 6 | −20465 | 129 | 0.1191 | 0.1204 | 0.133 / 0.113 |
| H5 | H3 + albedo shared | 5 | −20052 | 542 | 0.1246 | 0.1273 | 0.155 / 0.114 |
| H5d | H3 + albedo per day | 6 | −19977 | 617 | 0.1254 | 0.1280 | 0.156 / 0.113 |
| H3 | depth and anisotropy per day | 4 | −19760 | 833 | 0.1285 | 0.1313 | 0.155 / 0.118 |
| H2 | depth per day, anisotropy shared | 3 | −19744 | 850 | 0.1288 | 0.1317 | 0.156 / 0.122 |
| H1 | one air | 2 | −19081 | 1512 | 0.1382 | 0.1397 | 0.193 / 0.170 |

Rms in natural log of radiance (0.12 ≈ 12 %). Every fit stopped at the
evaluation cap. Two did not converge: H7 (its objective still falling,
its Hessian not positive definite: no σ) and H5d (a superset of H5 that
fits worse). The two leaders were run again to 800 evaluations, without
held-out:

| hyp | BIC (800) | fit rms | values (May / Sep) |
|---|---|---|---|
| H7 | −21035 | 0.1116 | depth 0.0851 ± 0.0020 / 0.0431 ± 0.0017; g 0.566 ± 0.004 / 0.539 ± 0.008; azimuth +3.19° / −8.34°; albedo 0.152 ± 0.009; Rayleigh × 0.906 ± 0.013 (prior 0.9–1.1); ozone × 1.46 ± 0.10 (prior 0.5–1.5) |
| H6 | −20564 | 0.1180 | depth 0.1118 ± 0.0016 / 0.0574 ± 0.0019; g 0.590 ± 0.003 / 0.558 ± 0.007; azimuth +3.26° ± 0.13 / −8.37° ± 0.14 |

H6's objective moved by 0.8 over its last forty generations: converged.
H7's was still falling by 84.

### 13.2 The aureole sweep (200 evaluations, no held-out)

| cut | H1 depth | H1 g | H3 depth May / Sep | H3 g May / Sep |
|---|---|---|---|---|
| 5° | 0.0949 | 0.606 | 0.1114 / 0.0611 | 0.619 / 0.558 |
| 8° | 0.0972 | 0.583 | 0.1129 / 0.0563 | 0.593 / 0.562 |
| 12° | 0.0998 | 0.554 | 0.1096 / 0.0505 | 0.580 / 0.536 |
| 20° | 0.0997 | 0.535 | 0.1157 / 0.0614 | 0.546 / 0.501 |

The depth holds to ±5 % whatever the cut. The anisotropy falls by 0.07 as
the cut widens, twenty times its σ: a single Henyey–Greenstein lobe cannot
fit the aureole and the rest of the sky together. The residual maps say the
same (H6 at 8°): measured over model +0.26 to +0.36 between 8° and 10° from
the sun, +0.05 to +0.12 past 140°, −0.1 near 95°.

### 13.3 What the data supports

- **The aerosols differ from day to day** (H1 → H2: 663 of BIC): depth
  0.112 on 27 May, 0.057 on 24 Sep. in the green. There is no single
  clear-day air in these data; the default can only be a placeholder for
  the air's state by date, hour and place (§12).
- **The anisotropy is between 0.54 and 0.61**, never near the former 0.8,
  but its value depends on the cut by more than its σ: identified as a
  range, not a number, by this phase function. A two-lobe phase function
  (or a measured one) is owed before it is pinned.
- **The scanner's azimuth is off** by +3.3° (May) and −8.4° (Sep.)
  (H3 → H6: ~800 of BIC). A fact about the captures' geometry, not the air;
  fitting it moves the aerosols' values by up to 0.006 in depth.
- **Molecules and ozone stay as derived.** Freeing them (H7) improves the
  fit, but they run to the edges of their derivations' priors (Rayleigh
  × 0.906 against a 0.9 floor, ozone × 1.46 against a 1.5 ceiling). A
  measured column does not move 9 % and 46 %: this is the model absorbing
  what it lacks (the scanner's channel responses are not modelled; the
  three channels are monochromatic at 680/550/440 nm). Not adopted.
- **The ground's albedo is not identified**: 0.12 shared (H5), 0.19 and
  0.26 per day (H5d, not converged), 0.15 in H7. It stays at 0.3, today's.

### 13.4 What went into the defaults

| value | before | after | from |
|---|---|---|---|
| aerosol depth, green | 0.0937 (turbidity 1.965) | 0.0846 (turbidity 1.871) | H6 at 8°, 800 evaluations: the two days' mean |
| aerosol anisotropy | 0.5875 | 0.5739 | H6 at 8°, 800 evaluations: the two days' mean; systematic ±0.035 from the cut |
| molecules, ozone | derived | derived | unchanged (§13.3) |
| ground albedo | 0.3 | 0.3 | not identified |

Tests restated with these values and their sources: `air_defaults` (the
default medium, the viewer's copy, the Moon's fitted phase law),
`hillaire::the_molecules_straight_up_are_a_tenth_deep_in_the_green`
(τ = 0.0971, Bodhaine 1999 over the standard atmosphere),
`params::an_aerosol_depth_is_turbidity_in_other_units`, and the slow
`meter_laws::the_glow_about_a_low_sun_takes_most_of_a_stop…` (−0.68 EV
under the calibrated air, −0.82 under the former).

### 13.5 Still red, and why

- `air_defaults::the_reference_atmosphere_is_todays_and_the_baked_tables_are_its`:
  the baked tables (`LutAtmosphere::today`) are the default medium's,
  rebaked with it, while the file says the renderer's units are defined
  by a frozen reference that does not move with the default. Since the
  calibration they differ. Either the units follow the default medium
  (the test and the file's comment change), or a reference table is baked
  apart and `frame_light::reference_physical` reads it. A decision for
  the owner; nothing restated.
- `horizon::the_air_softens_the_horizon_from_a_height`: under the
  calibrated air the transition from 10 km is 42.5′ (87′ before) and
  from 2 m it is 83.5′ — wider from the ground than from a height, the
  opposite of what the test states. Not restated: diagnosed first.
- GPU, slow: `aerial_table::the_ground_through_the_table_is_the_ground_through_the_march`
  and `stars_seen::the_sun_the_moon_and_the_planet_hide_the_stars_behind_them`
  fail already on #661's head before this change (2bd4f390, the derived
  air); not caused by the aerosols' values. Owed: diagnosed next.

### 13.6 Physics and choice

Physics, fitted or derived: the medium above. Choice, never fitted
(§4.4): exposure, contrast, saturation, highlight knee, white adaptation,
night depth, exposure follows, the calibration lights' scale, metering
reflectance 0.18 and EV100 15, the veil law's bound (none) and release,
the glare, the disc scales, the local tone (off). The display mapping is
a choice today; the eye's model (owed, after this) would make it physics.

## Sources

Code: `crates/tuile-atmosphere` (`params.rs`, `tuning.rs`, `hillaire.rs`,
`look.rs`, `illumination.rs`, `moon.rs`, `moon_light.rs`, `moon_surface.rs`,
`aerial.rs`, `sky.rs`, `baked.rs`, `examples/bake_today_tables.rs`),
`crates/tuile-film/src/look.rs`, `crates/tuile-radiometry`,
`crates/tuile-wgpu/src/scene_light.rs`, `docs/19-sky-atmosphere.md`, on
`origin/main`; `disc.rs`, `limb.rs`, `refraction.rs`, `examples/sky_at.rs`
on `feat/air-calibration` … `feat/apparent-sun-lighting`;
`docs/explorations/scene-language-design.md` on `docs/scene-language-design`.

References:

- Hillaire, *A Scalable and Production Ready Sky and Atmosphere Rendering Technique*, EGSR 2020.
- Bruneton, *Precomputed Atmospheric Scattering: a New Implementation*, 2017.
- U.S. Standard Atmosphere, 1976 — https://ntrs.nasa.gov/citations/19770009539
- Bodhaine, Wood, Dutton & Slusser, *On Rayleigh optical depth calculations*, J. Atmos. Oceanic Technol. 16 (1999).
- Bucholtz, *Rayleigh-scattering calculations for the terrestrial atmosphere*, Appl. Opt. 34 (1995).
- Gorshelev et al. and Serdyuchenko et al., *High spectral resolution ozone absorption cross-sections*, AMT 7 (2014) — data https://zenodo.org/record/5793206
- Hess, Koepke & Schult, *Optical Properties of Aerosols and Clouds: The Software Package OPAC*, BAMS 79 (1998); Koepke, Gasteiger & Hess, ACP 15 (2015) — https://zenodo.org/records/7275005
- AERONET data usage — https://aeronet.gsfc.nasa.gov/new_web/data_usage.html ; Sinyuk et al., AMT 13 (2020) for V3 inversions; Dubovik et al., J. Atmos. Sci. 59 (2002).
- Coddington et al., *The TSIS-1 Hybrid Solar Reference Spectrum*, GRL 48 (2021), doi:10.1029/2020GL091709 — https://calvalportal.ceos.org/tsis-1-hsrs
- ASTM G173-03 reference spectra — https://www.nlr.gov/grid/solar-resource/spectra-am1.5.html
- Kider et al., *A Framework for the Experimental Comparison of Solar and Skydome Illumination*, ACM TOG 33 (2014) — https://github.com/spectralskylight/sky-measurements-2014
- Wilkie et al., *A fitted radiance and attenuation model for realistic atmospheres*, ACM TOG 40 (2021) — https://cgg.mff.cuni.cz/publications/skymodel-2021/ , https://github.com/PetrVevoda/pragueskymodel
- Hosek & Wilkie, *An Analytic Model for Full Spectral Sky-Dome Radiance*, ACM TOG 31 (2012) — https://cgg.mff.cuni.cz/projects/SkylightModelling/
- Mayer & Kylling, ACP 5 (2005); Emde et al., GMD 9 (2016) — https://www.libradtran.org/doku.php
- BSRN conditions of data release — https://bsrn.awi.de/data/conditions-of-data-release/ ; Driemel et al., ESSD 10 (2018).
- Kieffer & Stone, *The spectral irradiance of the Moon*, AJ 129 (2005), doi:10.1086/430185.
- Hestroffer & Magnan, A&A 333 (1998); Akimov (1975, 1988); Allen's *Astrophysical Quantities*.
- `levenberg-marquardt` — https://crates.io/crates/levenberg-marquardt ; `argmin` — https://crates.io/crates/argmin
