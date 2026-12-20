# SPDX-License-Identifier: MIT OR Apache-2.0
# Copyright (c) lapoule.dev
"""The reference sites: where every kind of water, at every latitude, is looked at before and after.

Each site is a point on the water (or on the shore of it) chosen for what it shows. The coordinates are
approximate, to about a kilometre: ``check_sites`` (``python -m seaml.check_sites``) measures the water share of
the footprint tile around each one through the terrain's water mask and reports any site whose footprint holds
too little water to be a reference. A site is corrected by moving its point, never by loosening the check.

``kind`` is the water kind the model must output there (the classes of the output contract); ``labels`` names
the label sources expected to cover the site, so that a site without depth or kind truth is visible at once.
"""

from __future__ import annotations

from dataclasses import dataclass

KINDS = ("ocean", "reef-lagoon", "lake", "river", "turbid", "ice")


@dataclass(frozen=True)
class Site:
    name: str
    lon: float
    lat: float
    kind: str
    biome: str
    labels: tuple[str, ...]
    note: str = ""

    @property
    def latitude_band(self) -> int:
        """The 15-degree band the site sits in, -6..5 (south to north)."""
        return int((self.lat + 90.0) // 15.0) - 6


SITES: tuple[Site, ...] = (
    # --- tropical reefs and lagoons -------------------------------------------------------------------------
    Site(
        "mauritius-le-morne",
        57.31,
        -20.45,
        "reef-lagoon",
        "tropical",
        ("gebco", "allen-coral", "atl24"),
        "lagoon seam and the 0.3 m reading of the hand rule; a known film of the region",
    ),
    Site("mauritius-blue-bay", 57.715, -20.445, "reef-lagoon", "tropical", ("gebco", "allen-coral", "atl24")),
    Site("maldives-north-male", 73.53, 4.19, "reef-lagoon", "tropical", ("gebco", "allen-coral", "atl24")),
    Site("gbr-whitehaven", 149.04, -20.28, "reef-lagoon", "tropical", ("gebco", "allen-coral", "atl24")),
    Site("bora-bora", -151.74, -16.50, "reef-lagoon", "tropical", ("gebco", "allen-coral", "atl24")),
    Site(
        "florida-keys-looe",
        -81.3647,
        24.667,
        "reef-lagoon",
        "subtropical",
        ("cudem", "allen-coral", "atl24"),
        "lidar bathymetry",
    ),
    Site("red-sea-hurghada", 33.85, 27.20, "reef-lagoon", "arid", ("gebco", "allen-coral", "atl24")),
    Site(
        "new-caledonia-lagoon", 166.45, -22.30, "reef-lagoon", "tropical", ("gebco", "allen-coral", "atl24")
    ),
    Site(
        "belize-barrier-reef", -87.8247, 17.3297, "reef-lagoon", "tropical", ("gebco", "allen-coral", "atl24")
    ),
    Site("oahu-kaneohe-bay", -157.80, 21.45, "reef-lagoon", "tropical", ("cudem", "allen-coral", "atl24")),
    # --- temperate and open coasts --------------------------------------------------------------------------
    Site(
        "brittany-crozon",
        -4.5044,
        48.21,
        "ocean",
        "temperate",
        ("emodnet", "litto3d", "jrc-gsw"),
        "lidar bathymetry (Litto3D)",
    ),
    Site(
        "nice-baie-des-anges",
        7.27,
        43.68,
        "ocean",
        "mediterranean",
        ("emodnet", "litto3d", "jrc-gsw"),
        "steep shelf: deep water a few hundred metres out",
    ),
    Site("corsica-bonifacio", 9.17, 41.38, "ocean", "mediterranean", ("emodnet", "litto3d", "jrc-gsw")),
    Site(
        "norway-geirangerfjord",
        7.10,
        62.10,
        "ocean",
        "boreal",
        ("emodnet", "jrc-gsw"),
        "fjord, dark deep water",
    ),
    Site("scotland-skye", -6.0864, 57.3147, "ocean", "temperate", ("emodnet", "jrc-gsw")),
    Site(
        "portugal-nazare", -9.08, 39.60, "ocean", "temperate", ("emodnet", "jrc-gsw"), "heavy swell, canyon"
    ),
    Site("california-big-sur", -121.8384, 36.262, "ocean", "temperate", ("cudem", "coned", "jrc-gsw")),
    Site("cape-point", 18.48, -34.35, "ocean", "temperate", ("gebco", "jrc-gsw")),
    Site(
        "nz-abel-tasman",
        173.0347,
        -40.8637,
        "ocean",
        "temperate",
        ("gebco", "jrc-gsw"),
        "golden sand, clear water",
    ),
    Site("chile-valparaiso", -71.63, -33.03, "ocean", "temperate", ("gebco", "jrc-gsw")),
    Site(
        "azores-faial", -28.63, 38.53, "ocean", "oceanic", ("emodnet", "jrc-gsw"), "open ocean at the shore"
    ),
    Site(
        "biscay-shelf-edge",
        -6.00,
        45.50,
        "ocean",
        "oceanic",
        ("emodnet",),
        "offshore: tests what the imagery holds out at sea",
    ),
    # --- turbid waters and estuaries ------------------------------------------------------------------------
    Site("wadden-ameland", 5.8228, 53.3702, "turbid", "temperate", ("emodnet", "jrc-gsw"), "tidal flats"),
    Site("gironde-estuary", -0.95, 45.45, "turbid", "temperate", ("emodnet", "litto3d", "jrc-gsw")),
    Site("amazon-mouth-macapa", -51.05, 0.03, "turbid", "tropical", ("gebco", "jrc-gsw", "grwl")),
    Site("rio-de-la-plata", -57.8979, -34.8318, "turbid", "subtropical", ("gebco", "jrc-gsw")),
    Site("sundarbans", 89.20, 21.90, "turbid", "tropical", ("gebco", "jrc-gsw", "grwl")),
    # --- lakes ----------------------------------------------------------------------------------------------
    Site(
        "leman-lavaux",
        6.70,
        46.47,
        "lake",
        "alpine",
        ("swissbathy3d", "hydrolakes", "jrc-gsw"),
        "the reference lake; swissBATHY3D covers its Swiss part",
    ),
    Site("lac-d-annecy", 6.17, 45.85, "lake", "alpine", ("hydrolakes", "jrc-gsw")),
    Site(
        "lake-tahoe", -119.9487, 39.0448, "lake", "alpine", ("hydrolakes", "jrc-gsw"), "very clear, very deep"
    ),
    Site("lake-titicaca", -69.4995, -15.9825, "lake", "altiplano", ("hydrolakes", "jrc-gsw")),
    Site(
        "lake-baikal-listvyanka",
        104.87,
        51.85,
        "lake",
        "boreal",
        ("hydrolakes", "jrc-gsw", "cci-lakes-ice"),
        "frozen in winter",
    ),
    Site(
        "lake-victoria-entebbe", 32.45, 0.05, "lake", "tropical", ("hydrolakes", "jrc-gsw"), "turbid, green"
    ),
    Site(
        "lake-michigan-sleeping-bear", -86.05, 44.88, "lake", "temperate", ("hydrolakes", "cudem", "jrc-gsw")
    ),
    # --- rivers ---------------------------------------------------------------------------------------------
    Site("rhone-avignon", 4.80, 43.95, "river", "mediterranean", ("grwl", "jrc-gsw")),
    Site("loire-saumur", -0.07, 47.26, "river", "temperate", ("grwl", "jrc-gsw"), "sandbanks"),
    Site(
        "amazon-meeting-of-waters",
        -59.90,
        -3.13,
        "river",
        "tropical",
        ("grwl", "jrc-gsw"),
        "black and white water side by side",
    ),
    Site("mississippi-new-orleans", -90.07, 29.95, "river", "subtropical", ("grwl", "jrc-gsw")),
    Site("danube-budapest", 19.05, 47.50, "river", "temperate", ("grwl", "jrc-gsw")),
    # --- polar waters and ice -------------------------------------------------------------------------------
    Site("svalbard-isfjorden", 15.5786, 78.2469, "ice", "polar", ("ibcao", "osi-saf", "jrc-gsw")),
    Site(
        "greenland-ilulissat", -51.0864, 69.2016, "ice", "polar", ("ibcao", "osi-saf", "jrc-gsw"), "icebergs"
    ),
    Site("antarctic-paradise-harbour", -62.87, -64.83, "ice", "polar", ("ibcso", "osi-saf")),
    Site(
        "bothnian-bay-oulu",
        25.40,
        65.02,
        "ice",
        "boreal",
        ("emodnet", "osi-saf", "jrc-gsw"),
        "brackish, frozen in winter",
    ),
    Site("iceland-jokulsarlon", -16.20, 64.05, "ice", "polar", ("jrc-gsw",), "glacial lagoon with ice"),
)


def by_name(name: str) -> Site:
    for s in SITES:
        if s.name == name:
            return s
    raise KeyError(name)


def coverage() -> dict[str, int]:
    """How many sites each kind has."""
    out = {k: 0 for k in KINDS}
    for s in SITES:
        out[s.kind] += 1
    return out
