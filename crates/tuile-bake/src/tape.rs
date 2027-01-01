// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! A tape's frames baked into a pack: the bake a program asks for, as a
//! function.
//!
//! Everything a pack depends on is in [`TapeBake`], and [`TapeBake::scene`]
//! names it before anything is fetched: two bakes that would not give the
//! same pack do not have the same name, and a pack found under a name was
//! baked with what the name says.

use std::path::{Path, PathBuf};

use crate::bake::{
    bake_frames, bake_settings, digest_of_scene, BakeFrames, BakeOutcome, PackContent,
    PackedMirror, Poses, SceneName,
};
use crate::{exact_traversal, source_namespace, tiles::Tiles, Finish, GlobeConfig, Session};

/// The bake of a tape: its cameras, and every setting a pack is the bake of.
#[derive(Debug, Clone)]
pub struct TapeBake {
    /// The source's token. Not read for the open sources
    /// ([`crate::open`]).
    pub token: String,
    /// Where source tiles are kept between two bakes.
    pub cache_dir: Option<PathBuf>,
    /// The tape's cameras: frame `n` is `poses[n - 1]`.
    pub poses: Vec<tuile_tape::Frame>,
    /// The picture's size, in pixels.
    pub viewport: (f64, f64),
    /// The selection's largest screen-space error. `None`: the default.
    pub sse: Option<f64>,
    /// The terrain's asset. `None`: the default.
    pub terrain: Option<i64>,
    /// The imagery's asset: `None` the default, negative none at all.
    pub imagery: Option<i64>,
    /// What the pack carries of its tiles.
    pub content: tuile_pack::Content,
    /// Where the ground comes from ([`crate::open::Ground`]): ion's assets
    /// above, or an open source that needs no token.
    pub ground: crate::open::Ground,
    /// Towns lit at night: NASA's Black Marble, written into the tile store
    /// as its layer over the film's footprint, and named by the pack
    /// ([`crate::open::BlackMarble`]).
    pub night_lights: Option<crate::open::NightLightsSource>,
    /// What the night lights may cost: the finest level the film's cameras
    /// resolve that fits it is the one written ([`crate::open::night_plan`]).
    pub night: crate::open::NightSpec,
    /// The base imagery's substitute, its tiles fetched by the bake and
    /// kept in the tile store as a layer of their own, named by the packs
    /// ([`crate::substitute`]). `None`: no substitute, and the scene and
    /// its packs are the ones they always were.
    pub substitute: Option<crate::substitute::Substitute>,
    /// The host's own sources, asked for the terrain and the imagery by
    /// asset number in place of `ground`'s: a relief made here, an archive.
    /// A pack is named by those numbers, which are the host's to keep apart
    /// from any other source's. `None`: `ground`'s.
    pub sources: Option<crate::SourcesHandle>,
    /// The catalogue a scene names its sources in, when any of them is one
    /// the bake reads itself: a relief surveyed from the air, an imagery
    /// over part of the world ([`tuile_catalogue_sources`]). Its entries are
    /// asked for by the numbers their ids give, and every other number
    /// goes to the sources under it. `None`: the bake is the one it always
    /// was.
    pub catalogue: Option<tuile_catalogue::Catalogue>,
    /// Reliefs surveyed from the air, laid over the terrain in order, by
    /// the numbers their catalogue ids give: the finer ground where each
    /// reaches, the terrain's where it stops. Empty where the scene asks
    /// for none, which is how a scene comes — none is ever laid unasked.
    pub surveys: Vec<i64>,
    /// A relief and an imagery named by their addresses, in place of the
    /// numbers above ([`crate::addressed`]): what a scene names by `url`,
    /// by `tiles` or by a catalogue entry. Each is asked for by a number of
    /// its own, which names the packs. Nothing: the bake is the one it
    /// always was.
    pub addressed: crate::addressed::Addressed,
    /// Ground refined to a stated error whatever its distance
    /// ([`tuile_core::traversal::DetailArea`]): a building the terrain's
    /// errors take for smooth ground. Empty: the scene and its packs are the
    /// ones they always were.
    pub detail: Vec<tuile_core::traversal::DetailArea>,
}

impl TapeBake {
    /// The cameras of the tape at `path`, in order.
    pub fn poses_of(path: &Path) -> Result<Vec<tuile_tape::Frame>, String> {
        let mut tape = tuile_tape::Tape::replaying(path)
            .map_err(|e| format!("opening {}: {e}", path.display()))?;
        let mut poses = Vec::new();
        while let Some(frame) = tape.next_frame() {
            poses.push(frame);
        }
        if poses.is_empty() {
            return Err(format!("{} holds no camera frames", path.display()));
        }
        Ok(poses)
    }

    /// The cameras of a film of `fps` pictures a second from the tape at
    /// `path`: a recorded session's at the speed it was flown, any other
    /// tape's frame for frame ([`tuile_tape::film`]).
    pub fn film_poses_of(path: &Path, fps: u32) -> Result<tuile_tape::film::FilmCameras, String> {
        let bytes = std::fs::read(path).map_err(|e| format!("reading {}: {e}", path.display()))?;
        tuile_tape::film::cameras(&bytes, fps)
            .map_err(|e| format!("opening {}: {e}", path.display()))
    }

    /// The tile store's layers its sources need declared.
    pub fn store_layers(&self) -> Vec<tuile_tile_server::LayerDef> {
        let config = self.config();
        let mut layers = crate::open::store_layers(
            self.ground,
            (config.terrain_asset_id, config.imagery_asset_id),
        );
        if self.night_lights.is_some() {
            layers.push(crate::open::black_marble_layer());
        }
        // A catalog substitute's layer, as the store keeps that asset's when
        // it is a ground's imagery; a template's, of its own.
        let substitute = self.substitute.as_ref().and_then(|s| match &s.source {
            crate::globe::SubstituteSource::Asset(asset) => {
                crate::open::store_layers(self.ground, (config.terrain_asset_id, Some(*asset)))
                    .into_iter()
                    .find(|l| l.name == s.store_layer())
            }
            crate::globe::SubstituteSource::Template(_) => template_layer(s),
        });
        if let Some(def) = substitute {
            if layers.iter().all(|l| l.name != def.name) {
                layers.push(def);
            }
        }
        // The addressed relief's and imagery's, each under its number.
        let addressed = [
            self.addressed
                .terrain_asset()
                .map(crate::addressed::terrain_layer),
            self.addressed
                .imagery
                .as_ref()
                .zip(self.addressed.imagery_asset())
                .map(|(layer, asset)| template_def(layer, crate::source_namespace(asset), None)),
        ];
        for def in addressed.into_iter().flatten() {
            if layers.iter().all(|l| l.name != def.name) {
                layers.push(def);
            }
        }
        layers
    }

    /// The same bake, its base imagery's far tiles from the substitute the
    /// file at `path` names for its imagery asset ([`crate::substitute`]).
    pub fn with_substitute_file(mut self, path: &Path) -> Result<Self, String> {
        let asset = self
            .config()
            .imagery_asset_id
            .ok_or("a substitute stands in for an imagery, and this ground has none")?;
        let text = std::fs::read_to_string(path)
            .map_err(|e| format!("reading {}: {e}", path.display()))?;
        let name = path.file_name().map_or_else(
            || path.display().to_string(),
            |n| n.to_string_lossy().into_owned(),
        );
        self.substitute = Some(crate::substitute::Substitute::read(&name, &text, asset)?);
        Ok(self)
    }

    /// Whether a bake of it needs an ion token.
    pub fn needs_token(&self) -> bool {
        let addressed = &self.addressed;
        let both = addressed.terrain.is_some() && addressed.imagery.is_some();
        self.sources.is_none() && self.ground.needs_token() && !both
    }

    /// The relief this bake's ground is made of, read at `level` under each
    /// of `places` (longitude and latitude, degrees):
    /// [`tuile_terrain::heights_at`] of its own terrain source. What a
    /// camera held over its ground is worked out from, before it is baked.
    pub async fn relief(
        &self,
        level: u32,
        places: &[[f64; 2]],
    ) -> Result<Vec<Option<f64>>, String> {
        let source = crate::globe::relief_source(&self.config())
            .await
            .map_err(|e| e.to_string())?;
        tuile_terrain::heights_at(source.as_ref(), level, places)
            .await
            .map_err(|e| e.to_string())
    }

    /// The globe as this bake sets it, before a session is opened on it.
    fn config(&self) -> GlobeConfig {
        self.config_and_ground().0
    }

    /// The globe as this bake sets it, and the number the **relief itself**
    /// is asked for.
    ///
    /// The two differ when a survey is laid over the relief: the globe then
    /// asks for the laid ground, which is other geometry and has a number of
    /// its own ([`crate::catalogued::surveyed_asset`]), while the relief
    /// under it keeps the number it is named by. What a pack says it was
    /// baked with is the relief's, not the laying's.
    fn config_and_ground(&self) -> (GlobeConfig, i64) {
        let mut config = GlobeConfig::new(&self.token);
        config.cache_dir = self.cache_dir.clone();
        // Set before the traversal is resolved, hence before the digest.
        if let Some(sse) = self.sse {
            config.session.traversal.maximum_screen_space_error = sse;
        }
        config.session.traversal.detail_areas = self.detail.clone();
        if let Some(id) = self.terrain {
            config.terrain_asset_id = id;
        }
        if let Some(id) = self.imagery {
            config.imagery_asset_id = if id < 0 { None } else { Some(id) };
        }
        // The open sources answer for themselves: no token is read.
        let open = match self.ground {
            crate::open::Ground::Ion => None,
            crate::open::Ground::OpenEarth => {
                Some((crate::open::ELLIPSOID, Some(crate::open::BLUE_MARBLE)))
            }
            crate::open::Ground::Empty => Some((crate::open::NOTHING, None)),
        };
        // An open imagery over ion's relief: ion's terrain, the imagery
        // answered by the open sources.
        if open.is_none()
            && config
                .imagery_asset_id
                .is_some_and(crate::open::is_open_imagery)
        {
            config.imagery_sources = Some(crate::globe::SourcesHandle(std::sync::Arc::new(
                crate::open::OpenSources::new(self.cache_dir.clone()),
            )));
        }
        if let Some((terrain, imagery)) = open {
            config.terrain_asset_id = terrain;
            config.imagery_asset_id = imagery;
            config.sources = Some(crate::globe::SourcesHandle(std::sync::Arc::new(
                crate::open::OpenSources::new(self.cache_dir.clone()),
            )));
        }
        if let Some(sources) = &self.sources {
            config.sources = Some(sources.clone());
        }
        self.address(&mut config);
        let ground = self.catalogued(&mut config);
        // The far tiles' substitute and its rule, set before the digest.
        if let Some(substitute) = &self.substitute {
            config = config.with_substitute(substitute.source.clone(), substitute.rule());
        }
        // A pack that only refers to the tile store holds no mesh and no
        // picture: its tiles are named, not drawn.
        if self.content == tuile_pack::Content::References {
            config.session.finish = Finish::Identity;
        }
        // The night lights, draped as a layer of their own: each tile's at
        // the level the budget gives it, read through the tile store.
        config.night = self
            .night_lights
            .as_ref()
            .map(|night| crate::globe::NightSource {
                asset: crate::open::BLACK_MARBLE,
                provider: std::sync::Arc::new(crate::open::BlackMarble::from_source(
                    night,
                    self.cache_dir.clone(),
                )),
            });
        (config, ground)
    }

    /// The relief and the imagery named by their addresses, in place of
    /// those `config` names, each by its number; what they do not name is
    /// asked of the sources `config` already has, or of ion's.
    fn address(&self, config: &mut GlobeConfig) {
        use crate::addressed::{AddressedSources, Under};
        let addressed = &self.addressed;
        if addressed.is_nothing() {
            return;
        }
        if let Some(asset) = addressed.terrain_asset() {
            config.terrain_asset_id = asset;
        }
        if let Some(asset) = addressed.imagery_asset() {
            config.imagery_asset_id = Some(asset);
        }
        let under = match &config.sources {
            Some(host) => Under::Host(std::sync::Arc::clone(&host.0)),
            None => Under::Ion(self.token.clone()),
        };
        // An open imagery over ion's relief keeps its own sources.
        let open_imagery = config
            .imagery_sources
            .take()
            .filter(|_| addressed.imagery.is_none());
        let addressed = AddressedSources::new(
            addressed.clone(),
            under,
            self.cache_dir.clone(),
            open_imagery.map(|handle| handle.0),
        );
        config.sources = Some(crate::globe::SourcesHandle(std::sync::Arc::new(addressed)));
    }

    /// The catalogue's entries as sources over what `config` already has,
    /// when the bake is given a catalogue: see the `catalogued` module.
    ///
    /// Returns the number the **relief itself** is asked for, which is what
    /// `config` named before any survey was laid over it.
    fn catalogued(&self, config: &mut GlobeConfig) -> i64 {
        use crate::addressed::Under;
        let ground = config.terrain_asset_id;
        let Some(catalogue) = &self.catalogue else {
            return ground;
        };
        let under = match &config.sources {
            Some(host) => Under::Host(std::sync::Arc::clone(&host.0)),
            None => Under::Ion(self.token.clone()),
        };
        config.sources = Some(crate::globe::SourcesHandle(std::sync::Arc::new(
            crate::catalogued::Catalogued::new(
                catalogue.clone(),
                under,
                self.cache_dir.clone(),
                ground,
                self.surveys.clone(),
            ),
        )));
        // A ground with a survey laid over it is other geometry than the
        // ground alone, and every store of tiles keeps a source's tiles
        // under its number. Laid, the ground takes a number of its own, so
        // that neither answers for the other.
        config.terrain_asset_id = crate::catalogued::surveyed_asset(ground, &self.surveys);
        ground
    }

    /// The tile store's layers this bake's tiles live in: the terrain's, and
    /// the imagery's if there is one.
    pub fn layers(&self) -> (String, Option<String>) {
        let config = self.config();
        (
            source_namespace(config.terrain_asset_id),
            config.imagery_asset_id.map(source_namespace),
        )
    }

    /// What relief this bake lays, named as a pack carries it
    /// ([`tuile_pack::Relief`]): the relief, then every survey laid over it
    /// in order.
    ///
    /// A pack's store layer is a number, and for a relief that is neither
    /// an asset nor an address that number comes out of a hash: it names
    /// nothing a person can read, and nothing they can bake again. This is
    /// what the pack says instead.
    pub fn baked_with(&self) -> tuile_pack::Relief {
        let (_, ground) = self.config_and_ground();
        tuile_pack::Relief {
            ground: self.relief_named(ground),
            surveyed: self
                .surveys
                .iter()
                .map(|asset| self.relief_named(*asset))
                .collect(),
        }
    }

    /// How the relief asked for by `asset` is named in a pack: see
    /// [`tuile_pack::Relief`] for the forms.
    fn relief_named(&self, asset: i64) -> String {
        if let Some(catalogue) = &self.catalogue {
            if let Some(entry) = tuile_catalogue_sources::entry_of(catalogue, asset) {
                return format!("catalogue:{}@{}", entry.id, catalogue.revision().digest);
            }
        }
        if self.addressed.terrain_asset() == Some(asset) {
            if let Some(url) = &self.addressed.terrain {
                return format!("url:{}", without_secrets(url));
            }
        }
        match asset {
            crate::open::ELLIPSOID => "ground:ellipsoid".to_owned(),
            crate::open::NOTHING => "ground:none".to_owned(),
            _ => format!("asset:{asset}"),
        }
    }

    /// The scene's name: over the whole tape, the picture's size and the
    /// resolved settings — not over the frames baked, so that every pack of
    /// one film agrees on it.
    pub fn scene(&self) -> String {
        let config = self.config();
        let resolved = exact_traversal(config.session.traversal.clone());
        digest_of_scene(
            &self.poses,
            self.viewport,
            &self.settings(&config, &resolved),
        )
    }

    /// What the pack is the bake of, beyond its cameras: the night layer
    /// added only when there is one, so that a scene without names what it
    /// always named. A pack with one names each tile's night drape, as the
    /// layer it is draped as.
    fn settings(&self, config: &GlobeConfig, resolved: &tuile_core::traversal::Config) -> String {
        let settings = bake_settings(config, resolved);
        // A substitute, when there is one, names its layer and its rule: a
        // scene without one names what it always named.
        let settings = match &self.substitute {
            Some(substitute) => format!("{settings}\n{}", substitute.settings_line()),
            None => settings,
        };
        match self.night_layer() {
            Some(layer) => format!(
                "{settings}\nnight={layer} texels={} draped=layer-{}",
                self.night.texels,
                tuile_planetary::NIGHT_LAYER.0
            ),
            None => settings,
        }
    }

    /// The night lights' plan of the whole tape, when the bake writes them:
    /// one for every part of the film, whichever frames a part bakes or
    /// renders, so that no two parts read them at different levels.
    pub fn night_plan(&self) -> Option<crate::open::NightPlan> {
        self.night_lights
            .as_ref()
            .map(|_| crate::open::night_plan(&self.poses, self.viewport, &self.night))
    }

    /// The store's layers of the base imagery's substitutes, in order:
    /// empty when there is none.
    pub fn substitute_layers(&self) -> Vec<String> {
        self.substitute
            .iter()
            .map(crate::substitute::Substitute::store_layer)
            .collect()
    }

    /// The store's layer of the night lights, when the bake writes them.
    pub fn night_layer(&self) -> Option<String> {
        self.night_lights
            .as_ref()
            .map(|_| source_namespace(crate::open::BLACK_MARBLE))
    }

    /// The prefix of this bake's packs in a run store:
    /// `packs/<scene>[.references|.both]`.
    pub fn packs(&self) -> String {
        let kind = match self.content {
            tuile_pack::Content::References => ".references",
            tuile_pack::Content::Both => ".both",
            _ => "",
        };
        format!("packs/{}{kind}", self.scene())
    }

    /// Bakes frames `first..=last` into the pack at `out`. `tiles` is the
    /// shared tile store, when there is one: read before the source is
    /// asked, and offered what the source served.
    pub fn bake(
        &self,
        first: u32,
        last: u32,
        out: &Path,
        tiles: Option<&Tiles>,
    ) -> Result<BakeOutcome, String> {
        let wanted = (last as usize).min(self.poses.len());
        if first == 0 || first as usize > wanted {
            return Err(format!(
                "frames {first}:{last} of a tape that holds {}",
                self.poses.len()
            ));
        }
        let mut config = self.config();
        let layers = self.layers();
        // A pack names a substitute's tiles in the store's layer of its
        // own: one the store does not keep would name tiles no render can
        // read.
        if let (Some(_), true) = (tiles, self.content != tuile_pack::Content::Embedded) {
            let kept = self.store_layers();
            if let Some(missing) = self
                .substitute_layers()
                .into_iter()
                .find(|ns| kept.iter().all(|l| &l.name != ns))
            {
                return Err(format!(
                    "the substitute's layer {missing} is not one the tile store keeps"
                ));
            }
        }
        if let Some(tiles) = tiles {
            let mut namespaces = vec![layers.0.clone()];
            namespaces.extend(layers.1.clone());
            namespaces.extend(self.night_layer());
            namespaces.extend(self.substitute_layers());
            tiles.check(&namespaces);
            // The scene's slice of the store, local before the first frame,
            // as far as this traversal reads at this picture's height.
            let poses = &self.poses[first as usize - 1..wanted];
            let traversal = exact_traversal(config.session.traversal.clone());
            let sight = crate::tiles::Sight {
                terrain_layer: &layers.0,
                imagery_layer: layers.1.as_deref(),
                traversal: &traversal,
                viewport_height_px: self.viewport.1,
            };
            // A pack of references draws no imagery: its imagery is projected
            // by the archives' indexes, not their bytes.
            if config.session.finish == Finish::Identity {
                tiles.project_by_reference(poses, &sight)?;
            } else {
                tiles.project(poses, &sight)?;
            }
            config.tile_cache = Some(tiles.cache());
        }
        // The night lights: the tiles any camera of the tape can see,
        // written into the store as a source's are, before a pack names them.
        if let Some(night) = &self.night_lights {
            let Some(tiles) = tiles else {
                return Err("night lights are kept in the tile store, and there is none".into());
            };
            if self.content == tuile_pack::Content::Embedded {
                return Err("night lights are named by a pack of references only".into());
            }
            let plan = crate::open::night_plan(&self.poses, self.viewport, &self.night);
            debug_assert_eq!(self.night_plan().as_ref(), Some(&plan));
            let source = crate::open::BlackMarble::from_source(night, self.cache_dir.clone());
            let kept = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|e| format!("night lights runtime: {e}"))?
                .block_on(crate::open::publish_night_layer(
                    tiles.cache().0,
                    source,
                    &plan,
                ))?;
            let window = plan.window.map(|w| {
                let (width, height) = w.size();
                format!("level {} {width}x{height}", w.level)
            });
            tracing::info!(
                tiles = kept,
                window = window.as_deref().unwrap_or("none"),
                "NIGHT-LAYER"
            );
        }
        // What the pack already holds, mirrored for the loader so it never
        // fetches a drape twice.
        let packed = PackedMirror::new();
        config.held_drape = Some(packed.held_drape());
        let resolved = exact_traversal(config.session.traversal.clone());
        let scene = digest_of_scene(
            &self.poses,
            self.viewport,
            &self.settings(&config, &resolved),
        );
        let culling = if resolved.cull { "full" } else { "disabled" };
        let content = PackContent {
            content: self.content,
            terrain_layer: layers.0,
            imagery_layer: layers.1.unwrap_or_default(),
            night_layer: self.night_layer().unwrap_or_default(),
            substitute_layers: self.substitute_layers(),
            relief: self.baked_with(),
        };
        tracing::info!(
            scene,
            culling,
            sse = resolved.maximum_screen_space_error,
            frames = format!("{first}:{wanted}"),
            viewport = format!("{}x{}", self.viewport.0, self.viewport.1),
            "BAKE-BEGIN"
        );
        let mut session = Session::globe(config).map_err(|e| format!("opening the globe: {e}"))?;
        bake_frames(
            &mut session,
            &BakeFrames {
                first,
                last: wanted as u32,
                viewport: self.viewport,
                out,
                scene: SceneName::Given(scene),
                culling,
                content: &content,
                packed: &packed,
            },
            &mut Poses(&self.poses),
        )
    }
}

/// An address as a pack may carry it: no query, no fragment, no user and
/// no password.
///
/// **A pack travels** — written on one machine, pushed to a bucket, pulled
/// onto a pod, read by anyone the film is handed to. An address may carry a
/// key in its query or in its user info, and none of that is a thing a pack
/// publishes. What is left still says which service and which layer, which
/// is what a person needs to bake the same relief again.
fn without_secrets(url: &url::Url) -> String {
    let mut url = url.clone();
    url.set_query(None);
    url.set_fragment(None);
    let _ = url.set_password(None);
    let _ = url.set_username("");
    url.to_string()
}

/// The tile store's layer of a template substitute: its grid, its tiles'
/// type as its template's extension says it, its credit. `None` for a
/// catalog asset.
fn template_layer(
    substitute: &crate::substitute::Substitute,
) -> Option<tuile_tile_server::LayerDef> {
    let crate::globe::SubstituteSource::Template(layer) = &substitute.source else {
        return None;
    };
    Some(template_def(
        layer,
        layer.namespace(),
        substitute.attribution.clone(),
    ))
}

/// The tile store's layer of a template's tiles, kept under `name`: its
/// grid, its tiles' type as its template's extension says it, its credit.
fn template_def(
    layer: &tuile_native_fetchers::template::TemplateLayer,
    name: String,
    attribution: Option<String>,
) -> tuile_tile_server::LayerDef {
    use tuile_tile_server::{Grid, LayerDef};
    let path = layer.template.split(['?', '#']).next().unwrap_or_default();
    let (tile_type, content_type) = match path.rsplit('.').next() {
        Some("webp") => ("webp", "image/webp"),
        Some("png") => ("png", "image/png"),
        Some("jpg" | "jpeg") => ("jpeg", "image/jpeg"),
        _ => ("other", "application/octet-stream"),
    };
    LayerDef {
        name,
        grid: if layer.geographic {
            Grid::Geographic
        } else {
            Grid::WebMercator
        },
        tile_type: tile_type.into(),
        tile_compression: "none".into(),
        zone_level: 10,
        expiry_days: None,
        content_type: content_type.into(),
        index: false,
        // The source's own terms.
        licence: None,
        attribution,
        derived_from: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pose(x: f64) -> tuile_tape::Frame {
        tuile_tape::Frame {
            position: [6_400_000.0 + x, 0.0, 0.0],
            direction: [-1.0, 0.0, 0.0],
            up: [0.0, 0.0, 1.0],
            fovy: 0.8,
        }
    }

    fn bake() -> TapeBake {
        TapeBake {
            token: "a token".into(),
            cache_dir: None,
            poses: vec![pose(0.0), pose(10.0), pose(20.0)],
            viewport: (1920.0, 1080.0),
            sse: Some(3.0),
            terrain: None,
            imagery: None,
            content: tuile_pack::Content::References,
            ground: crate::open::Ground::Ion,
            night_lights: None,
            night: Default::default(),
            substitute: None,
            sources: None,
            catalogue: None,
            surveys: Vec::new(),
            addressed: Default::default(),
            detail: Vec::new(),
        }
    }

    /// A catalogue a bake may name its relief in: the world's relief and
    /// one relief surveyed from the air, neither read with a credential.
    const CATALOGUE: &str = r#"
schema_version = 1

[[source]]
id = "example.relief"
name = "World relief"
kind = "terrain"
reader = "quantized-mesh"
url = "https://t.example.org/layer.json"
vertical_datum = "ellipsoid"
licence = "CC-BY-4.0"
attribution = "(c) Relief"

[[source]]
id = "example.survey"
name = "Survey relief"
kind = "terrain"
reader = "wms"
url = "https://s.example.org/wms"
service_version = "1.3.0"
layers = "EXAMPLE.TERRAIN"
format = "image/x-bil;bits=32"
crs = 4326
elevation_encoding = "float32"
elevation_no_data = -9999.0
vertical_datum = "ellipsoid"
zoom = [12, 18]
tile_steps = { steps = 152, sample_spacing_m = 0.5 }
bbox = [2.0, 42.4, 3.2, 42.9]
licence = "etalab-2.0"
attribution = "(c) Survey"
"#;

    fn catalogue() -> tuile_catalogue::Catalogue {
        let loaded =
            tuile_catalogue::Catalogue::read(CATALOGUE.as_bytes()).expect("the document reads");
        assert!(loaded.refusals.is_empty(), "{:?}", loaded.refusals);
        loaded.catalogue
    }

    /// **What a pack was baked with is named, not numbered.**
    ///
    /// A store layer is a number, and a catalogue entry's number comes out
    /// of a hash of its id: a pack that said only that could not name the
    /// relief it drew, and a film nobody can name is a film nobody can
    /// make again. The entry is named with the **revision** of the
    /// document it was read from, because the same id names another relief
    /// in a later document.
    #[test]
    fn what_a_bake_was_baked_with_is_named_not_numbered() {
        let catalogue = catalogue();
        let revision = catalogue.revision().digest.clone();
        let baked = TapeBake {
            terrain: Some(tuile_catalogue_sources::asset_of("example.relief")),
            surveys: vec![tuile_catalogue_sources::asset_of("example.survey")],
            catalogue: Some(catalogue),
            ..bake()
        };
        assert_eq!(
            baked.baked_with(),
            tuile_pack::Relief {
                ground: format!("catalogue:example.relief@{revision}"),
                surveyed: vec![format!("catalogue:example.survey@{revision}")],
            }
        );
        // An asset is named as an asset, and a bake that is asked for none
        // still says the number it baked: never nothing.
        assert_eq!(
            TapeBake {
                terrain: Some(3956),
                ..bake()
            }
            .baked_with(),
            tuile_pack::Relief {
                ground: "asset:3956".into(),
                surveyed: Vec::new(),
            }
        );
        assert!(!bake().baked_with().is_unsaid(), "a bake always says");
    }

    /// **A pack never carries a key.** A relief named by an address may
    /// hold one in its query or in its user info, and a pack travels:
    /// written on one machine, pushed to a bucket, handed to whoever the
    /// film is handed to. What is left still says which service and which
    /// layer, which is what baking it again needs.
    #[test]
    fn an_addressed_relief_is_named_without_what_it_carries() {
        let baked = TapeBake {
            addressed: crate::addressed::Addressed {
                terrain: Some(
                    url::Url::parse("https://user:pw@t.example.org/v1/layer.json?key=SECRET#f")
                        .expect("an address"),
                ),
                imagery: None,
            },
            ..bake()
        };
        let named = baked.baked_with().ground;
        assert_eq!(named, "url:https://t.example.org/v1/layer.json");
        assert!(!named.contains("SECRET"), "{named}");
        assert!(!named.contains("pw"), "{named}");
    }

    /// **A ground with a survey laid over it is not the ground alone.**
    /// Its tiles are other geometry, and a pack, a tile cache and a tile
    /// store all keep a source's tiles under its number: sharing one, a
    /// bake that laid a survey would publish its tiles as the plain
    /// ground's and the next render of the plain ground would draw them —
    /// a relief nobody asked for, and nothing saying so. It is therefore
    /// another source, under another number, and another scene.
    #[test]
    fn a_ground_under_a_survey_is_another_source_and_another_scene() {
        let plain = TapeBake {
            terrain: Some(3956),
            catalogue: Some(catalogue()),
            ..bake()
        };
        let laid = TapeBake {
            surveys: vec![tuile_catalogue_sources::asset_of("example.survey")],
            ..plain.clone()
        };
        assert_ne!(laid.layers().0, plain.layers().0, "another store layer");
        assert_ne!(laid.scene(), plain.scene(), "another scene");
        assert_ne!(laid.packs(), plain.packs(), "another place for its packs");
        // And what it says it was baked with is the relief, not the laying:
        // the number the globe asks for is the laid ground's, and that
        // number names nothing.
        assert_eq!(laid.baked_with().ground, "asset:3956");
        assert_eq!(laid.baked_with().surveyed.len(), 1);
    }

    /// **A detail area is part of what a pack is the bake of**: a scene
    /// with one is another, and one without names what it always named.
    #[test]
    fn a_detail_area_names_another_scene() {
        let detailed = TapeBake {
            detail: vec![tuile_core::traversal::DetailArea::around(
                0.1418, 42.9366, 2935.0, 250.0, 0.0, 4096,
            )],
            ..bake()
        };
        assert_ne!(detailed.scene(), bake().scene());
        let traversal = detailed.config().session.traversal;
        assert_eq!(traversal.detail_areas, detailed.detail);
        assert!(bake().config().session.traversal.detail_areas.is_empty());
    }

    #[test]
    fn no_ground_is_baked_through_the_same_stages_with_no_token() {
        let sky = TapeBake {
            token: String::new(),
            ground: crate::open::Ground::Empty,
            ..bake()
        };
        assert!(!sky.needs_token());
        assert_ne!(sky.scene(), bake().scene());
        assert_eq!(sky.layers().1, None);
        let dir = tempfile::tempdir().expect("dir");
        let out = dir.path().join("sky.tuilepack");
        let done = sky.bake(2, 3, &out, None).expect("baked with no token");
        assert_eq!(done.poses.len(), 2);
        let bytes = std::fs::read(&out).expect("read");
        let pack = tuile_pack::Pack::open(&bytes).expect("open");
        assert_eq!(pack.frame_range(), (2, 3));
        // The two roots, and no triangle in either.
        assert!(pack.tile_count() <= 2, "{}", pack.tile_count());
    }

    #[test]
    fn an_open_imagery_drapes_ions_relief_and_names_its_own_scene() {
        let nasa = TapeBake {
            imagery: Some(crate::open::BLUE_MARBLE),
            ..bake()
        };
        let config = nasa.config();
        // Ion's relief, the open imagery: only the imagery is asked elsewhere.
        assert!(config.sources.is_none());
        assert!(config.imagery_sources.is_some());
        assert_eq!(config.terrain_asset_id, crate::CESIUM_WORLD_TERRAIN);
        assert!(nasa.needs_token());
        assert_eq!(nasa.layers().1.as_deref(), Some("asset-1000000101"));
        assert_ne!(nasa.scene(), bake().scene());
        assert!(bake().config().imagery_sources.is_none());
    }

    fn addressed(terrain: &str, template: &str) -> crate::addressed::Addressed {
        crate::addressed::Addressed {
            terrain: Some(url::Url::parse(terrain).unwrap()),
            imagery: Some(crate::addressed::TemplateLayer {
                key: "scene".to_owned(),
                asset: 0,
                template: template.to_owned(),
                geographic: false,
                max_level: Some(19),
                token_header: None,
                issuer: None,
            }),
        }
    }

    /// **A relief and an imagery named by their addresses are asked for by
    /// numbers of their own**: the globe asks the addressed sources for
    /// them, the tile store keeps them under those numbers, a pack is named
    /// by them — another address, another scene — and no token is wanted
    /// when both are addressed.
    #[test]
    fn addressed_sources_are_baked_under_numbers_of_their_own() {
        let both = TapeBake {
            token: String::new(),
            addressed: addressed(
                "https://t.example/relief/layer.json",
                "https://t.example/aerial/{z}/{x}/{y}.webp",
            ),
            ..bake()
        };
        let terrain = both.addressed.terrain_asset().expect("a number");
        let imagery = both.addressed.imagery_asset().expect("a number");
        let config = both.config();
        assert!(config.sources.is_some(), "the addressed sources answer");
        assert_eq!(config.terrain_asset_id, terrain);
        assert_eq!(config.imagery_asset_id, Some(imagery));
        assert!(!both.needs_token());
        let layers = both.layers();
        assert_eq!(layers.0, crate::source_namespace(terrain));
        assert_eq!(layers.1, Some(crate::source_namespace(imagery)));
        let declared: Vec<String> = both.store_layers().into_iter().map(|l| l.name).collect();
        assert!(declared.contains(&layers.0), "{declared:?}");
        assert!(
            declared.contains(layers.1.as_ref().unwrap()),
            "{declared:?}"
        );
        let webp = both
            .store_layers()
            .into_iter()
            .find(|l| Some(&l.name) == layers.1.as_ref());
        assert_eq!(webp.map(|l| l.tile_type), Some("webp".to_owned()));

        let other = TapeBake {
            addressed: addressed(
                "https://t.example/relief/layer.json",
                "https://t.example/other/{z}/{x}/{y}.webp",
            ),
            ..both.clone()
        };
        assert_ne!(other.scene(), both.scene());
        assert_ne!(both.scene(), bake().scene());

        // The imagery alone addressed: ion's relief, and its token wanted.
        let imagery_only = TapeBake {
            addressed: crate::addressed::Addressed {
                terrain: None,
                ..both.addressed.clone()
            },
            ..bake()
        };
        let config = imagery_only.config();
        assert_eq!(config.terrain_asset_id, crate::CESIUM_WORLD_TERRAIN);
        assert_eq!(config.imagery_asset_id, Some(imagery));
        assert!(imagery_only.needs_token());
    }

    #[test]
    fn a_scene_is_named_by_what_a_pack_depends_on_and_by_nothing_else() {
        let scene = bake().scene();
        // The same asked twice, by whoever, wherever its tiles are kept.
        assert_eq!(bake().scene(), scene);
        assert_eq!(
            TapeBake {
                token: "another".into(),
                ..bake()
            }
            .scene(),
            scene
        );
        assert_eq!(
            TapeBake {
                cache_dir: Some("/elsewhere".into()),
                ..bake()
            }
            .scene(),
            scene
        );
        // What the pack carries is not the scene: it is beside it in the key.
        let embedded = TapeBake {
            content: tuile_pack::Content::Embedded,
            ..bake()
        };
        assert_eq!(embedded.scene(), scene);
        assert_eq!(bake().packs(), format!("packs/{scene}.references"));
        assert_eq!(embedded.packs(), format!("packs/{scene}"));

        // Anything that changes a frame changes the name.
        let others = [
            TapeBake {
                sse: Some(4.0),
                ..bake()
            },
            TapeBake {
                viewport: (3840.0, 2160.0),
                ..bake()
            },
            TapeBake {
                imagery: Some(3954),
                ..bake()
            },
            TapeBake {
                imagery: Some(-1),
                ..bake()
            },
            TapeBake {
                terrain: Some(7),
                ..bake()
            },
            TapeBake {
                poses: vec![pose(0.0), pose(10.0), pose(21.0)],
                ..bake()
            },
        ];
        let mut names: Vec<String> = others.iter().map(TapeBake::scene).collect();
        names.push(scene);
        let distinct: std::collections::HashSet<&String> = names.iter().collect();
        assert_eq!(distinct.len(), names.len(), "{names:?}");
    }

    /// **The night lights are a layer of the globe**: a bake with them
    /// declares a night source under the night layer's own namespace, and
    /// its scene is another — its packs name each tile's night drape; one
    /// without declares none and keeps the name it always had.
    #[test]
    fn night_lights_are_a_layer_of_the_globe_and_of_the_scenes_name() {
        let dark = bake();
        assert!(dark.config().night.is_none());
        let lit = lit();
        let night = lit.config().night.expect("a night layer");
        assert_eq!(night.asset, crate::open::BLACK_MARBLE);
        assert_eq!(
            tuile_core::raster::ImageryProvider::tiling_scheme(night.provider.as_ref())
                .maximum_level,
            crate::open::NIGHT_FINEST
        );
        assert_ne!(lit.scene(), dark.scene());
        assert_eq!(dark.scene(), bake().scene());
    }

    /// [`bake`], with night lights of texels in hand.
    fn lit() -> TapeBake {
        TapeBake {
            night_lights: Some(crate::open::NightLightsSource::Given(std::sync::Arc::new(
                |_: u32, _: u32, _: u32| {
                    vec![0; (crate::open::NIGHT_SIDE * crate::open::NIGHT_SIDE) as usize]
                },
            ))),
            ..bake()
        }
    }

    /// **A night scene is named for the layer its night is draped as**: its
    /// packs name each tile's night drape, which a pack of the same scene
    /// baked before the night was a layer does not. So its name is not the
    /// one that scene had then — the night line as it was written before,
    /// layer, texels and nothing else — and a pack of then is never taken
    /// for one of now.
    #[test]
    fn a_night_scene_is_named_for_the_layer_its_night_is_draped_as() {
        let lit = lit();
        let config = lit.config();
        let resolved = exact_traversal(config.session.traversal.clone());
        let layer = lit.night_layer().expect("a night layer");
        let before = format!(
            "{}\nnight={layer} texels={}",
            bake_settings(&config, &resolved),
            lit.night.texels
        );
        let now = lit.settings(&config, &resolved);
        assert_eq!(
            now,
            format!("{before} draped=layer-{}", tuile_planetary::NIGHT_LAYER.0)
        );
        assert_eq!(lit.scene(), digest_of_scene(&lit.poses, lit.viewport, &now));
        assert_ne!(
            lit.scene(),
            digest_of_scene(&lit.poses, lit.viewport, &before),
            "a pack baked before the night was a layer"
        );
    }

    /// [`bake`], its far tiles from a tile server's layer.
    fn substituted() -> TapeBake {
        let file = r#"
[[ion.imagery]]
key = "aerial"
asset = 2
substitute = "far"
substitute_gap = 1
substitute_hysteresis = 0

[[ion.imagery]]
key = "far"
template = "https://tiles.example/far/{z}/{x}/{y}.webp"
max_level = 18
attribution = "the pictures' owner"
"#;
        TapeBake {
            substitute: Some(
                crate::substitute::Substitute::read("film.tuile", file, 2).expect("read"),
            ),
            sources: None,
            addressed: Default::default(),
            ..bake()
        }
    }

    /// **A substitute is part of what a pack is the bake of**: its scene
    /// is another, the globe is opened with it and its rule, and the store
    /// keeps its tiles as a layer of their own, which the packs name. A
    /// bake without one keeps the scene, the layers and the globe it
    /// always had.
    #[test]
    fn a_substitute_names_its_scene_and_its_store_layer() {
        let plain = bake();
        assert!(plain.config().substitute.is_none());
        assert!(plain.config().session.fallbacks.is_none());
        assert!(plain.substitute_layers().is_empty());
        let names: Vec<String> = plain.store_layers().into_iter().map(|l| l.name).collect();
        assert_eq!(names, ["asset-1", "asset-2"]);

        let far = substituted();
        assert_ne!(far.scene(), plain.scene());
        assert_eq!(
            far.layers(),
            plain.layers(),
            "the ground's layers are the same"
        );
        let config = far.config();
        assert!(matches!(
            config.substitute,
            Some(crate::globe::SubstituteSource::Template(_))
        ));
        assert_eq!(config.session.fallbacks.rules.len(), 1);
        assert_eq!(config.session.fallbacks.rules[0].gap, 1);
        let layer =
            tuile_core::raster::template_namespace("https://tiles.example/far/{z}/{x}/{y}.webp");
        assert_eq!(far.substitute_layers(), std::slice::from_ref(&layer));
        let def = far
            .store_layers()
            .into_iter()
            .find(|l| l.name == layer)
            .expect("the substitute's layer declared");
        assert_eq!(def.tile_type, "webp");
        assert_eq!(def.grid, tuile_tile_server::Grid::WebMercator);
        assert_eq!(def.attribution.as_deref(), Some("the pictures' owner"));
        // Another rule, another scene.
        let mut nearer = substituted();
        if let Some(s) = nearer.substitute.as_mut() {
            s.gap = 2;
        }
        assert_ne!(nearer.scene(), far.scene());
    }

    #[test]
    fn frames_the_tape_does_not_hold_are_refused_before_anything_is_opened() {
        let out = std::path::Path::new("/nowhere/pack");
        assert!(bake().bake(0, 2, out, None).is_err());
        assert!(bake().bake(4, 9, out, None).is_err());
    }
}
