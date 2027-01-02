// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! A tile URL template, read once: where a tile server puts the level, the
//! column and the row of the tile it is asked for, and how it writes them.
//!
//! Tile servers agree on the idea and differ on every detail. Each detail is
//! a word of the template or a property of [`TileTemplate`], and nothing is
//! guessed:
//!
//! | In the template | Means |
//! |---|---|
//! | `{z}`, `{zoom}`, `{TileMatrix}` | the level, written as [`LevelFormat`] says |
//! | `{x}`, `{TileCol}` | the column, from the west edge |
//! | `{y}`, `{TileRow}` | the row, from the **north** edge |
//! | `{-y}`, `{reverseY}` | the row, from the **south** edge (the Tile Map Service convention) |
//! | `{q}`, `{quadkey}` | the level, column and row interleaved as a quadtree key |
//! | `{s}` | one of [`TileTemplate::with_subdomains`], spread by tile |
//! | `{switch:a,b,c}` | one of `a`, `b` or `c`, spread by tile |
//! | `{bbox}` | the tile's extent in its grid's coordinates (metres on web-mercator, degrees on the geographic grid), in the [`AxisOrder`] the server reads |
//! | `{width}`, `{height}` | the tile's size in pixels |
//! | `{proj}` | the grid's EPSG code: `EPSG:3857` or `EPSG:4326` |
//! | `{Name}`, any other | the named parameter `Name` ([`TileTemplate::with_param`]) |
//!
//! The order of the words is the server's: `…/{z}/{y}/{x}` (row before
//! column) is as good as `…/{z}/{x}/{y}`.
//!
//! A template that names only `{z}`, `{x}` and `{y}` means exactly what it
//! always has: those three replaced by decimal numbers, every other character
//! left as it is. A word that is not filled in — a named parameter with no
//! value, `{s}` with no subdomains — is left in the URL as written, as it
//! always was, and [`TileTemplate::check`] refuses it by its name, which is
//! what a source being configured is held to.

use std::collections::BTreeMap;

use crate::geo::WGS84_A;
use crate::raster::{ImageryCoord, Projection, TilingScheme};

/// How a tile server writes a level in its URLs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LevelFormat {
    /// `0`, `1` … `19`: the usual.
    #[default]
    Decimal,
    /// `00`, `01` … `19` for two digits: some map services number their tile
    /// matrices so. Wider levels are written in full.
    ZeroPadded { digits: u8 },
}

impl LevelFormat {
    fn write(self, level: u32) -> String {
        match self {
            Self::Decimal => level.to_string(),
            Self::ZeroPadded { digits } => format!("{level:0width$}", width = usize::from(digits)),
        }
    }
}

/// The order a server reads the coordinates of a box in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AxisOrder {
    /// `min east, min north, max east, max north`: longitude (or x) first.
    #[default]
    EastNorth,
    /// `min north, min east, max north, max east`: latitude first, as a map
    /// service of version 1.3.0 reads geographic coordinates.
    NorthEast,
}

/// One word of a template.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Piece {
    /// Text, kept as written.
    Text(String),
    Level,
    Column,
    /// The row counted from the north edge.
    Row,
    /// The row counted from the south edge.
    RowFromSouth,
    Quadkey,
    /// The tile's extent in its grid's coordinates.
    BBox,
    /// The tile's width and height in pixels.
    Width,
    Height,
    /// The grid's EPSG code.
    Proj,
    /// `{s}`: a subdomain of the template's list.
    Subdomain,
    /// `{switch:…}`: a subdomain of its own list.
    Switch(Vec<String>),
    /// Any other name: a parameter the source fills in.
    Param(String),
}

impl Piece {
    /// The word between braces, as written.
    fn of(word: &str) -> Self {
        match word {
            "z" | "zoom" | "TileMatrix" => Self::Level,
            "x" | "TileCol" => Self::Column,
            "y" | "TileRow" => Self::Row,
            "-y" | "reverseY" => Self::RowFromSouth,
            "q" | "quadkey" => Self::Quadkey,
            "s" => Self::Subdomain,
            "bbox" => Self::BBox,
            "width" => Self::Width,
            "height" => Self::Height,
            "proj" => Self::Proj,
            _ => match word.strip_prefix("switch:") {
                Some(list) => Self::Switch(list.split(',').map(str::to_owned).collect()),
                None => Self::Param(word.to_owned()),
            },
        }
    }

    /// Which axis of the tile this word tells, if any.
    fn tells(&self) -> Tells {
        match self {
            Self::Level => Tells::LEVEL,
            Self::Column => Tells::COLUMN,
            Self::Row | Self::RowFromSouth => Tells::ROW,
            Self::Quadkey | Self::BBox => Tells::ALL,
            _ => Tells::NONE,
        }
    }
}

/// The axes a template's words tell between them: level, column, row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Tells(bool, bool, bool);

impl Tells {
    const NONE: Self = Self(false, false, false);
    const LEVEL: Self = Self(true, false, false);
    const COLUMN: Self = Self(false, true, false);
    const ROW: Self = Self(false, false, true);
    const ALL: Self = Self(true, true, true);

    fn and(self, other: Self) -> Self {
        Self(self.0 || other.0, self.1 || other.1, self.2 || other.2)
    }
}

/// A tile URL template: see the module.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TileTemplate {
    text: String,
    pieces: Vec<Piece>,
    level: LevelFormat,
    subdomains: Vec<String>,
    params: BTreeMap<String, String>,
    axes: AxisOrder,
}

impl TileTemplate {
    /// `text` read into its words. Never fails: a brace that is not closed
    /// is text, and a word that is not filled in is checked by
    /// [`Self::check`].
    pub fn parse(text: &str) -> Self {
        Self {
            text: text.to_owned(),
            pieces: pieces(text),
            level: LevelFormat::Decimal,
            subdomains: Vec::new(),
            params: BTreeMap::new(),
            axes: AxisOrder::EastNorth,
        }
    }

    /// The template as written.
    pub fn as_str(&self) -> &str {
        &self.text
    }

    /// The same template, its levels written as `format` says.
    #[must_use]
    pub fn with_level_format(mut self, format: LevelFormat) -> Self {
        self.level = format;
        self
    }

    /// The same template, `{bbox}` written in `axes` order.
    #[must_use]
    pub fn with_axis_order(mut self, axes: AxisOrder) -> Self {
        self.axes = axes;
        self
    }

    /// The same template, `{s}` filled from `subdomains`.
    #[must_use]
    pub fn with_subdomains<S: Into<String>>(
        mut self,
        subdomains: impl IntoIterator<Item = S>,
    ) -> Self {
        self.subdomains = subdomains.into_iter().map(Into::into).collect();
        self
    }

    /// The same template, `{name}` filled with `value`.
    #[must_use]
    pub fn with_param(mut self, name: &str, value: &str) -> Self {
        self.params.insert(name.to_owned(), value.to_owned());
        self
    }

    /// The named parameters the template has words for, in the order they
    /// are written, filled or not.
    pub fn param_names(&self) -> Vec<&str> {
        self.pieces
            .iter()
            .filter_map(|p| match p {
                Piece::Param(name) => Some(name.as_str()),
                _ => None,
            })
            .collect()
    }

    /// Whether the template tells every tile apart once filled in: a level,
    /// a column and a row (or a quadkey, which is all three), every named
    /// parameter given, subdomains to fill `{s}` with, and an absolute URL
    /// as a result. Otherwise the sentence that says what is missing, `what`
    /// naming the template.
    pub fn check(&self, what: &str) -> Result<(), String> {
        let tells = self
            .pieces
            .iter()
            .fold(Tells::NONE, |acc, p| acc.and(p.tells()));
        let text = &self.text;
        for (told, axis) in [(tells.0, "level"), (tells.1, "column"), (tells.2, "row")] {
            if !told {
                return Err(format!(
                    "{what} {text:?} names no {axis}: a template names {{z}}, {{x}} and {{y}} \
                     (or {{quadkey}})"
                ));
            }
        }
        for piece in &self.pieces {
            self.check_filled(what, piece)?;
        }
        let probe = self.url(
            ImageryCoord {
                level: 0,
                x: 0,
                y: 0,
            },
            &TilingScheme::web_mercator(),
        );
        url::Url::parse(probe.trim())
            .map(|_| ())
            .map_err(|e| format!("{what} {probe:?} is not a URL: {e}"))
    }

    fn check_filled(&self, what: &str, piece: &Piece) -> Result<(), String> {
        let text = &self.text;
        match piece {
            Piece::Param(name) if !self.params.contains_key(name) => Err(format!(
                "{what} {text:?} names the parameter {{{name}}} and no value is given for it"
            )),
            Piece::Subdomain if self.subdomains.is_empty() => Err(format!(
                "{what} {text:?} names {{s}} and no subdomains are given"
            )),
            Piece::Switch(list) if list.iter().any(|s| s.is_empty()) => Err(format!(
                "{what} {text:?} has an empty choice in its {{switch:…}}"
            )),
            _ => Ok(()),
        }
    }

    /// The URL of tile `c` of `scheme`, as text: every word filled in, the
    /// rest as written.
    pub fn url(&self, c: ImageryCoord, scheme: &TilingScheme) -> String {
        let rows = scheme.tiles_at(c.level).1;
        let mut out = String::with_capacity(self.text.len() + 16);
        for piece in &self.pieces {
            match piece {
                Piece::Text(text) => out.push_str(text),
                Piece::Level => out.push_str(&self.level.write(c.level)),
                Piece::Column => out.push_str(&c.x.to_string()),
                Piece::Row => out.push_str(&c.y.to_string()),
                Piece::RowFromSouth => {
                    out.push_str(&rows.saturating_sub(1).saturating_sub(c.y).to_string());
                }
                Piece::Quadkey => out.push_str(&quadkey(c)),
                Piece::BBox => out.push_str(&bbox(c, scheme, self.axes)),
                Piece::Width | Piece::Height => out.push_str(&scheme.tile_size.to_string()),
                Piece::Proj => out.push_str(epsg(scheme.projection)),
                Piece::Subdomain => out.push_str(spread(&self.subdomains, c).unwrap_or("{s}")),
                Piece::Switch(list) => out.push_str(spread(list, c).unwrap_or_default()),
                Piece::Param(name) => match self.params.get(name) {
                    Some(value) => out.push_str(value),
                    None => {
                        out.push('{');
                        out.push_str(name);
                        out.push('}');
                    }
                },
            }
        }
        out
    }
}

/// `text` cut into its words: what is between a `{` and the next `}` with
/// no `{` or `/` in between is a word, everything else is text.
fn pieces(text: &str) -> Vec<Piece> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(open) = rest.find('{') {
        let after = &rest[open + 1..];
        let close = after
            .find(['{', '}', '/'])
            .filter(|&i| after.as_bytes()[i] == b'}' && i > 0);
        let Some(close) = close else {
            push_text(&mut out, &rest[..=open]);
            rest = after;
            continue;
        };
        push_text(&mut out, &rest[..open]);
        out.push(Piece::of(&after[..close]));
        rest = &after[close + 1..];
    }
    push_text(&mut out, rest);
    out
}

fn push_text(out: &mut Vec<Piece>, text: &str) {
    if text.is_empty() {
        return;
    }
    match out.last_mut() {
        Some(Piece::Text(last)) => last.push_str(text),
        _ => out.push(Piece::Text(text.to_owned())),
    }
}

/// The EPSG code of a grid's projection.
pub fn epsg(projection: Projection) -> &'static str {
    match projection {
        Projection::WebMercator => "EPSG:3857",
        Projection::Geographic => "EPSG:4326",
    }
}

/// Tile `c`'s extent in its grid's coordinates — metres of EPSG:3857, or
/// degrees of EPSG:4326 — written as `axes` says.
fn bbox(c: ImageryCoord, scheme: &TilingScheme, axes: AxisOrder) -> String {
    let (x0, y0, x1, y1) = scheme.tile_extent(c);
    // Normalized x grows east, y grows south: the box's south edge is y1.
    let (west, south, east, north) = match scheme.projection {
        Projection::WebMercator => {
            let half = std::f64::consts::PI * WGS84_A;
            let x = |n: f64| (2.0 * n - 1.0) * half;
            let y = |n: f64| (1.0 - 2.0 * n) * half;
            (x(x0), y(y1), x(x1), y(y0))
        }
        Projection::Geographic => (
            x0 * 360.0 - 180.0,
            90.0 - y1 * 180.0,
            x1 * 360.0 - 180.0,
            90.0 - y0 * 180.0,
        ),
    };
    match axes {
        AxisOrder::EastNorth => format!("{west},{south},{east},{north}"),
        AxisOrder::NorthEast => format!("{south},{west},{north},{east}"),
    }
}

/// One of `list` for tile `c`, the same for the same tile every time — a
/// store and a browser's cache see one URL per tile — and spread over the
/// list between neighbours.
fn spread(list: &[String], c: ImageryCoord) -> Option<&str> {
    if list.is_empty() {
        return None;
    }
    let index = (c.x.wrapping_add(c.y) % list.len() as u64) as usize;
    list.get(index).map(String::as_str)
}

/// The quadtree key of `c`: one digit a level, from level 1 down, each the
/// column's bit plus twice the row's (row 0 at the north edge). Empty at
/// level 0.
pub fn quadkey(c: ImageryCoord) -> String {
    (1..=c.level)
        .rev()
        .map(|i| {
            let mask = 1u64 << ((i - 1).min(63));
            let digit = u8::from(c.x & mask != 0) + 2 * u8::from(c.y & mask != 0);
            char::from(b'0' + digit)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(level: u32, x: u64, y: u64) -> ImageryCoord {
        ImageryCoord { level, x, y }
    }

    fn mercator() -> TilingScheme {
        TilingScheme::web_mercator()
    }

    /// A template of `{z}`, `{x}` and `{y}` means what it meant before the
    /// template had words of its own: the three replaced, everything else
    /// — a brace that closes nothing, a word nobody fills — as written.
    #[test]
    fn an_old_template_keeps_its_meaning() {
        let cases = [
            "https://tiles.example/{z}/{x}/{y}.png",
            "https://tiles.example/wmts?TILEMATRIX={z}&TILEROW={y}&TILECOL={x}&FORMAT=image/jpeg",
            "https://tiles.example/{z}/{x}/{y}.png?v={unfilled}",
            "https://tiles.example/{z}/{x}/{y}.png?a={&b=}",
            "file:///tmp/{z}/{x}/{y}",
        ];
        for text in cases {
            let template = TileTemplate::parse(text);
            for c in [at(0, 0, 0), at(3, 5, 7), at(19, 263_008, 193_067)] {
                let old = text
                    .replace("{z}", &c.level.to_string())
                    .replace("{x}", &c.x.to_string())
                    .replace("{y}", &c.y.to_string());
                assert_eq!(template.url(c, &mercator()), old, "{text}");
            }
        }
    }

    /// The map-service words name the same three numbers.
    #[test]
    fn the_map_service_words_are_the_level_the_column_and_the_row() {
        let template = TileTemplate::parse(
            "https://tiles.example/1.0.0/layer/default/{TileMatrix}/{TileRow}/{TileCol}.png",
        );
        assert_eq!(
            template.url(at(12, 2_130, 1_445), &mercator()),
            "https://tiles.example/1.0.0/layer/default/12/1445/2130.png"
        );
        let zoom = TileTemplate::parse("https://tiles.example/{zoom}/{x}/{y}");
        assert_eq!(
            zoom.url(at(4, 1, 2), &mercator()),
            "https://tiles.example/4/1/2"
        );
    }

    /// The row before the column, as some tile services address them.
    #[test]
    fn the_row_may_come_before_the_column() {
        let template = TileTemplate::parse("https://maps.example/rest/tile/{z}/{y}/{x}");
        assert_eq!(
            template.url(at(10, 530, 360), &mercator()),
            "https://maps.example/rest/tile/10/360/530"
        );
        assert_eq!(template.check("t"), Ok(()));
    }

    /// Two-digit levels: `05` at level 5, `18` at 18, a wider level in full.
    #[test]
    fn a_zero_padded_level_is_written_with_its_digits() {
        let template =
            TileTemplate::parse("https://tiles.example/{TileMatrix}/{TileRow}/{TileCol}.png")
                .with_level_format(LevelFormat::ZeroPadded { digits: 2 });
        assert_eq!(
            template.url(at(5, 3, 4), &mercator()),
            "https://tiles.example/05/4/3.png"
        );
        assert_eq!(
            template.url(at(18, 1, 2), &mercator()),
            "https://tiles.example/18/2/1.png"
        );
        assert_eq!(
            template.url(at(0, 0, 0), &mercator()),
            "https://tiles.example/00/0/0.png"
        );
        let three = TileTemplate::parse("https://t.example/{z}/{x}/{y}")
            .with_level_format(LevelFormat::ZeroPadded { digits: 3 });
        assert_eq!(
            three.url(at(7, 0, 0), &mercator()),
            "https://t.example/007/0/0"
        );
        assert_eq!(
            TileTemplate::parse("https://t.example/{z}/{x}/{y}")
                .with_level_format(LevelFormat::ZeroPadded { digits: 1 })
                .url(at(12, 0, 0), &mercator()),
            "https://t.example/12/0/0",
            "wider than its digits, in full"
        );
    }

    /// `{-y}` counts rows from the south edge: on web-mercator, row `y` of
    /// level `z` is row `2^z − 1 − y`; on the geographic grid the rows are
    /// as many as on web-mercator (two columns at level 0, one row).
    #[test]
    fn a_reversed_row_counts_from_the_south_edge() {
        let template = TileTemplate::parse("https://tiles.example/{z}/{x}/{-y}.png");
        assert_eq!(
            template.url(at(0, 0, 0), &mercator()),
            "https://tiles.example/0/0/0.png"
        );
        assert_eq!(
            template.url(at(3, 5, 1), &mercator()),
            "https://tiles.example/3/5/6.png"
        );
        assert_eq!(
            template.url(at(3, 5, 7), &mercator()),
            "https://tiles.example/3/5/0.png"
        );
        let reverse = TileTemplate::parse("https://tiles.example/{z}/{x}/{reverseY}.png");
        assert_eq!(
            reverse.url(at(3, 5, 1), &TilingScheme::geographic()),
            "https://tiles.example/3/5/6.png"
        );
        assert_eq!(template.check("t"), Ok(()));
    }

    /// The quadtree key: the digits a published worked example gives
    /// (level 3, column 3, row 5 → `213`), and none at level 0.
    #[test]
    fn a_quadkey_interleaves_the_column_and_the_row() {
        assert_eq!(quadkey(at(3, 3, 5)), "213");
        assert_eq!(quadkey(at(1, 1, 1)), "3");
        assert_eq!(quadkey(at(0, 0, 0)), "");
        let template = TileTemplate::parse("https://tiles.example/a{quadkey}.jpeg");
        assert_eq!(
            template.url(at(3, 3, 5), &mercator()),
            "https://tiles.example/a213.jpeg"
        );
        assert_eq!(template.check("t"), Ok(()), "a quadkey tells all three");
        assert_eq!(
            TileTemplate::parse("https://tiles.example/{q}").url(at(2, 0, 3), &mercator()),
            "https://tiles.example/22"
        );
    }

    /// Subdomains: the same one for the same tile every time, and every one
    /// of them used across neighbours.
    #[test]
    fn subdomains_are_spread_by_tile_and_stable() {
        let template = TileTemplate::parse("https://{s}.tiles.example/{z}/{x}/{y}.png")
            .with_subdomains(["a", "b", "c"]);
        let one = template.url(at(5, 10, 11), &mercator());
        assert_eq!(one, template.url(at(5, 10, 11), &mercator()), "stable");
        let used: std::collections::BTreeSet<String> = (0..3)
            .map(|x| template.url(at(5, x, 0), &mercator())[8..9].to_owned())
            .collect();
        assert_eq!(used.len(), 3, "{used:?}");
        let switch = TileTemplate::parse("https://{switch:t0,t1}.tiles.example/{z}/{x}/{y}.png");
        assert_eq!(
            switch.url(at(1, 0, 0), &mercator()),
            "https://t0.tiles.example/1/0/0.png"
        );
        assert_eq!(
            switch.url(at(1, 1, 0), &mercator()),
            "https://t1.tiles.example/1/1/0.png"
        );
        assert_eq!(switch.check("t"), Ok(()));
    }

    /// Named parameters are filled from the source, wherever they are, and
    /// one that is not is refused by its name — while the URL keeps the word
    /// as written, as it always did.
    #[test]
    fn named_parameters_are_filled_or_refused_by_name() {
        let text = "https://tiles.example/1.0.0/{Layer}/default/{Time}/3857/{z}/{x}/{y}.jpeg";
        let bare = TileTemplate::parse(text);
        assert_eq!(bare.param_names(), ["Layer", "Time"]);
        let err = bare.check("the template").expect_err("unfilled");
        assert!(err.contains("{Layer}"), "{err}");
        assert_eq!(
            bare.url(at(1, 0, 1), &mercator()),
            "https://tiles.example/1.0.0/{Layer}/default/{Time}/3857/1/0/1.jpeg"
        );
        let filled = bare
            .with_param("Layer", "aerial")
            .with_param("Time", "2023");
        assert_eq!(filled.check("the template"), Ok(()));
        assert_eq!(
            filled.url(at(1, 0, 1), &mercator()),
            "https://tiles.example/1.0.0/aerial/default/2023/3857/1/0/1.jpeg"
        );
    }

    /// What a template is refused for, each by what it lacks.
    #[test]
    fn a_template_is_refused_for_what_it_lacks() {
        let refused = |text: &str| TileTemplate::parse(text).check("t").expect_err(text);
        assert!(refused("https://t.example/{x}/{y}").contains("level"));
        assert!(refused("https://t.example/{z}/{y}").contains("column"));
        assert!(refused("https://t.example/{z}/{x}").contains("row"));
        assert!(refused("https://{s}.t.example/{z}/{x}/{y}").contains("{s}"));
        assert!(refused("https://{switch:a,}.t.example/{z}/{x}/{y}").contains("empty"));
        assert!(refused("t.example/{z}/{x}/{y}").contains("not a URL"));
    }
}
