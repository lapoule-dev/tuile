// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The host, with a catalogue's layers beside its own (`--catalogue`).
//!
//! The catalogue is read once, when the application starts, from a file or
//! a URL. No server of ours is needed: every entry is drawn from its
//! source's own endpoint. A server built on `tuile-server` that serves the
//! catalogue document is one more URL to read it from, the same document in
//! both cases. An entry the catalogue refuses
//! is named in the log and left out; the rest loads. Credentials are read by
//! the names the entries give, from the environment — never from the
//! catalogue, never logged.
//!
//! The catalogue's **survey terrains** are the one kind of entry a session
//! does not take up on its own: they are laid over the globe only when the
//! person has turned them on ([`crate::survey_terrain`]). Off, none is
//! named here, so none is resolved and no request goes to its service — and
//! that holds of a survey switched off under a running session as much as of
//! one never switched on, because the globe is composed again from what
//! [`ViewerHost::surveys`] answers after [`ViewerHost::lay_surveys`]. The
//! rest of the catalogue — imagery, maps, overlays, 3D Tiles, the world's
//! own terrains — is listed as it always was.

use std::sync::Arc;

use tuile_catalogue::Catalogue;
use tuile_core::fetch::{Credential, TileFetcher};
use tuile_native_fetchers::NativeHttp;

use crate::built_in_sources::{with_built_in, BuiltIn};
use crate::catalogue::{CatalogueSources, Fetchers, HostToken, Provided};
use crate::embed::{Identity, ImageryChoice, Sources, SurveyChoice, TerrainChoice, ViewerHost};
use crate::survey_terrain::SurveyTerrain;

pub(crate) struct Catalogued {
    inner: Arc<dyn ViewerHost>,
    catalogue: Catalogue,
    /// Which of the catalogue's survey terrains are laid over the globe
    /// ([`crate::survey_terrain`]): off — as a session comes — none is
    /// named, so none is resolved and none is ever asked for.
    ///
    /// Live, because the Relief menu is: chosen under a running session it
    /// is set here and the globe composed again from what [`Self::surveys`]
    /// then answers ([`ViewerHost::lay_surveys`]).
    survey_terrain: std::sync::RwLock<SurveyTerrain>,
    /// How far a tile's mesh may depart from the grid its source samples
    /// ([`crate::ground_mesh`]): the tile's own geometric error, measured,
    /// as a session comes.
    simplify: tuile_terrain::Simplification,
}

impl Catalogued {
    /// The surveys chosen right now. A writer never panics holding the
    /// lock, so a poisoned one is read as it stands.
    fn chosen(&self) -> SurveyTerrain {
        self.survey_terrain
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

impl Catalogued {
    /// `inner` with the catalogue at `at` laid over the built-in sources
    /// beside it ([`crate::built_in_sources`]), and under both what the
    /// connector last listed of the account (`super::listed`), which it
    /// lists again in the background; `inner` itself when there is none. A catalogue that cannot be read is said on stderr and
    /// left out: the built-in sources and the host's own layers are still a
    /// globe.
    pub(crate) fn wrap(
        inner: Arc<dyn ViewerHost>,
        at: Option<&str>,
        built_in: BuiltIn,
        survey_terrain: SurveyTerrain,
        simplify: tuile_terrain::Simplification,
    ) -> Arc<dyn ViewerHost> {
        let given = at.and_then(|at| {
            read(at)
                .map_err(|why| eprintln!("the catalogue {at}: {why}"))
                .ok()
        });
        let identity = inner.identity();
        let at = super::listed::kept_at(&tuile_storage_foyer::default_cache_dir(), &identity);
        let listed = super::listed::kept(&at);
        super::listed::refresh(at, &identity);
        let catalogue = match (with_built_in(given, built_in), listed) {
            (Some(written), Some(listed)) => Some(written.over_listed(&listed)),
            (written, listed) => written.or(listed),
        };
        match catalogue {
            Some(catalogue) => Arc::new(Self {
                inner,
                catalogue,
                survey_terrain: std::sync::RwLock::new(survey_terrain),
                simplify,
            }),
            None => inner,
        }
    }
}

/// The catalogue at `at`, a URL or a path; its refusals logged by entry and
/// field.
fn read(at: &str) -> Result<Catalogue, String> {
    let bytes = match url::Url::parse(at) {
        Ok(url) if url.scheme() != "file" => fetch(url)?,
        Ok(url) => std::fs::read(url.to_file_path().map_err(|()| "not a path".to_owned())?)
            .map_err(|e| e.to_string())?,
        Err(_) => std::fs::read(at).map_err(|e| e.to_string())?,
    };
    let loaded = Catalogue::read(&bytes).map_err(|e| e.to_string())?;
    for refusal in &loaded.refusals {
        tracing::warn!("catalogue entry refused: {refusal}");
    }
    let revision = loaded.catalogue.revision();
    tracing::info!(
        version = revision.version.as_deref().unwrap_or("-"),
        digest = %revision.digest,
        sources = loaded.catalogue.sources().len(),
        "catalogue read"
    );
    Ok(loaded.catalogue)
}

/// The document at `url`, on a runtime of its own: the application's is not
/// up yet.
fn fetch(url: url::Url) -> Result<Vec<u8>, String> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?;
    runtime.block_on(async move {
        let http = NativeHttp::shared().await.map_err(|e| e.to_string())?;
        let fetched = http.fetch(&url).await;
        // Closed before the application opens the same directory.
        if let Err(why) = http.close().await {
            tracing::warn!("the HTTP cache did not close: {why}");
        }
        fetched.map(|b| b.to_vec()).map_err(|e| e.to_string())
    })
}

/// A credential, by its name: the environment variable of that name — or,
/// for the very name the host reads its own token under, wherever the host
/// looks for it (its configuration file, the system's secure storage, its
/// token file). The host's token is never handed to an entry naming any
/// other name.
pub(crate) fn provided(name: &str, host: &Identity) -> Option<String> {
    use crate::host::Host as _;
    let from_environment = crate::host::Machine
        .var(name)
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty());
    from_environment.or_else(|| {
        let host = &host.credential_variable;
        (!host.is_empty() && host == name)
            .then(|| crate::host::token(&crate::host::Machine, name).ok())
            .flatten()
            .map(|(token, _)| token)
    })
}

/// Whether the host has its own credential, the one the asset service
/// answers to: looked up where the host looks, its value never read out.
fn host_token(identity: &Identity) -> HostToken {
    if identity.credential_variable.is_empty() {
        return HostToken::Missing("an asset service".to_owned());
    }
    match crate::host::token(&crate::host::Machine, &identity.credential_variable) {
        Ok(_) => HostToken::Provided,
        Err(_) => HostToken::Missing(identity.credential_variable.clone()),
    }
}

/// The API address a connector is asked at: the one the host's
/// configuration file set, when the host reads its token under the
/// connector's name; the service's own otherwise.
pub(crate) fn api_for(host: &Identity) -> Option<url::Url> {
    (host.credential_variable == tuile_cesium_ion::TOKEN_VARIABLE)
        .then(|| crate::import::current_api(&host.config_section, &crate::host::Machine))
        .flatten()
}

struct NativeFetchers {
    http: Arc<NativeHttp>,
    host: Identity,
}

impl Fetchers for NativeFetchers {
    fn plain(&self) -> Arc<dyn TileFetcher> {
        Arc::clone(&self.http) as Arc<dyn TileFetcher>
    }

    fn with(&self, credential: Credential) -> Arc<dyn TileFetcher> {
        Arc::new(self.http.with_credential(credential))
    }

    fn credential(&self, name: &str) -> Option<String> {
        provided(name, &self.host)
    }

    fn connector(&self, name: &str, token: String) -> Option<Arc<dyn Sources>> {
        (name == tuile_cesium_ion::CONNECTOR).then(|| {
            let sources = tuile_cesium_ion::IonSources::new(
                Arc::clone(&self.http),
                Arc::clone(&self.http),
                token,
            );
            Arc::new(match api_for(&self.host) {
                Some(api) => sources.with_api_base(api),
                None => sources,
            }) as Arc<dyn Sources>
        })
    }
}

impl Catalogued {
    /// Calls `read` with what the host provides, for an entry to be drawn
    /// or to be listed greyed: the one answer the Relief menu, the imagery
    /// and the tilesets all read.
    fn with_provided<T>(&self, read: impl FnOnce(&Provided<'_>) -> T) -> T {
        let identity = self.inner.identity();
        let named = |name: &str| provided(name, &identity).is_some();
        read(&Provided {
            named: &named,
            host: host_token(&identity),
        })
    }
}

#[async_trait::async_trait]
impl ViewerHost for Catalogued {
    fn identity(&self) -> Identity {
        self.inner.identity()
    }

    /// The relief the globe stands on: the world relief chosen, where one
    /// is, else the host's own — which is also what a chosen survey is laid
    /// over, so there is never a hole where the survey does not reach.
    fn terrain(&self) -> TerrainChoice {
        let chosen = self.chosen();
        self.with_provided(|provided| {
            crate::catalogue::world_relief(&self.catalogue, provided, &chosen)
        })
        .unwrap_or_else(|| self.inner.terrain())
    }

    fn surveys(&self) -> Vec<TerrainChoice> {
        let chosen = self.chosen();
        let mut surveys = self.inner.surveys();
        surveys.extend(self.with_provided(|provided| {
            crate::catalogue::surveys(&self.catalogue, provided, &chosen)
        }));
        surveys
    }

    fn lay_surveys(&self, chosen: &SurveyTerrain) {
        *self
            .survey_terrain
            .write()
            .unwrap_or_else(|e| e.into_inner()) = chosen.clone();
    }

    fn relief_listing(&self) -> Vec<SurveyChoice> {
        let mut listed = self.inner.relief_listing();
        listed.extend(self.with_provided(|provided| {
            let mut mine = crate::catalogue::world_listing(&self.catalogue, provided);
            mine.extend(crate::catalogue::survey_listing(&self.catalogue, provided));
            mine
        }));
        listed
    }

    fn imagery(&self) -> Vec<ImageryChoice> {
        crate::catalogue::listed(
            self.inner.imagery(),
            &self.catalogue,
            &Provided {
                named: &|name| provided(name, &self.inner.identity()).is_some(),
                host: host_token(&self.inner.identity()),
            },
        )
    }

    fn tilesets(&self) -> Vec<crate::embed::TilesetChoice> {
        let mut tilesets = self.inner.tilesets();
        tilesets.extend(crate::catalogue::tilesets(
            &self.catalogue,
            &Provided {
                named: &|name| provided(name, &self.inner.identity()).is_some(),
                host: host_token(&self.inner.identity()),
            },
        ));
        tilesets
    }

    async fn connect(&self) -> Result<Arc<dyn Sources>, String> {
        let base = self.inner.imagery().first().map(|layer| layer.asset);
        // The host's failure is kept, not dropped: the catalogue's entries
        // still draw without the host, and asking the host for its own
        // terrain or layer answers with the host's reason.
        let inner = self.inner.connect().await;
        let http = Arc::new(NativeHttp::shared().await.map_err(|e| e.to_string())?);
        Ok(Arc::new(CatalogueSources {
            inner,
            catalogue: self.catalogue.clone(),
            base,
            fetchers: Arc::new(NativeFetchers {
                http,
                host: self.inner.identity(),
            }),
            simplify: self.simplify,
        }))
    }
}
