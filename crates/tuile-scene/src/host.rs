// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! What a host of the engine takes of a scene, whatever it makes of it — a
//! window, a page or a film: the sky the engine draws, its air and its look
//! ([`air`]), and the sentence that refuses the rest at its node
//! ([`Refusal`]). Nothing a scene says is dropped in silence.

use tuile_atmosphere::{AirTuning, AtmosphereParams, LookTuning};

use crate::compile::{
    Composition, ResolvedAtmosphere, ResolvedExposure, ResolvedScene, ResolvedSun,
};
use crate::document::{Document, Encode};
use crate::sky::{Ephemeris, Switch};
use crate::Expr;

/// A scene a host does not take, and why: the node, as a JSON Pointer into
/// the document (empty for the whole of it), and the sentence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    pub path: String,
    pub why: String,
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.path.is_empty() {
            write!(f, "the scene: {}", self.why)
        } else {
            write!(f, "the scene's {}: {}", self.path, self.why)
        }
    }
}

impl std::error::Error for Refusal {}

/// The refusal of the node at `path`.
pub fn refuse<T>(path: impl Into<String>, why: impl Into<String>) -> Result<T, Refusal> {
    Err(Refusal {
        path: path.into(),
        why: why.into(),
    })
}

/// The air and the look a scene asks of the engine.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Air {
    /// The medium of the air; `None` when the document states no
    /// atmosphere, which leaves the host's own.
    pub params: Option<AtmosphereParams>,
    /// The look's values the document states; the rest unset.
    pub look: LookTuning,
    /// Which of the look's values the document states: an exposure stated
    /// `auto` is the engine's own, whatever the host was tuned with.
    pub stated: LookStated,
    /// The look's compensation, stops over what the camera meters, when it
    /// changes as the shot goes: a host follows it on the shown clock at
    /// every frame, or refuses it. Both hosts follow it.
    pub compensation_ev: Option<Expr<f64>>,
    /// What else the scene states that changes as the shot goes: a host
    /// reads it at every frame, or refuses it ([`Air::steady_only`]).
    pub over_time: OverTime,
    /// Whether the document states an atmosphere or a look: the ground is
    /// then drawn lit, the air over it, as the scene asks.
    pub lit: bool,
}

/// What a scene states that does not hold still: the air and the grade at
/// every instant of the shot, for a host that follows them frame by frame.
/// Each is `None` when the scene states one value, which [`Air::params`]
/// and [`Air::look`] already carry.
///
/// Two clocks, as the language has: the air's expressions are read in
/// **scene** seconds after `time.at`, the grade's in **shown** seconds of
/// picture. The compensation is not here: every host follows it, and it is
/// [`Air::compensation_ev`].
#[derive(Debug, Clone, PartialEq, Default)]
pub struct OverTime {
    /// The aerosols' amount, the engine's unit for how clear the air is
    /// (`atmosphere.clarity` and the preset behind it), on the scene's
    /// clock.
    pub turbidity: Option<Expr<f64>>,
    /// Stops the picture is opened by (`look.exposure_ev`), on the shown
    /// clock. An exposure stated `auto` is the engine's and never here.
    pub exposure_ev: Option<Expr<f64>>,
    /// The picture's contrast, on the shown clock.
    pub contrast: Option<Expr<f64>>,
    /// The picture's saturation, on the shown clock.
    pub saturation: Option<Expr<f64>>,
}

impl OverTime {
    /// Whether the scene holds still: nothing of the air or the grade
    /// changes as the shot goes.
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// The first value that changes, and the node it is written at.
    fn first(&self) -> Option<&'static str> {
        [
            (self.turbidity.is_some(), "/atmosphere"),
            (self.exposure_ev.is_some(), "/look/exposure_ev"),
            (self.contrast.is_some(), "/look/contrast"),
            (self.saturation.is_some(), "/look/saturation"),
        ]
        .into_iter()
        .find_map(|(changes, at)| changes.then_some(at))
    }
}

impl Air {
    /// Refuses an air or a grade that changes as the shot goes, for a host
    /// that draws one of each throughout: the refusal is the host's, said
    /// at the node that changes rather than dropped. A host that follows
    /// them frame by frame calls this not at all.
    pub fn steady_only(&self) -> Result<(), Refusal> {
        match self.over_time.first() {
            Some(at @ "/atmosphere") => refuse(
                at,
                "an atmosphere that changes with time: this host draws the air of the scene's first instant",
            ),
            Some(at) => refuse(
                at,
                "a look that changes with time: this host grades with the scene's first values",
            ),
            None => Ok(()),
        }
    }
}

/// Which of the look's values a document states.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LookStated {
    pub exposure_ev: bool,
    pub compensation_ev: bool,
    pub contrast: bool,
    pub saturation: bool,
    pub photo_shade: bool,
}

impl Air {
    /// The host's air, tuned as the scene says: its medium in place of the
    /// host's, and each value of the look it states. What the scene leaves
    /// out stays as the host was tuned.
    pub fn tune(&self, air: &mut AirTuning) {
        if let Some(params) = self.params {
            air.params = params;
        }
        if self.stated.exposure_ev {
            air.look.exposure_ev = self.look.exposure_ev;
        }
        if self.stated.compensation_ev {
            air.look.compensation_ev = self.look.compensation_ev;
        }
        if self.stated.photo_shade {
            air.look.photo_shade = self.look.photo_shade;
        }
        if self.stated.contrast {
            air.look.contrast = self.look.contrast;
        }
        if self.stated.saturation {
            air.look.saturation = self.look.saturation;
        }
    }
}

/// A Sun the scene sets by hand, as a host places it: one direction, for
/// the whole of what is drawn. The angles are the document's, in degrees.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PlacedSun {
    /// Degrees clockwise from true north.
    pub azimuth_deg: f64,
    /// Degrees above the true horizon.
    pub elevation_deg: f64,
}

/// The sky a host draws of a scene: the Moon and the stars where the date
/// puts them, and the Sun either from the date or [`Sky::sun`], set by the
/// scene and placed by the host.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Sky {
    /// The Sun the scene sets by hand; `None`: the date's.
    pub sun: Option<PlacedSun>,
}

impl Sky {
    /// Refuses a Sun set by hand, for a host that places only the date's:
    /// the refusal is the host's, said at the scene's node rather than
    /// dropped. A host that places one calls this not at all.
    pub fn no_placed_sun(&self) -> Result<(), Refusal> {
        if self.sun.is_some() {
            return refuse(
                "/sky/sun",
                "a Sun set by hand: this host places the Sun from the date",
            );
        }
        Ok(())
    }
}

/// The sky the engine draws: the Moon and the stars where the date puts
/// them, and the Sun where the date puts it or where the scene sets it
/// ([`Sky::sun`]) — nothing else.
///
/// A Sun set by hand is one direction for the whole of what is drawn: one
/// whose angles change with time is refused at the angle that changes, and
/// a host that cannot place a stated Sun refuses it itself
/// ([`Sky::no_placed_sun`]).
pub fn sky(scene: &ResolvedScene) -> Result<Sky, Refusal> {
    let sky = &scene.sky;
    if sky.backdrop.is_some() {
        return refuse(
            "/sky/backdrop",
            "a backdrop: the engine runs no module and draws its own stars",
        );
    }
    if !sky.bodies.is_empty() {
        return refuse(
            "/sky/bodies",
            "a body of the author's: the engine draws only the Sun and the Moon",
        );
    }
    let sun = match &sky.sun {
        ResolvedSun::Real => None,
        ResolvedSun::Off => {
            return refuse(
                "/sky/sun",
                "the Sun switched off: the engine places the Sun from the date, or where the scene sets it",
            )
        }
        ResolvedSun::Fixed(direction) => Some(placed(direction)?),
    };
    // A Sun set by hand makes an undated sky: nothing says where the Moon
    // stands or which stars are up, and the engine draws neither. The
    // language switches the Moon off with such a Sun already (section 7);
    // the stars are said off beside it, since the engine cannot give stars
    // without a date and would otherwise drop them in silence.
    if sun.is_some() {
        if sky.moon != Ephemeris::Off {
            return refuse(
                "/sky/moon",
                "a Moon over a Sun set by hand: the engine draws the Moon from the date, and this sky has none",
            );
        }
        if sky.stars != Switch::Off {
            return refuse(
                "/sky/stars",
                "stars over a Sun set by hand: the engine turns the stars by the date, and this sky has none — say `stars: off`",
            );
        }
        return Ok(Sky { sun });
    }
    if sky.moon == Ephemeris::Off {
        return refuse(
            "/sky/moon",
            "the Moon switched off: the engine draws the Moon from the date",
        );
    }
    if sky.stars == Switch::Off {
        return refuse(
            "/sky/stars",
            "the stars switched off: the engine always draws them",
        );
    }
    Ok(Sky { sun })
}

/// One Sun, from a direction set by hand: each angle read once, at the
/// scene's first instant. One that moves is refused at the angle that
/// moves — a host places one Sun for the whole of what it draws, and a
/// moving one would be dropped in silence.
fn placed(direction: &crate::sky::Direction) -> Result<PlacedSun, Refusal> {
    fn steady<V: crate::expr::ExprValue>(expr: &Expr<V>, key: &str) -> Result<V, Refusal> {
        if expr.depends_on_time() {
            return refuse(
                format!("/sky/sun/{key}"),
                "a Sun that moves by hand: one Sun is placed for the whole of what is drawn",
            );
        }
        Ok(expr.at(0.0))
    }
    Ok(PlacedSun {
        azimuth_deg: steady(&direction.azimuth_deg, "azimuth_deg")?.0,
        elevation_deg: steady(&direction.elevation_deg, "elevation_deg")?,
    })
}

/// What a host is to make of the scene: the picture's size, its rate, how
/// it is sampled, how it is encoded. Every value is what the scene states
/// or `None` — a host's own stands under each `None`, and `Picture` with
/// nothing in it is a scene that says nothing of its picture.
///
/// The counts are whole here, rounded from the doubles every number of the
/// language is written as; `width_px: 1280.4` is 1280 pixels.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Picture {
    pub width_px: Option<u32>,
    pub height_px: Option<u32>,
    /// Pictures a second, as stated: a rate is not counted and is not
    /// rounded.
    pub fps: Option<f64>,
    /// Samples a pixel, on a side.
    pub samples: Option<u32>,
    /// The selection's largest screen-space error, in pixels.
    pub error_px: Option<f64>,
    /// The encoder's name, as the host knows it.
    pub codec: Option<String>,
    pub mbps: Option<f64>,
}

impl Picture {
    /// Refuses what a host drawing into a window of its own, at the
    /// display's rate, and keeping no pictures cannot set: its size, its
    /// rate and its encoding. The samples and the error it does set, and
    /// takes.
    pub fn drawn_into_a_window(&self) -> Result<(), Refusal> {
        for (stated, at, why) in [
            (
                self.width_px.is_some(),
                "/picture/width_px",
                "a width: this host draws into a window of its own",
            ),
            (
                self.height_px.is_some(),
                "/picture/height_px",
                "a height: this host draws into a window of its own",
            ),
            (
                self.fps.is_some(),
                "/picture/fps",
                "a rate: this host draws at the display's rate",
            ),
            (
                self.codec.is_some() || self.mbps.is_some(),
                "/picture/encode",
                "an encoding: this host shows its pictures and keeps none",
            ),
        ] {
            if stated {
                return refuse(at, why);
            }
        }
        Ok(())
    }
}

/// What the scene says is to be made of it. Nothing is refused here: a
/// picture states only what it states, and each host says what of it it
/// cannot set ([`Picture::drawn_into_a_window`] for what no window sets; a
/// host that draws into one and takes no samples or error either refuses
/// those itself).
pub fn picture(document: &Document) -> Result<Picture, Refusal> {
    let Some(stated) = &document.picture else {
        return Ok(Picture::default());
    };
    // A count written as a double is the count it rounds to: the language
    // has one number, and a picture is whole pixels and whole samples.
    let count = |value: Option<f64>| value.map(|value| value.round().max(1.0) as u32);
    let Encode { codec, mbps } = stated.encode.clone().unwrap_or_default();
    Ok(Picture {
        width_px: count(stated.width_px),
        height_px: count(stated.height_px),
        fps: stated.fps,
        samples: count(stated.samples),
        error_px: stated.error_px,
        codec,
        mbps,
    })
}

/// The air and the look at the scene's first instant, what of them changes/// The air and the look at the scene's first instant, what of them changes
/// as the shot goes ([`Air::over_time`]), and everything the engine does
/// not take, refused by its node.
///
/// A host that follows the air and the grade frame by frame reads
/// `over_time`; one that draws a single air and a single grade refuses
/// what changes itself ([`Air::steady_only`]).
pub fn air(document: &Document, scene: &ResolvedScene) -> Result<Air, Refusal> {
    let over_time = over_time(document, scene)?;
    let engine = crate::engine::air_at(scene, 0.0, 0.0);
    if let Some(first) = engine.not_taken.first() {
        return refuse(first.path.pointer(), first.why);
    }
    let (look, stated) = look(document, scene, &engine.look)?;
    Ok(Air {
        params: document.atmosphere.as_ref().and(engine.params),
        look,
        stated,
        compensation_ev: document
            .look
            .as_ref()
            .and_then(|look| look.compensation_ev.clone())
            .filter(|stops| stops.depends_on_time()),
        over_time,
        lit: document.atmosphere.is_some() || document.look.is_some(),
    })
}

/// What the scene states that changes as the shot goes. The engine follows
/// the aerosols and the grade; a medium whose thickness or ground albedo
/// changes it cannot follow, and that is refused where it is written.
fn over_time(document: &Document, scene: &ResolvedScene) -> Result<OverTime, Refusal> {
    let mut over = OverTime::default();
    // Only what the document states: a default is a constant, and the
    // host's own air is not the scene's to move.
    if document.look.is_some() {
        let look = &scene.look;
        let moving = |expr: &Expr<f64>| expr.depends_on_time().then(|| expr.clone());
        if let ResolvedExposure::Stops(stops) = &look.exposure {
            over.exposure_ev = moving(stops);
        }
        over.contrast = moving(&look.contrast);
        over.saturation = moving(&look.saturation);
    }
    let ResolvedAtmosphere::Air(air) = &scene.atmosphere else {
        return refuse(
            "/atmosphere",
            "a scene without air: the engine draws the air whenever it lights the ground",
        );
    };
    let Composition::Shipped(medium) = &air.composition else {
        return Ok(over);
    };
    if document.atmosphere.is_some() {
        if air.thickness_m.depends_on_time() || air.ground_albedo.depends_on_time() {
            return refuse(
                "/atmosphere",
                "an air whose thickness or ground changes with time: the engine follows the aerosols alone",
            );
        }
        if medium.aerosol_turbidity.depends_on_time() {
            over.turbidity = Some(medium.aerosol_turbidity.clone());
        }
    }
    Ok(over)
}

fn look(
    document: &Document,
    scene: &ResolvedScene,
    engine: &LookTuning,
) -> Result<(LookTuning, LookStated), Refusal> {
    let mut look = LookTuning::default();
    let mut said = LookStated::default();
    let Some(stated) = &document.look else {
        return Ok((look, said));
    };
    if scene.look.white_balance != [1.0; 3] {
        return refuse(
            "/look/white_balance",
            "a white balance other than daylight: the look has none to set",
        );
    }
    // Each value the document states, read at the first picture. One that
    // changes as the shot goes is carried besides, in [`Air::over_time`],
    // and this is where it starts.
    if stated.exposure_ev.is_some() {
        look.exposure_ev = engine.exposure_ev;
        said.exposure_ev = true;
    }
    if stated.compensation_ev.is_some() {
        look.compensation_ev = engine.compensation_ev;
        said.compensation_ev = true;
    }
    if stated.photo_shade.is_some() {
        look.photo_shade = engine.photo_shade;
        said.photo_shade = true;
    }
    if stated.contrast.is_some() {
        look.contrast = engine.contrast;
        said.contrast = true;
    }
    if stated.saturation.is_some() {
        look.saturation = engine.saturation;
        said.saturation = true;
    }
    Ok((look, said))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::document::Document;

    fn scene(text: &str) -> (Document, ResolvedScene) {
        let document = crate::from_json(text).expect("a scene");
        let scene = document.compile();
        (document, scene)
    }

    /// A Sun the scene sets by hand is no longer refused: it is handed to
    /// the host, which places it.
    #[test]
    fn a_sun_set_by_hand_is_given_to_the_host() {
        let (_, compiled) = scene(
            r#"{"scene":0,"sky":{"sun":{"azimuth_deg":145,"elevation_deg":22.5},"stars":"off"}}"#,
        );
        let sky = sky(&compiled).expect("a sky the engine draws");
        let placed = sky.sun.expect("a Sun placed by the scene");
        assert_eq!(placed.azimuth_deg, 145.0);
        assert_eq!(placed.elevation_deg, 22.5);
    }

    /// The date's Sun places nothing: the host follows the ephemeris.
    #[test]
    fn the_dates_sun_places_nothing() {
        let (_, compiled) = scene(r#"{"scene":0,"sky":{"sun":"real"}}"#);
        assert_eq!(sky(&compiled).expect("a sky").sun, None);
    }

    /// One Sun is placed for a whole shot: one that moves by hand is
    /// refused where it is written.
    #[test]
    fn a_sun_that_moves_by_hand_is_refused() {
        let (_, compiled) = scene(
            r#"{"scene":0,"sky":{"sun":{"azimuth_deg":{"keys":[[0,120],[10,150]]},"elevation_deg":20},"stars":"off"}}"#,
        );
        let refusal = sky(&compiled).expect_err("a Sun that moves");
        assert_eq!(refusal.path, "/sky/sun/azimuth_deg");
    }

    /// A host that places only the date's Sun refuses one set by hand
    /// itself, and says so at its node.
    #[test]
    fn a_host_that_places_no_sun_of_its_own_refuses_one() {
        let (_, compiled) = scene(
            r#"{"scene":0,"sky":{"sun":{"azimuth_deg":145,"elevation_deg":22.5},"stars":"off"}}"#,
        );
        let sky = sky(&compiled).expect("a sky");
        let refusal = sky
            .no_placed_sun()
            .expect_err("a Sun this host cannot place");
        assert_eq!(refusal.path, "/sky/sun");
        // The date's Sun is no trouble for such a host.
        let (_, real) = scene(r#"{"scene":0,"sky":{"sun":"real"}}"#);
        assert!(sky_of(&real).no_placed_sun().is_ok());
    }

    fn sky_of(scene: &ResolvedScene) -> Sky {
        sky(scene).expect("a sky the engine draws")
    }

    /// An undated sky has no Moon and no stars: asking for either over a
    /// Sun set by hand is refused where it is asked.
    #[test]
    fn a_moon_or_stars_over_a_placed_sun_are_refused() {
        let placed = r#""sun":{"azimuth_deg":145,"elevation_deg":22.5}"#;
        for (body, node) in [
            (r#""moon":"real","stars":"off""#, "/sky/moon"),
            (r#""stars":"on""#, "/sky/stars"),
        ] {
            let (_, compiled) = scene(&format!(r#"{{"scene":0,"sky":{{{placed},{body}}}}}"#));
            assert_eq!(
                sky(&compiled).expect_err("an undated sky").path,
                node,
                "{body}"
            );
        }
    }

    /// An air and a look that change as the shot goes are carried to the
    /// host, which follows them frame by frame, rather than refused.
    #[test]
    fn an_air_and_a_look_that_change_are_given_to_the_host() {
        let (document, compiled) = scene(
            r#"{"scene":0,
                "atmosphere":{"use":"clear","clarity":{"keys":[[0,0.7],[10,0.9]]}},
                "look":{"exposure_ev":{"keys":[[0,0],[10,1.5]]},
                        "compensation_ev":{"keys":[[0,0],[10,0.5]]},
                        "contrast":{"keys":[[0,1],[10,1.2]]},
                        "saturation":{"keys":[[0,1],[10,0.8]]}}}"#,
        );
        let drawn = air(&document, &compiled).expect("an air the engine draws");
        let over = &drawn.over_time;
        assert!(
            over.turbidity.is_some(),
            "the aerosols follow the scene's clock"
        );
        assert!(over.exposure_ev.is_some());
        assert!(over.contrast.is_some());
        // Every host follows the compensation: it is its own field.
        assert!(drawn.compensation_ev.is_some());
        assert!(over.saturation.is_some());
        // The turbidity is read on the scene's clock, the grade on the
        // shown one; both at the instants the scene states.
        let turbidity = over.turbidity.as_ref().expect("the aerosols");
        assert!(turbidity.at(0.0) != turbidity.at(10.0));
    }

    /// A host that draws one air and one grade for a whole shot refuses
    /// what changes itself, at the node that changes.
    #[test]
    fn a_host_that_follows_nothing_refuses_what_changes() {
        let (document, compiled) = scene(
            r#"{"scene":0,"atmosphere":{"use":"clear","clarity":{"keys":[[0,0.7],[10,0.9]]}}}"#,
        );
        let lifting = air(&document, &compiled).expect("an air");
        assert_eq!(
            lifting.steady_only().expect_err("an air that changes").path,
            "/atmosphere"
        );

        let (document, compiled) =
            scene(r#"{"scene":0,"look":{"contrast":{"keys":[[0,1],[10,1.2]]}}}"#);
        let hardening = air(&document, &compiled).expect("an air");
        assert_eq!(
            hardening
                .steady_only()
                .expect_err("a grade that changes")
                .path,
            "/look/contrast"
        );

        // One that states a steady air and grade passes.
        let (document, compiled) = scene(r#"{"scene":0,"look":{"contrast":1.1}}"#);
        assert!(air(&document, &compiled)
            .expect("an air")
            .steady_only()
            .is_ok());
    }

    /// What the engine has no input for, frame by frame or at all, is
    /// still refused where it is written.
    #[test]
    fn what_no_host_follows_is_still_refused() {
        // A white balance other than daylight: the look has none to set.
        let (document, compiled) = scene(r#"{"scene":0,"look":{"white_balance":[1,0.95,0.9]}}"#);
        assert_eq!(
            air(&document, &compiled)
                .expect_err("no white balance")
                .path,
            "/look/white_balance"
        );
    }

    /// `picture` says what is to be made of the scene; a host takes what
    /// it can set and says what it cannot.
    #[test]
    fn a_picture_the_scene_states_is_given_to_the_host() {
        let (document, _) = scene(
            r#"{"scene":0,"picture":{"width_px":1280,"height_px":720,"fps":24,
                "samples":2,"error_px":3,"encode":{"codec":"h264","mbps":12}}}"#,
        );
        let made = picture(&document).expect("a picture the engine makes");
        assert_eq!((made.width_px, made.height_px), (Some(1280), Some(720)));
        assert_eq!((made.fps, made.samples), (Some(24.0), Some(2)));
        assert_eq!(made.error_px, Some(3.0));
        assert_eq!(made.codec.as_deref(), Some("h264"));
        assert_eq!(made.mbps, Some(12.0));

        // A scene that states no picture states none of it: a host's own
        // values stand, and nothing is refused.
        let (plain, _) = scene(r#"{"scene":0}"#);
        let none = picture(&plain).expect("no picture stated");
        assert_eq!(none, Picture::default());
        assert!(none.drawn_into_a_window().is_ok());
    }

    /// A host that draws into a window at the display's rate and encodes
    /// nothing says so, at each node it cannot set.
    #[test]
    fn a_host_that_draws_into_a_window_refuses_what_it_cannot_set() {
        for (body, node) in [
            (r#""width_px":1280"#, "/picture/width_px"),
            (r#""height_px":720"#, "/picture/height_px"),
            (r#""fps":24"#, "/picture/fps"),
            (r#""encode":{"codec":"h264"}"#, "/picture/encode"),
        ] {
            let (document, _) = scene(&format!(r#"{{"scene":0,"picture":{{{body}}}}}"#));
            let made = picture(&document).expect("a picture");
            assert_eq!(
                made.drawn_into_a_window()
                    .expect_err("a window sets none of it")
                    .path,
                node,
                "{body}"
            );
        }
        // What such a host does set, it takes.
        let (document, _) = scene(r#"{"scene":0,"picture":{"samples":4,"error_px":2}}"#);
        let made = picture(&document).expect("a picture");
        assert!(made.drawn_into_a_window().is_ok());
        assert_eq!((made.samples, made.error_px), (Some(4), Some(2.0)));
    }

    /// The Sun switched off is still refused: the engine places the Sun.
    #[test]
    fn the_sun_switched_off_is_still_refused() {
        let (_, compiled) = scene(r#"{"scene":0,"sky":{"sun":"off"}}"#);
        assert_eq!(sky(&compiled).expect_err("no Sun").path, "/sky/sun");
    }
}
