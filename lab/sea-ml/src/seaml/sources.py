# SPDX-License-Identifier: MIT OR Apache-2.0
# Copyright (c) lapoule.dev
"""Every label source the dataset may draw on, with its licence and the attribution it requires.

A source enters the training set only if ``trainable`` is true: commercial use allowed, training allowed, and no
share-alike clause that would reach the weights or a published layer. ``assert_trainable`` refuses a dataset
whose index names any other source; non-commercial sources may still be used to *evaluate*, never to train.

``licence_status`` is ``read`` when the licence was read on the official page (2026-12-20), ``reported`` when it
was seen only quoted, ``uncertain`` when sources disagree. An ``uncertain`` source is not trainable until read.
The imagery and the terrain are inputs, not labels: their use for training rests on the written authorisation the
project owner holds, recorded once in ``INPUTS``.
"""

from __future__ import annotations

from dataclasses import dataclass


@dataclass(frozen=True)
class Source:
    name: str
    role: str  # depth | kind | optics | ice | sea-state
    licence: str
    licence_status: str  # read | reported | uncertain
    commercial: bool
    share_alike: bool
    attribution: str
    url: str

    @property
    def trainable(self) -> bool:
        return self.commercial and not self.share_alike and self.licence_status != "uncertain"


SOURCES: dict[str, Source] = {
    s.name: s
    for s in (
        # depth
        Source(
            "gebco",
            "depth",
            "public domain (GEBCO terms of use)",
            "read",
            True,
            False,
            "GEBCO Compilation Group (2025) GEBCO 2025 Grid",
            "https://www.gebco.net/data-products/gridded-bathymetry",
        ),
        Source(
            "emodnet",
            "depth",
            "CC BY 4.0",
            "reported",
            True,
            False,
            "EMODnet Bathymetry Consortium, EMODnet DTM",
            "https://emodnet.ec.europa.eu/en/bathymetry",
        ),
        Source(
            "ibcso",
            "depth",
            "CC BY 4.0",
            "read",
            True,
            False,
            "IBCSO v2 (Dorschel et al. 2022)",
            "https://doi.pangaea.de/10.1594/PANGAEA.937574",
        ),
        Source(
            "ibcao",
            "depth",
            "OGL / CC BY (to confirm)",
            "uncertain",
            True,
            False,
            "IBCAO v5 (Jakobsson et al.)",
            "https://www.gebco.net/data-products/gridded-bathymetry-data/arctic-ocean",
        ),
        Source(
            "litto3d",
            "depth",
            "Licence Ouverte Etalab 2.0 (per record)",
            "reported",
            True,
            False,
            "Shom – IGN, Litto3D",
            "https://services.data.shom.fr",
        ),
        Source(
            "cudem",
            "depth",
            "US Government work",
            "reported",
            True,
            False,
            "NOAA NCEI CUDEM",
            "https://www.ncei.noaa.gov/products/coastal-elevation-models",
        ),
        Source(
            "coned",
            "depth",
            "US public domain",
            "reported",
            True,
            False,
            "USGS CoNED topobathymetric models",
            "https://www.usgs.gov/core-science-systems/eros/coned",
        ),
        Source(
            "swissbathy3d",
            "depth",
            "OGD swisstopo (open use, give the source)",
            "reported",
            True,
            False,
            "Source: Federal Office of Topography swisstopo",
            "https://opendata.swiss/en/dataset/swissbathy3d",
        ),
        Source(
            "atl24",
            "depth",
            "NASA open data",
            "reported",
            True,
            False,
            "NASA ICESat-2 ATL24 (NSIDC)",
            "https://nsidc.org/data/atl24",
        ),
        Source(
            "allen-coral",
            "depth",
            "CC BY 4.0 (maps and bathymetry; not the imagery mosaic)",
            "reported",
            True,
            False,
            "Allen Coral Atlas (2022), doi 10.5281/zenodo.3833242",
            "https://allencoralatlas.org",
        ),
        Source(
            "hydrolakes",
            "depth",
            "CC BY 4.0",
            "reported",
            True,
            False,
            "HydroLAKES (Messager et al. 2016)",
            "https://www.hydrosheds.org/hydrolakes",
        ),
        Source(
            "globathy",
            "depth",
            "CC0 or CC BY-NC 4.0 (records disagree)",
            "uncertain",
            False,
            False,
            "GLOBathy (Khazaei et al. 2022)",
            "https://doi.org/10.6084/m9.figshare.c.5243309",
        ),
        # kind
        Source(
            "jrc-gsw",
            "kind",
            "Copernicus: free, without restriction of use",
            "read",
            True,
            False,
            "Source: EC JRC/Google",
            "https://global-surface-water.appspot.com",
        ),
        Source(
            "worldcover",
            "kind",
            "CC BY 4.0",
            "reported",
            True,
            False,
            "© ESA WorldCover project / Contains modified Copernicus Sentinel data",
            "https://esa-worldcover.org",
        ),
        Source(
            "grwl",
            "kind",
            "CC BY 4.0",
            "reported",
            True,
            False,
            "GRWL (Allen & Pavelsky 2018)",
            "https://doi.org/10.5281/zenodo.1297434",
        ),
        Source(
            "osm",
            "kind",
            "ODbL 1.0",
            "read",
            True,
            True,
            "© OpenStreetMap contributors",
            "https://www.openstreetmap.org/copyright",
        ),
        # optics
        Source(
            "sentinel-2",
            "optics",
            "Copernicus Sentinel data: free, full and open",
            "reported",
            True,
            False,
            "Contains modified Copernicus Sentinel data",
            "https://dataspace.copernicus.eu",
        ),
        Source(
            "oc-cci",
            "optics",
            "ESA CCI data policy: free, no restriction of use",
            "reported",
            True,
            False,
            "ESA Ocean Colour CCI",
            "https://climate.esa.int/en/projects/ocean-colour/",
        ),
        Source(
            "magicbathynet",
            "depth",
            "CC BY-NC 4.0",
            "reported",
            False,
            False,
            "MagicBathyNet (Agrafiotis et al. 2024)",
            "https://zenodo.org/records/16753753",
        ),
        # ice
        Source(
            "osi-saf",
            "ice",
            "CC BY 4.0",
            "reported",
            True,
            False,
            "EUMETSAT OSI SAF",
            "https://osi-saf.eumetsat.int",
        ),
        Source(
            "cci-lakes-ice",
            "ice",
            "ESA CCI data policy",
            "reported",
            True,
            False,
            "ESA CCI Lakes",
            "https://climate.esa.int/en/projects/lakes/",
        ),
        # sea state (host inputs, recorded for attribution)
        Source(
            "era5",
            "sea-state",
            "CC BY 4.0 (since 2025-07-02)",
            "reported",
            True,
            False,
            "Contains modified Copernicus Climate Change Service information",
            "https://cds.climate.copernicus.eu",
        ),
        Source(
            "cmems",
            "sea-state",
            "Copernicus Marine licence (commercial use allowed)",
            "reported",
            True,
            False,
            "E.U. Copernicus Marine Service Information",
            "https://marine.copernicus.eu",
        ),
        Source(
            "open-meteo",
            "sea-state",
            "CC BY 4.0 (data)",
            "reported",
            True,
            False,
            "Weather data by Open-Meteo.com",
            "https://open-meteo.com",
        ),
    )
}

INPUTS = {
    "imagery-ion-asset-2": "aerial imagery through ion asset 2; ML use under the written authorisation the project "
    "owner holds",
    "terrain-ion-asset-1": "terrain heights and water mask through ion asset 1; ML use under the same authorisation",
}


class UntrainableSource(ValueError):
    pass


def assert_trainable(names: set[str]) -> None:
    """Refuse a training set drawing on any source that is unknown, non-commercial, share-alike or unread."""
    bad = sorted(n for n in names if n not in SOURCES or not SOURCES[n].trainable)
    if bad:
        raise UntrainableSource(f"not trainable: {', '.join(bad)}")


def attributions(names: set[str]) -> list[str]:
    """The attribution lines a set of sources requires, sorted, without duplicates."""
    return sorted({SOURCES[n].attribution for n in names})
