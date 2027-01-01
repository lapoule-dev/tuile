// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! What a host says to make this application its own.
//!
//! The viewer is a window, a camera, its controls, the steering URLs, the
//! scripting dictionary and the session around them. None of that depends on
//! where the ground comes from, and a second program that wants the same
//! application over *its own* tiles should not have to copy it. So the whole
//! application is this library, and a binary is three answers:
//!
//! - **who it is** — [`Identity`]: the name in the menu bar and the title, the
//!   bundle identifier, the URL scheme, and from the name the directories it
//!   reads and writes;
//! - **what it can show** — one terrain ([`TerrainChoice`]) and a list of
//!   imagery layers ([`ImageryChoice`]), as data: a name for a person, a key
//!   for a flag or a URL, the asset number to ask the sources for, the
//!   attribution to keep on screen, and the namespace its tiles are stored
//!   under;
//! - **where the tiles come from** — [`ViewerHost::connect`], which finds the
//!   host's credentials wherever the host keeps them and answers with a
//!   [`Sources`]: terrain and imagery by asset number.
//!
//! ```no_run
//! use std::sync::Arc;
//! use tuile_viewer::{Identity, ImageryChoice, Sources, TerrainChoice, ViewerHost};
//!
//! struct Mine;
//!
//! #[async_trait::async_trait]
//! impl ViewerHost for Mine {
//!     fn identity(&self) -> Identity {
//!         Identity {
//!             name: "Atlas".into(),
//!             bundle_identifier: "org.example.atlas".into(),
//!             scheme: "atlas".into(),
//!             executable: "atlas".into(),
//!             store: "atlas-tiles".into(),
//!             credentials: "The key is read from ATLAS_KEY, or from the file `token` \
//!                           in the application's support directory."
//!                 .into(),
//!             credential_variable: "ATLAS_KEY".into(),
//!             config_section: "atlas".into(),
//!         }
//!     }
//!     fn terrain(&self) -> TerrainChoice {
//!         TerrainChoice { asset: 1, cache: "terrain-1".into() }
//!     }
//!     fn imagery(&self) -> Vec<ImageryChoice> {
//!         vec![ImageryChoice::new("aerial", "Aerial", 10, "© the aerial survey")]
//!     }
//!     async fn connect(&self) -> Result<Arc<dyn Sources>, String> {
//!         let key = tuile_viewer::credential("ATLAS_KEY").map_err(|e| e.to_string())?;
//!         # let _ = key;
//!         # fn my_service(_: String) -> Arc<dyn Sources> { unimplemented!() }
//!         Ok(my_service(key))
//!     }
//! }
//!
//! fn main() {
//!     tuile_viewer::main(Mine)
//! }
//! ```

use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

pub use tuile_planetary::Sources;

use crate::host::{self, Host as _};

/// Who the application is, on the machine it runs on.
///
/// One value for the process: the name is in the title bar, in the alert that
/// says why a session could not start, and in every directory the application
/// touches; the scheme is the one its steering URLs are written in. The
/// application bundle is built with the same four words (see
/// `tuile-viewer-bundle`), or the system delivers the URLs to somebody else.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identity {
    /// The application's name: `Tuile`. Its support directory, its log
    /// directory and its window title carry it.
    pub name: String,
    /// Reverse-DNS, as the bundle's `CFBundleIdentifier`.
    pub bundle_identifier: String,
    /// The URL scheme a running session is steered by: `tuile`, for
    /// `tuile://goto?…`.
    pub scheme: String,
    /// The executable's name, for `--help` and for messages on stderr.
    pub executable: String,
    /// The name of the on-disk tile store this application keeps between
    /// runs. Terrain and each imagery layer are filed inside it under their
    /// own namespaces ([`TerrainChoice::cache`], [`ImageryChoice::cache`]).
    pub store: String,
    /// One sentence for `--help`: where this host's credentials are read
    /// from. Empty when it needs none.
    pub credentials: String,
    /// The environment variable this host's credential is read from
    /// (`CESIUM_ION_TOKEN`, say), which is also the key a token from a
    /// configuration file is kept under in the system's secure storage.
    /// Empty when the host takes no credential: a file's token is then
    /// refused rather than kept for nothing.
    pub credential_variable: String,
    /// The table of a configuration file this host reads — `ion` for
    /// `[ion]`. See `crate::config_file`: the token, the API address, the
    /// terrain and the imagery layers are under it.
    pub config_section: String,
}

impl Default for Identity {
    /// The project's own application.
    fn default() -> Self {
        Self {
            name: "Tuile".into(),
            bundle_identifier: "dev.lapoule.tuile.viewer".into(),
            scheme: "tuile".into(),
            executable: "tuile-wgpu-viewer".into(),
            store: "tiles".into(),
            credentials: String::new(),
            credential_variable: String::new(),
            config_section: "source".into(),
        }
    }
}

impl Identity {
    /// The directory for what the person configures — a credential file, the
    /// last view: `~/Library/Application Support/<name>` on macOS,
    /// `$XDG_CONFIG_HOME/<name, lower case>` elsewhere.
    pub fn support_dir(&self) -> Option<PathBuf> {
        host::support_dir_of(&host::Machine, &self.name)
    }

    /// The file a session started from an icon leaves its reasons in:
    /// `~/Library/Logs/<name>/viewer.log` on macOS.
    pub fn log_file(&self) -> Option<PathBuf> {
        host::log_file_of(&host::Machine, &self.name)
    }

    /// The one file a credential may be read from when the environment has
    /// none: `token`, in [`Identity::support_dir`].
    pub fn credential_file(&self) -> Option<PathBuf> {
        Some(self.support_dir()?.join("token"))
    }

    /// Where the tile store lives on disk. A browser has no disk to keep one
    /// on.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn caches_dir(&self) -> PathBuf {
        tuile_storage_foyer::default_cache_dir().join(&self.store)
    }
}

static IDENTITY: OnceLock<Identity> = OnceLock::new();

/// The identity this process runs under: the host's, once [`crate::main`] has
/// taken it, and the project's own before that — which is what every test of
/// this library runs under.
pub(crate) fn identity() -> &'static Identity {
    static DEFAULT: OnceLock<Identity> = OnceLock::new();
    IDENTITY
        .get()
        .unwrap_or_else(|| DEFAULT.get_or_init(Identity::default))
}

/// Fixes the process's identity and its layers. Once: the first host wins,
/// and there is one.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn adopt(identity: Identity, layers: Vec<ImageryChoice>) {
    let _ = IDENTITY.set(identity);
    let _ = LAYERS.set(layers);
}

static LAYERS: OnceLock<Vec<ImageryChoice>> = OnceLock::new();

/// The imagery layers the host offers, in its order. Empty before a host has
/// said — which is every test of this library that does not pass its own.
///
/// Process-wide for the same reason the identity is: the desktop's event
/// dispatch, the scripting runtime and the menu all need the list, none of
/// them is handed the application, and there is one list.
pub(crate) fn layers() -> &'static [ImageryChoice] {
    LAYERS.get().map_or(&[], Vec::as_slice)
}

/// The terrain a session stands on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerrainChoice {
    /// The number [`Sources::terrain`] is asked for.
    pub asset: i64,
    /// The namespace its tiles are stored under, inside [`Identity::store`],
    /// exactly as given. (A terrain named by its `layer.json` URL alone adds
    /// the edition that file declares, so a server that regenerates its
    /// terrain is not answered from the store.)
    pub cache: String,
}

/// One imagery layer a session can drape, as the host describes it.
///
/// Data, not code: the list is what the `--imagery` flag accepts, what a
/// steering URL names and what a menu shows, and the host is the only one who
/// knows it. The grid a layer is cut on is not stated here — the provider
/// [`Sources::imagery`] answers with says so itself, and web-mercator and
/// geographic layers drape alike.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageryChoice {
    /// What a flag, a URL and a script call it: lower case, no spaces.
    pub key: String,
    /// What a person reads.
    pub name: String,
    /// The number [`Sources::imagery`] is asked for.
    pub asset: i64,
    /// Who the pictures belong to, kept on screen while the layer is.
    pub attribution: String,
    /// The namespace its tiles are stored under, inside [`Identity::store`].
    /// Per layer, always: the store is keyed by tile address, and two layers
    /// under one namespace serve each other's pictures.
    pub cache: String,
    /// Another imagery its far tiles are draped from, while it is the layer
    /// shown: `None` — the default — substitutes nothing. See
    /// `docs/explorations/imagery-layer-substitution.md`.
    pub substitute: Option<SubstituteChoice>,
    /// Why it is listed and cannot be chosen — a credential not provided,
    /// a source not yet drawable — shown beside its name, greyed. `None`,
    /// the default, for a layer that can be chosen.
    pub note: Option<String>,
    /// What its pictures are: photographs, the default, or the ground's own
    /// colour.
    pub pictures: tuile_wgpu::Pictures,
    /// What the map shows, in words — "aerial photograph", "road map" —
    /// said beside its name in the menu; `None`, the default, says nothing.
    pub depicts: Option<String>,
    /// The id of the catalogue entry that is this same map, fetched by
    /// another route: that entry is not listed beside it, and what the entry
    /// says of the map (`depicts`) is said of this layer. `None`, the
    /// default, for a layer no catalogue entry repeats.
    pub same_as: Option<String>,
    /// Who publishes the map, as a person reads it — `IGN`, `Microsoft
    /// Bing` — what a menu orders its layers by first.
    /// `None`, the default, reads it from the attribution.
    pub provider: Option<String>,
}

impl ImageryChoice {
    /// Whether it can be chosen.
    pub fn can_be_chosen(&self) -> bool {
        self.note.is_none()
    }

    /// Who publishes it, as the menu orders it: the provider said, or the
    /// attribution without its copyright sign.
    pub fn listed_provider(&self) -> String {
        match &self.provider {
            Some(provider) => provider.clone(),
            None => without_copyright(&self.attribution),
        }
    }

    /// What the menu lists it as: its name, and what it shows where that is
    /// said.
    pub fn listed_title(&self) -> String {
        match &self.depicts {
            Some(depicts) => format!("{} · {depicts}", self.name),
            None => self.name.clone(),
        }
    }
}

/// How a menu orders one entry against another: by provider, then by what
/// it shows — an entry that says nothing coming after those that do, under
/// its provider — then by name, each alphabetically and in any case. One
/// rule for every list a menu holds, and for every menu — desktop,
/// handheld, web, terminal.
fn listed_order(
    provider: String,
    shows: Option<&str>,
    name: &str,
) -> (String, bool, String, String) {
    (
        provider.to_lowercase(),
        shows.is_none(),
        shows.unwrap_or_default().to_lowercase(),
        name.to_lowercase(),
    )
}

/// The order a menu lists `layers` in, as their indices ([`listed_order`]).
pub(crate) fn menu_order(layers: &[ImageryChoice]) -> Vec<usize> {
    let mut order: Vec<usize> = (0..layers.len()).collect();
    order.sort_by_cached_key(|&i| {
        let l = &layers[i];
        listed_order(l.listed_provider(), l.depicts.as_deref(), &l.name)
    });
    order
}

/// The order a menu lists `surveys` in, as their indices: the same rule as
/// the imagery's ([`listed_order`]), so that one list reads like the other.
pub(crate) fn survey_menu_order(surveys: &[SurveyChoice]) -> Vec<usize> {
    let mut order: Vec<usize> = (0..surveys.len()).collect();
    order.sort_by_cached_key(|&i| {
        let s = &surveys[i];
        listed_order(s.listed_provider(), s.depicts.as_deref(), &s.name)
    });
    order
}

/// One relief a session can stand the globe on, as the host's Relief menu
/// lists it: a world relief in place of the world's own, or a national LiDAR
/// survey laid over it. **One of them at a time**
/// ([`crate::survey_terrain`]).
///
/// Data, not code: what the menu shows, what the setting names and what a
/// session lays are the one list, and the host is the only one who knows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SurveyChoice {
    /// What the setting names it: the id of the catalogue entry it is.
    pub id: String,
    /// What a person reads.
    pub name: String,
    /// The terrain to lay when it is chosen.
    pub terrain: TerrainChoice,
    /// Whose relief it is, kept on screen while it is laid.
    pub attribution: String,
    /// Who publishes it, as a person reads it — what a menu orders its
    /// entries by first. `None`, the default, reads it from the attribution.
    pub provider: Option<String>,
    /// What it is, in words — "LiDAR terrain, 0.5 m" — said beside its name
    /// in the menu; `None` says nothing.
    pub depicts: Option<String>,
    /// Where it reaches, in words — "44–51°N 5°W–10°E" — said beside its
    /// name in the menu; `None` for one that declares no box, which reaches
    /// wherever it answers.
    pub covers: Option<String>,
    /// Why it is listed and cannot be chosen — a credential not provided, a
    /// source not yet drawable — shown beside its name, greyed. `None` for
    /// one that can be chosen.
    pub note: Option<String>,
    /// Whether it is a **world relief**, which covers the whole globe and
    /// replaces the world's own, rather than a survey laid over it where it
    /// reaches. The menu groups the world reliefs above the surveys; both
    /// are one choice.
    pub world: bool,
}

impl SurveyChoice {
    /// Whether it can be chosen.
    pub fn can_be_chosen(&self) -> bool {
        self.note.is_none()
    }

    /// Who publishes it, as the menu orders it: the provider said, or the
    /// attribution without its copyright sign.
    pub fn listed_provider(&self) -> String {
        match &self.provider {
            Some(provider) => provider.clone(),
            None => without_copyright(&self.attribution),
        }
    }

    /// What the menu lists it as: its name, what it is, and where it
    /// reaches.
    pub fn listed_title(&self) -> String {
        let mut title = self.name.clone();
        for said in [self.depicts.as_deref(), self.covers.as_deref()]
            .into_iter()
            .flatten()
        {
            title.push_str(" · ");
            title.push_str(said);
        }
        title
    }
}

/// `attribution` without the copyright sign it opens with.
fn without_copyright(attribution: &str) -> String {
    let a = attribution.trim();
    let a = a
        .strip_prefix('©')
        .or_else(|| a.strip_prefix("(c)"))
        .or_else(|| a.strip_prefix("(C)"))
        .unwrap_or(a);
    a.trim().to_owned()
}

/// A layer's substitute, as the host names it: an asset of its sources,
/// the namespace its tiles are stored under, and the fallback rule's two
/// numbers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubstituteChoice {
    /// The number [`Sources::imagery`] is asked for.
    pub asset: i64,
    /// Its own namespace in the store: its tiles have the layer's coords.
    pub cache: String,
    /// How many levels below the finest drawn a tile must be to wear it.
    pub gap: u32,
    /// Levels of hysteresis.
    pub hysteresis: u32,
}

impl ImageryChoice {
    /// A layer stored under `imagery-<key>`.
    pub fn new(key: &str, name: &str, asset: i64, attribution: &str) -> Self {
        Self {
            key: key.to_owned(),
            name: name.to_owned(),
            asset,
            attribution: attribution.to_owned(),
            cache: format!("imagery-{key}"),
            substitute: None,
            note: None,
            pictures: tuile_wgpu::Pictures::default(),
            depicts: None,
            same_as: None,
            provider: None,
        }
    }

    /// The same layer, published by `provider` (see
    /// [`ImageryChoice::provider`]).
    #[must_use]
    pub fn by(mut self, provider: &str) -> Self {
        self.provider = Some(provider.to_owned());
        self
    }

    /// The same layer, said to be the catalogue entry `id` by another
    /// route (see [`ImageryChoice::same_as`]).
    #[must_use]
    pub fn same_map_as(mut self, id: &str) -> Self {
        self.same_as = Some(id.to_owned());
        self
    }

    /// The same layer, its pictures what `pictures` says.
    #[must_use]
    pub fn with_pictures(mut self, pictures: tuile_wgpu::Pictures) -> Self {
        self.pictures = pictures;
        self
    }

    /// The same layer, its far tiles draped from `substitute`.
    #[must_use]
    pub fn with_substitute(mut self, substitute: SubstituteChoice) -> Self {
        self.substitute = Some(substitute);
        self
    }

    /// The fallback specification the session runs under while this layer
    /// is shown: none without a substitute.
    pub fn fallbacks(&self) -> tuile_core::budget::FallbackSpec {
        use tuile_core::budget::{FallbackRule, FallbackSpec, LayerId};
        match &self.substitute {
            Some(s) => FallbackSpec::one(
                FallbackRule::new(LayerId(0))
                    .with_gap(s.gap)
                    .with_hysteresis(s.hysteresis),
            ),
            None => FallbackSpec::none(),
        }
    }

    /// The substitute as a layer of its own: what resolving it takes.
    pub(crate) fn substitute_layer(&self) -> Option<ImageryChoice> {
        self.substitute.as_ref().map(|s| {
            ImageryChoice::new(&format!("{}-substitute", self.key), &self.name, s.asset, "")
                .cached_as(&s.cache)
        })
    }

    /// The same layer, stored under a namespace the host chooses — one that
    /// already holds its tiles, say.
    #[must_use]
    pub fn cached_as(mut self, namespace: &str) -> Self {
        namespace.clone_into(&mut self.cache);
        self
    }
}

/// A 3D Tiles tileset a host offers to draw over the globe: a switch in the
/// viewer's menu (off until the person turns it on), and on a phone's
/// settings page.
#[derive(Debug, Clone, PartialEq)]
pub struct TilesetChoice {
    /// What a person reads on the switch.
    pub name: String,
    /// The number [`Sources::tileset`] is asked for.
    pub asset: i64,
    /// The ground it is a whole surface over, by the corners of a rectangle,
    /// `[longitude, latitude]` in degrees in order round it: there the
    /// globe's own ground is not drawn while any of it is, and elsewhere the
    /// nearer of the two is seen. `None` leaves the ground whole and gives
    /// the tileset every pixel it draws, even behind a slope.
    pub footprint: Option<[[f64; 2]; 4]>,
}

impl TilesetChoice {
    pub fn new(name: &str, asset: i64) -> Self {
        Self {
            name: name.to_owned(),
            asset,
            footprint: None,
        }
    }
}

/// The three answers that make the application a host's own: see the module.
#[async_trait::async_trait]
pub trait ViewerHost: Send + Sync + 'static {
    /// Who the application is. Asked once, before anything else.
    fn identity(&self) -> Identity;

    /// The terrain the globe is built on.
    fn terrain(&self) -> TerrainChoice;

    /// The imagery layers on offer, in the order a person should meet them.
    /// The first is what a session opens on. Must not be empty.
    fn imagery(&self) -> Vec<ImageryChoice>;

    /// The 3D Tiles tilesets on offer over the globe, each a switch that is
    /// off until the person turns it on. None by default.
    fn tilesets(&self) -> Vec<TilesetChoice> {
        Vec::new()
    }

    /// The host's passes over the picture (`tuile_extension`), drawn in
    /// this order over the scene. A pass may read the distance to what the
    /// frame drew, except under WebGL2, which refuses it by name. None by
    /// default.
    fn extensions(&self) -> Vec<tuile_extension::Used> {
        Vec::new()
    }

    /// The surveys laid over [`Self::terrain`] where they reach: a region's
    /// finer relief, a national LiDAR survey's, each served in the tiles it
    /// holds and the terrain everywhere else. None by default.
    ///
    /// These are the ones a session **lays**. A host whose relief is a menu
    /// of its own answers with the survey the person chose — **one at a
    /// time** — and lists every relief it offers in
    /// [`Self::relief_listing`].
    fn surveys(&self) -> Vec<TerrainChoice> {
        Vec::new()
    }

    /// Every relief the host offers, chosen or not, as its Relief menu lists
    /// them: a world relief that stands in place of [`Self::terrain`]
    /// (`SurveyChoice::world`) as much as a survey laid over it
    /// ([`Self::surveys`]). **One of them is chosen at a time.** None by
    /// default: a host whose relief is fixed offers no choice and shows no
    /// menu.
    fn relief_listing(&self) -> Vec<SurveyChoice> {
        Vec::new()
    }

    /// Lays `chosen` from now on, of the reliefs [`Self::relief_listing`]
    /// offers: what the Relief menu asks for under a running session, before
    /// the globe is composed again around the answer ([`Self::terrain`],
    /// [`Self::surveys`], `crate::survey_terrain`).
    ///
    /// Nothing by default — a host whose relief is fixed has nothing to
    /// choose, and [`Self::terrain`] and [`Self::surveys`] go on answering
    /// as they always did. Called from the window's thread, never on the
    /// network's.
    fn lay_surveys(&self, _chosen: &crate::survey_terrain::SurveyTerrain) {}

    /// Finds the host's credentials and answers with its sources.
    ///
    /// Called once, on the session's async runtime, before the window exists.
    /// An error is a sentence for the person — "there is no key; put one
    /// here" — shown in a window when there is no terminal, and the session
    /// does not start. [`credential`] is the lookup this application's own
    /// binary uses, for a host that wants the same rules.
    async fn connect(&self) -> Result<Arc<dyn Sources>, String>;
}

/// There is no credential, and this is what to do about it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MissingCredential {
    /// The environment variable that was looked at.
    pub variable: String,
    /// The file it would otherwise be read from, when the machine has a
    /// place for one.
    pub file: Option<PathBuf>,
}

impl std::fmt::Display for MissingCredential {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "There is no access token for terrain and imagery. Open your \
             configuration file (a .tuile file) in the application, or export {} \
             before starting from a terminal",
            self.variable
        )?;
        match &self.file {
            Some(file) => write!(
                f,
                ", or put the token on a line of its own in this file, readable \
                 by you alone (chmod 600):\n\n{}",
                file.display()
            ),
            None => write!(f, "."),
        }
    }
}

impl std::error::Error for MissingCredential {}

/// A host's credential, by the rules of `crate::host`: the environment
/// variable `variable` first and always; otherwise the file `token` in the
/// application's support directory, which the person creates and owns.
///
/// The value is handed over and never logged; the log says only where it was
/// found.
pub fn credential(variable: &str) -> Result<String, MissingCredential> {
    credential_from(&host::Machine, variable)
}

/// The API address a configuration file set for the host's service, if
/// one did — the session's `--config`, else what the last file opened in
/// the application kept. Read afresh at each call, so a host that asks at
/// each connection takes an import at once.
#[cfg(not(target_arch = "wasm32"))]
pub fn configured_api() -> Option<url::Url> {
    crate::import::current_api(&identity().config_section, &host::Machine)
}

/// [`credential`], on a given machine — the one the tests are.
pub(crate) fn credential_from(
    machine: &dyn host::Host,
    variable: &str,
) -> Result<String, MissingCredential> {
    match host::token(machine, variable) {
        Ok((token, from)) => {
            tracing::info!("access token from {from:?}");
            Ok(token)
        }
        Err(missing) => Err(MissingCredential {
            variable: variable.to_owned(),
            file: missing.file,
        }),
    }
}

/// Reads an [`Identity`] override from the environment, for running the same
/// binary as a second, separate application — a test copy beside the one a
/// person is using. `TUILE_VIEWER_NAME`, `TUILE_VIEWER_IDENTIFIER` and
/// `TUILE_VIEWER_SCHEME` replace the three words that must differ for the two
/// not to share a support directory or steal each other's URLs; the bundler
/// writes them into a bundle it is asked to rename.
#[must_use]
pub fn renamed_by_environment(identity: Identity) -> Identity {
    renamed(identity, |name| host::Machine.var(name))
}

fn renamed(mut identity: Identity, var: impl Fn(&str) -> Option<String>) -> Identity {
    let var = |name: &str| var(name).filter(|v| !v.trim().is_empty());
    if let Some(name) = var("TUILE_VIEWER_NAME") {
        identity.name = name;
    }
    if let Some(identifier) = var("TUILE_VIEWER_IDENTIFIER") {
        identity.bundle_identifier = identifier;
    }
    if let Some(scheme) = var("TUILE_VIEWER_SCHEME") {
        identity.scheme = scheme;
    }
    identity
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A second copy of the application keeps to itself only if all three
    /// words change; an empty variable is an unfilled template, not a name.
    #[test]
    fn a_renamed_copy_takes_its_three_words_from_the_environment() {
        let said = |name: &str| match name {
            "TUILE_VIEWER_NAME" => Some("Tuile Test".to_owned()),
            "TUILE_VIEWER_IDENTIFIER" => Some("dev.lapoule.tuile.viewer.test".to_owned()),
            "TUILE_VIEWER_SCHEME" => Some("tuile-test".to_owned()),
            _ => None,
        };
        let copy = renamed(Identity::default(), said);
        assert_eq!(copy.name, "Tuile Test");
        assert_eq!(copy.bundle_identifier, "dev.lapoule.tuile.viewer.test");
        assert_eq!(copy.scheme, "tuile-test");
        assert_eq!(copy.executable, Identity::default().executable);

        let blank = renamed(Identity::default(), |_| Some("  ".to_owned()));
        assert_eq!(blank, Identity::default());
        assert_eq!(renamed(Identity::default(), |_| None), Identity::default());
    }

    /// The directories follow the name, so two applications never share a
    /// credential file or a journal.
    #[test]
    fn an_applications_files_carry_its_name() {
        let other = Identity {
            name: "Atlas".into(),
            ..Identity::default()
        };
        let (mine, theirs) = (Identity::default(), other);
        if let (Some(a), Some(b)) = (mine.credential_file(), theirs.credential_file()) {
            assert_ne!(a, b);
            assert!(
                b.to_string_lossy().to_lowercase().contains("atlas"),
                "{b:?}"
            );
            assert!(b.ends_with("token"));
        }
        if let (Some(a), Some(b)) = (mine.log_file(), theirs.log_file()) {
            assert_ne!(a, b);
        }
    }

    /// A layer is stored under its own key unless the host says otherwise.
    #[test]
    fn a_layer_is_stored_under_its_own_namespace() {
        let layer = ImageryChoice::new("aerial", "Aerial", 2, "©");
        assert_eq!(layer.cache, "imagery-aerial");
        assert_eq!(layer.clone().cached_as("old").cache, "old");
        assert_eq!(layer.asset, 2);
    }

    /// What a person without a credential is told names both places.
    #[test]
    fn a_missing_credential_says_where_to_put_one() {
        let said = MissingCredential {
            variable: "SOME_KEY".into(),
            file: Some("/somewhere/token".into()),
        }
        .to_string();
        assert!(
            said.contains("SOME_KEY") && said.contains("/somewhere/token"),
            "{said}"
        );
    }
}
