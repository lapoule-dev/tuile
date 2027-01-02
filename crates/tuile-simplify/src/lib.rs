// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! A grid of heights as a triangulated irregular network, to a stated error.
//!
//! A survey lays a regular grid: the French LiDAR HD relevé states 152 steps
//! along a tile's side at every level it serves, so 46 208 triangles a tile,
//! whether the ground bends or not. Measured over the test view, the world's
//! own relief carries about **290** triangles over the same ground, because a
//! terrain server ships a mesh that spends vertices where the ground bends
//! and nowhere else. The grid is 160 times the geometry for a surface that
//! is, mostly, the same surface.
//!
//! This turns one grid into a mesh that states the ground **to a tolerance in
//! metres**: no sample of the grid is further from the mesh, vertically, than
//! the tolerance it was built to — checked against every sample, not
//! estimated. The tolerance is the quantity the quadtree already reasons in,
//! a tile's geometric error, so a mesh built to it says the same thing about
//! itself that the selection assumed when it picked the tile.
//!
//! # The structure, and why this one
//!
//! A **right-triangulated irregular network**: the tile is two right
//! isoceles triangles, and a triangle's two children are got by cutting from
//! its right-angle corner to the middle of its hypotenuse. Every grid point
//! is the middle of exactly one hypotenuse, so one number a point — how far
//! the ground there is from the straight line between that hypotenuse's
//! ends, taken together with everything below it — is all that is needed to
//! cut the hierarchy at any tolerance afterwards.
//!
//! The work therefore splits in two, which is the whole reason for choosing
//! it:
//!
//! - [`Errors::of`], **once a tile**, walks the hierarchy bottom-up and
//!   fills that one number a point. It is the expensive half, it depends on
//!   nothing but the heights, and it is pure — so it runs where the tile is
//!   decoded, off whatever thread is drawing, and tiles run beside each
//!   other.
//! - [`Errors::mesh`], **as often as asked**, walks top-down and stops
//!   wherever the number is small enough. It touches only what it emits, so
//!   a tile that moves nearer or further is re-cut without the first half
//!   being done again.
//!
//! **Why a grid of 2<sup>k</sup>+1 points a side** ([`Grid::new`] refuses any
//! other): that is what makes the halving exact and the hierarchy closed. A
//! source's sampling is a request — a map service is asked for a box of
//! `WIDTH` by `HEIGHT` samples — so asking for 257 rather than 153 costs
//! nothing and loses nothing.
//!
//! The alternative is **greedy insertion** (Garland and Heckbert): put in
//! the worst point, re-triangulate, repeat. For a given triangle count it
//! states the ground closer, because it may put a vertex anywhere. What it
//! costs is an incremental Delaunay triangulation per tile — its flips, its
//! degenerate quads, its points landing exactly on a side, each of which
//! tears the surface when it is got wrong — and that work cannot be shared
//! between two tolerances of the same tile. It was written here first and
//! dropped: for ground re-cut as a camera moves, on a phone as much as a
//! desktop, the right trade is the structure that pays once.
//!
//! Two other families, for the record: **quantized mesh** is not an
//! algorithm but the *format* a terrain server ships an already-simplified
//! mesh in — which is what this produces; **CDLOD and geometry clipmaps**
//! keep the regular grid and morph between levels in the vertex stage, which
//! smooths the change from level to level without ever reducing what a tile
//! costs.
//!
//! # Ground laid on a body
//!
//! A grid's heights are heights *above something*, and a tile of the globe is
//! laid on an ellipsoid. A triangle is flat and its ground is not: level
//! ground, which has no error at all against a plane, sinks under the body
//! along every span left uncut, by `s²/8R` for a span of `s` on a body of
//! radius `R`. A grid that says what it is laid on ([`Grid::laid_on`]) has
//! that departure added to each node's error, so a tolerance is kept against
//! the ground drawn on the body. It only ever adds: nothing a flat grid
//! keeps is dropped because the grid is laid on a body.
//!
//! That keeps the *tolerance* honest and it is not enough, because a
//! tolerance is two-sided and the body's departure is not. A facet left
//! uncut whose departure is under the tolerance still hangs entirely
//! **below** the body, by as much as that departure — and ground that hangs
//! below the body is ground a ray that should have struck it flies over, out
//! to space. At the coarsest levels the two quantities are not even of the
//! same order: a tolerance halves from level to level while the departure it
//! would license quarters, so no tolerance small enough to matter is ever
//! reached.
//!
//! So a facet of a grid laid on a body is laid as a **supporting** plane and
//! not as a chord: [`Grid::support`] says how far each kept vertex rises for
//! the mesh to sit at or above every sample it covers. What that costs is a
//! coarse stand-in that **bulges** — kilometres at the root of the globe,
//! centimetres by level ten — which is overlap, never a hole.
//!
//! # Edges between neighbours
//!
//! Two things, and between them nothing cracks.
//!
//! **Inside a tile**, a point's number is the worst of *both* triangles that
//! meet at it ([`Errors::of`] takes the maximum). So either both halves of a
//! diamond are cut at that point or neither is: the hierarchy can never
//! leave a vertex hanging on a neighbour's straight side, which is the one
//! way a right-triangulated network tears. A test holds it to that.
//!
//! **Between tiles**, `tuile_core::stitch` already puts two drawn tiles'
//! shared edge on one line, and it reads each tile's *real* edge chain off
//! its mesh, not any step count: a side with fewer vertices becomes straight
//! segments that interpolate and never decide, and it is given a vertex
//! wherever its neighbour has one it lacks. One thing is owed to it and is
//! guaranteed here — **every vertex is a point of the grid** — so an edge
//! vertex is always somewhere a neighbour can name.

/// A square grid of heights, `2ᵏ + 1` a side, row-major from the south-west.
#[derive(Debug, Clone, Copy)]
pub struct Grid<'a> {
    side: usize,
    heights: &'a [f32],
    body: Option<&'a dyn LaidOn>,
    widest: WidestFacet,
}

/// How wide a facet of the cut may grow, **counted in cells of the grid it
/// was cut from** and in nothing else.
///
/// # Why the grid's own cells and not metres, a level, or an error
///
/// A facet laid on a body departs from it by the square of its width, while
/// every tolerance in sight halves from level to level. So no tolerance ever
/// binds where the departure is worst, and a bound in metres is a constant
/// tuned to whichever camera was on screen when it was chosen. The grid's
/// own sampling is the one yardstick that is neither: it says what the
/// source itself claims to know about the ground, it is the same statement
/// at every level, and a facet held to a few cells of it departs from the
/// body by a few cells' worth — whatever the level, whatever the body.
///
/// What it costs is triangles, and the figure is not small: over flat
/// ground at 128 steps a side, holding every facet to two cells takes a
/// tile from 1 928 triangles to 8 952, at every level. That is the price of
/// a bound that is scale-free — it binds the same at the root, where the
/// departure is kilometres, and at level 10, where it is already under a
/// millimetre and nothing needed binding.
///
/// **It is a net and not a proof.** Two cells of the globe's root stand
/// 3 837 m over it, which is under a camera at 5 500 m and over one at
/// 500 m. A bound that holds for every eye is the eye's own, and that is
/// not a figure a baker has: a tile is cut once and then drawn from
/// everywhere, a stand-in for ground a hundred times finer included.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WidestFacet {
    /// No bound: a facet may grow to the whole tile, as far as the
    /// tolerance allows.
    Whole,
    /// At most this many cells of the grid along a facet's longest side.
    /// One leaves the grid as it is, cutting nothing.
    Cells(u32),
}

/// How wide a facet may grow unless a host says otherwise: two cells.
///
/// One cuts nothing at all, and the departure from a body grows with the
/// square of the width, so two is already four times a cell's own — the
/// first step that both saves triangles and keeps the surface near the
/// ground the grid states. A constant and not just the [`Default`] because
/// a host's table of offered settings is built in a `const fn`, and
/// `Default::default` is not one.
pub const WIDEST_FACET: WidestFacet = WidestFacet::Cells(2);

impl Default for WidestFacet {
    fn default() -> Self {
        WIDEST_FACET
    }
}

/// What a [`Grid`] is laid on, as far as the simplification needs to know it:
/// how far a flat facet rises to clear it.
pub trait LaidOn: std::fmt::Debug {
    /// Metres every corner of the flat facet over `corners` rises, each
    /// along the body's own vertical there, for the facet to lie **at or
    /// above** the body over the whole of its area.
    ///
    /// Larger than how far the body departs from the facet, on two counts.
    /// The corners rise along verticals that lean apart, so the inside of
    /// the facet rises by less than its corners do — and a rise of exactly
    /// the departure leaves the inside short. And the departure is to be
    /// taken where the body stands highest over the facet, which is not the
    /// middle of anything the grid names: a grid of degrees on a globe is
    /// squeezed along the parallels and not along the meridians, so a facet
    /// that is right-angled and isoceles in the grid is neither on the body.
    ///
    /// [`f32::INFINITY`] where no finite rise answers — a facet of the globe
    /// reaching from one pole towards the other, whose plane passes through
    /// the body's centre and whose inside does not rise at all — which
    /// keeps that facet cut.
    fn facet_support_m(&self, corners: [Point; 3]) -> f32;
}

/// Why a grid was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotAGrid {
    /// Its side is not `2ᵏ + 1`, which the halving needs.
    SideIsNotAPowerOfTwoPlusOne(usize),
    /// It does not hold `side²` heights.
    WrongLength { side: usize, heights: usize },
    /// A sample is not a number: see [`Grid::new`].
    HasAHole,
}

impl<'a> Grid<'a> {
    /// A grid of `side` points a side.
    ///
    /// # Errors
    ///
    /// Refuses a side that is not `2ᵏ + 1` with `k` at least one, a length
    /// that is not `side²`, and a grid holding a sample that is not a
    /// number. The last matters: a hole is not a height, and a mesh built
    /// over one would state ground nobody surveyed. A reader fills its holes
    /// — from the relief under the survey — before coming here.
    pub fn new(side: usize, heights: &'a [f32]) -> Result<Self, NotAGrid> {
        let steps = side.saturating_sub(1);
        if steps < 2 || !steps.is_power_of_two() {
            return Err(NotAGrid::SideIsNotAPowerOfTwoPlusOne(side));
        }
        if heights.len() != side * side {
            return Err(NotAGrid::WrongLength {
                side,
                heights: heights.len(),
            });
        }
        if heights.iter().any(|h| !h.is_finite()) {
            return Err(NotAGrid::HasAHole);
        }
        Ok(Self {
            side,
            heights,
            body: None,
            widest: WidestFacet::Whole,
        })
    }

    /// The same grid, its heights standing on `body` rather than on a plane.
    #[must_use]
    pub fn laid_on(self, body: &'a dyn LaidOn) -> Self {
        Self {
            body: Some(body),
            ..self
        }
    }

    /// The same grid, no facet of its cut growing wider than `widest`.
    #[must_use]
    pub fn facets_spanning(self, widest: WidestFacet) -> Self {
        Self { widest, ..self }
    }

    /// Whether the facet over `a`, `b` and `c` is wider than
    /// [`WidestFacet`] allows — in which case it is kept cut whatever its
    /// error, the way the border is ([`border_set_apart`]).
    ///
    /// Width is the longest of its three sides, counted in cells along
    /// whichever of the grid's two directions it runs furthest: a plain
    /// linear size, which halves every second level of the hierarchy as the
    /// area halves every level.
    fn too_wide(&self, a: Point, b: Point, c: Point) -> bool {
        let WidestFacet::Cells(cells) = self.widest else {
            return false;
        };
        let side = |p: Point, q: Point| p.0.abs_diff(q.0).max(p.1.abs_diff(q.1));
        side(a, b).max(side(b, c)).max(side(c, a)) > cells.max(1)
    }

    /// How far the facet over `a`, `b` and `c` rises to clear the body
    /// ([`LaidOn::facet_support_m`]): nought for a grid on a plane. A body
    /// that cannot say keeps the facet cut, since a `NaN` would be dropped
    /// by the maxima it goes into.
    ///
    /// This, and not the departure of the facet, is the figure a node's
    /// error carries: a facet of a grid laid on a body is drawn lifted
    /// ([`Grid::support`]), so what it really costs against the body is its
    /// lift, and a facet no lift can support must stay cut.
    fn lift(&self, a: Point, b: Point, c: Point) -> f32 {
        self.body.map_or(0.0, |body| {
            let metres = body.facet_support_m([a, b, c]);
            if metres.is_nan() {
                f32::INFINITY
            } else {
                metres.max(0.0)
            }
        })
    }

    /// Points along a side.
    #[must_use]
    pub fn side(&self) -> usize {
        self.side
    }

    /// Steps along a side: one fewer than [`Self::side`].
    #[must_use]
    pub fn steps(&self) -> usize {
        self.side - 1
    }

    /// The height at a grid point, in metres.
    #[must_use]
    pub fn at(&self, p: Point) -> f32 {
        self.heights[p.1 as usize * self.side + p.0 as usize]
    }

    /// How far each of `tin`'s vertices rises for the mesh to sit **at or
    /// above every sample of the grid it covers** — metres, one a point of
    /// `tin.points`, in the same order, and nought everywhere for a grid
    /// that is laid on nothing.
    ///
    /// A facet of the cut is a chord of the body: it touches the body at its
    /// three corners and passes under it everywhere between them.
    /// [`LaidOn::facet_support_m`] says how far its corners rise for it to
    /// clear the body over its whole area, and raising **all three** by that
    /// much is what carries the whole plane up — a facet whose hypotenuse's
    /// two ends alone were raised would clear the body in the middle and
    /// still hang under it a quarter of the way in from the right angle,
    /// because a rise falls off towards an unlifted corner faster than the
    /// body does. No sample the facet covers is then left standing above it.
    ///
    /// A vertex takes the greatest lift of the facets it is a corner of, so
    /// every one of them is carried clear.
    ///
    /// A **leaf** facet spans one cell of the grid and holds no sample but
    /// its own three corners, which are on it. It is the grid's own
    /// triangle, so it gets no lift: this is how far the *cut* put the
    /// ground under what the grid states, never how far the grid's own
    /// sampling does.
    #[must_use]
    pub fn support(&self, tin: &Tin) -> Vec<f32> {
        let mut lift = vec![0.0f32; tin.points.len()];
        if self.body.is_none() {
            return lift;
        }
        for t in 0..tin.triangle_count() {
            let [a, b, c] = tin.corners(t);
            if is_leaf(a, b) && is_leaf(b, c) && is_leaf(c, a) {
                continue;
            }
            // A body that cannot say keeps the facet cut, so such a facet is
            // never emitted; were one to be, no lift is better than a
            // vertex flung off the globe.
            let metres = self.lift(a, b, c);
            if !metres.is_finite() {
                continue;
            }
            for &k in &tin.triangles[t] {
                let slot = &mut lift[k as usize];
                *slot = slot.max(metres);
            }
        }
        lift
    }
}

/// A point of the grid: `(x, y)`, east and north of the south-west corner.
pub type Point = (u32, u32);

/// A mesh over a [`Grid`]: every vertex is a point of that grid.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Tin {
    pub points: Vec<Point>,
    /// Three indices into [`Self::points`] a triangle, counter-clockwise.
    pub triangles: Vec<[u32; 3]>,
}

impl Tin {
    #[must_use]
    pub fn triangle_count(&self) -> usize {
        self.triangles.len()
    }

    /// The three grid points of a triangle.
    ///
    /// # Panics
    ///
    /// If `triangle` is past the end.
    #[must_use]
    pub fn corners(&self, triangle: usize) -> [Point; 3] {
        let t = self.triangles[triangle];
        [
            self.points[t[0] as usize],
            self.points[t[1] as usize],
            self.points[t[2] as usize],
        ]
    }
}

/// One tile's hierarchy of errors: the expensive half, done once.
///
/// A number for every point of the grid — how far the ground there is from
/// the mesh that does **not** have that point, taking in everything the
/// point's own subtree holds. Cut the hierarchy anywhere this number is at
/// or under a tolerance, and no sample under the cut is further out than it.
#[derive(Debug, Clone)]
pub struct Errors {
    side: usize,
    /// Metres, one a grid point.
    at: Vec<f32>,
}

impl Errors {
    /// Walk the hierarchy bottom-up and fill one number a point.
    ///
    /// Pure, and the only expensive thing here. A caller runs it where the
    /// tile is decoded — off the thread that draws, and beside other tiles —
    /// and keeps it for as long as it keeps the heights.
    ///
    /// **Level by level, deepest first, over both halves of the square
    /// together.** Not root by root: the two halves share the main
    /// diagonal, so finishing one before starting the other would have the
    /// first half's parents take a maximum over numbers the second half had
    /// not raised yet, and a parent that stops where its child would not is
    /// exactly the tear this is here to prevent.
    ///
    /// **What is written at a point is the true error of the triangle that
    /// would be drawn if the cutting stopped there** — the furthest any
    /// sample inside it is from its plane, measured — raised to its
    /// children's and to its diamond partner's. Not the deviation of the
    /// midpoint from the chord, which is what the structure is usually
    /// built on and which is no bound on anything: it is measured at one
    /// point, against a line, where what a tolerance promises is every
    /// sample, against a plane.
    ///
    /// On a grid laid on a body ([`Grid::laid_on`]) the triangle's own error
    /// also carries the lift its hypotenuse takes to clear that body
    /// ([`LaidOn::facet_support_m`]) — the figure the facet is really drawn
    /// away from the body by, once [`Grid::support`] has lifted it.
    #[must_use]
    pub fn of(grid: &Grid<'_>) -> Self {
        let last = grid.steps() as u32;
        let mut errors = Self {
            side: grid.side,
            at: border_set_apart(grid.side),
        };
        // Deepest first, so a parent sees its children settled — and both
        // halves of every diamond are in the same pass.
        for level in hierarchy(last).iter().rev() {
            for &(a, b, c) in level {
                if is_leaf(a, b) {
                    continue;
                }
                let m = middle(a, b);
                // A facet wider than the grid's own sampling allows is kept
                // cut whatever it measures ([`WidestFacet`]), the way the
                // border is: an error at the middle of a hypotenuse is what
                // decides whether that hypotenuse is cut.
                let own = if grid.too_wide(a, b, c) {
                    f32::INFINITY
                } else {
                    furthest_from_plane(grid, a, b, c) + grid.lift(a, b, c)
                };
                // A child that is a leaf has no midpoint of its own, and
                // the point `middle` would name for it belongs to another
                // triangle entirely — reading it would drag that triangle's
                // error in and stop this one from ever being coarsened.
                let under = errors.under(c, a).max(errors.under(b, c));
                errors.set_max(m, own.max(under));
            }
        }
        errors
    }

    /// The same hierarchy, bounded rather than measured: **a great deal
    /// faster, and never optimistic**.
    ///
    /// [`Self::of`] measures each triangle against every sample inside it,
    /// which costs a pass over the tile at every level of the hierarchy.
    /// This one reads, at each node, only how far the ground at the middle
    /// of the hypotenuse is from the straight line between its ends, and
    /// adds the worst of what lies below — a sample's distance from this
    /// triangle's plane is at most its distance from its own child's plane
    /// plus how far that child's plane sits from this one, and the middle
    /// is where those two planes are furthest apart. So the number can only
    /// be too large, never too small: a tolerance is still kept, and what
    /// it costs is triangles that were not needed.
    ///
    /// A body's lift ([`Grid::laid_on`]) is added to a node's sum of heights
    /// and not summed down the hierarchy: it is measured against the body
    /// itself, not against the child's plane.
    ///
    /// Which to use is the caller's, and the trial prints both.
    #[must_use]
    pub fn bounded(grid: &Grid<'_>) -> Self {
        let last = grid.steps() as u32;
        let mut errors = Self {
            side: grid.side,
            at: border_set_apart(grid.side),
        };
        // The heights' own bound, kept apart: it accumulates down the
        // hierarchy, and a body's lift must not.
        let mut heights = errors.clone();
        for level in hierarchy(last).iter().rev() {
            for &(a, b, c) in level {
                if is_leaf(a, b) {
                    continue;
                }
                let m = middle(a, b);
                let chord = 0.5 * (f64::from(grid.at(a)) + f64::from(grid.at(b)));
                let own = (f64::from(grid.at(m)) - chord).abs() as f32;
                let under = heights.under(c, a).max(heights.under(b, c));
                heights.set_max(m, own + under);
                let here = if grid.too_wide(a, b, c) {
                    f32::INFINITY
                } else {
                    heights.at(m) + grid.lift(a, b, c)
                };
                let below = errors.under(c, a).max(errors.under(b, c));
                errors.set_max(m, here.max(below));
            }
        }
        errors
    }

    /// The error at one grid point: how far the ground is from a mesh that
    /// stops above it.
    #[must_use]
    pub fn at(&self, p: Point) -> f32 {
        self.at[p.1 as usize * self.side + p.0 as usize]
    }

    /// Points along the grid's side.
    #[must_use]
    pub fn side(&self) -> usize {
        self.side
    }

    /// The worst error anywhere in the tile: the tolerance at or above which
    /// the whole tile is two triangles.
    #[must_use]
    pub fn worst(&self) -> f32 {
        self.at.iter().copied().fold(0.0, f32::max)
    }

    /// What is already known under a child's hypotenuse: nothing, where the
    /// child is a leaf and states its half-cell exactly.
    fn under(&self, a: Point, b: Point) -> f32 {
        if is_leaf(a, b) {
            0.0
        } else {
            self.at(middle(a, b))
        }
    }

    fn set_max(&mut self, p: Point, value: f32) {
        let slot = &mut self.at[p.1 as usize * self.side + p.0 as usize];
        *slot = slot.max(value);
    }

    /// The mesh that states the ground to `tolerance_m`: the cheap half,
    /// which touches only what it emits.
    ///
    /// A tolerance of zero or less gives the whole grid, which is what the
    /// caller already had.
    #[must_use]
    pub fn mesh(&self, tolerance_m: f32) -> Tin {
        let last = self.side as u32 - 1;
        let mut out = Built::over(self.side);
        out.cut(self, (0, 0), (last, last), (last, 0), tolerance_m);
        out.cut(self, (last, last), (0, 0), (0, last), tolerance_m);
        out.tin
    }

    /// How many triangles [`Self::mesh`] emits at a tolerance, without
    /// building it: what a budget asks before it decides.
    #[must_use]
    pub fn triangles_at(&self, tolerance_m: f32) -> usize {
        let last = self.side as u32 - 1;
        self.count((0, 0), (last, last), (last, 0), tolerance_m)
            + self.count((last, last), (0, 0), (0, last), tolerance_m)
    }

    fn count(&self, a: Point, b: Point, c: Point, tolerance: f32) -> usize {
        if is_leaf(a, b) {
            return 1;
        }
        let m = middle(a, b);
        if self.at(m) > tolerance {
            self.count(c, a, m, tolerance) + self.count(b, c, m, tolerance)
        } else {
            1
        }
    }
}

/// Every triangle of one tile's hierarchy, gathered by level: the two
/// halves of the square, then their children, and so on to the leaves.
///
/// Both halves of the square are in every level together, deliberately. The
/// two share the main diagonal, so a pass that finished one before starting
/// the other would have the first half's parents take a maximum over
/// numbers the second half had not raised yet — and a parent that stops
/// where its child would not is a tear.
fn hierarchy(last: u32) -> Vec<Vec<(Point, Point, Point)>> {
    let mut levels = vec![vec![
        ((0, 0), (last, last), (last, 0)),
        ((last, last), (0, 0), (0, last)),
    ]];
    loop {
        let mut below = Vec::new();
        for &(a, b, c) in levels.last().expect("a level") {
            if is_leaf(a, b) {
                continue;
            }
            let m = middle(a, b);
            below.push((c, a, m));
            below.push((b, c, m));
        }
        if below.is_empty() {
            return levels;
        }
        levels.push(below);
    }
}

/// The middle of a hypotenuse, where it has one. Exact: above a leaf, the
/// ends of a hypotenuse are an even number of steps apart.
fn middle(a: Point, b: Point) -> Point {
    ((a.0 + b.0) / 2, (a.1 + b.1) / 2)
}

/// A triangle with nothing under it: its hypotenuse runs one step, so the
/// grid has no point in the middle of it to cut at, and the triangle states
/// the ground over its half-cell exactly.
///
/// Read off the hypotenuse rather than counted in levels, because that is
/// the thing that has to be true.
fn is_leaf(a: Point, b: Point) -> bool {
    a.0.abs_diff(b.0) <= 1 && a.1.abs_diff(b.1) <= 1
}

/// The error every point starts at: nought inside, **infinite along the
/// grid's own border**.
///
/// # Why a tile's border is not the tile's to simplify
///
/// Two neighbours of the same level meet along it, each cut from its own
/// heights, and a vertex one of them drops is a vertex the other keeps:
/// the two edges stop describing the same line and the ground opens along
/// it. Nothing downstream closes that — a dropped vertex has nothing on
/// the other side to weld to — so the only fix is not to drop it.
///
/// # Why it is done here and not in the walk
///
/// The walk's one rule is "cut while the error at the middle is over the
/// tolerance", over errors that never fall as the hierarchy rises. That
/// monotonicity is what keeps a vertex from hanging on a neighbouring
/// triangle's side inside the tile: a triangle whose neighbour across a
/// leg cut further would have cut too. A forced split bolted onto the walk
/// breaks it and opens T-junctions in the interior — which is a crack just
/// the same, a few metres further in.
///
/// Infinity at the border keeps the rule and reaches the same end: the
/// value rises through every triangle with an edge on the border, so that
/// band alone is cut to the grid's own resolution, while a triangle with
/// no border point beneath it keeps its measured error and is coarsened as
/// freely as ever. The band is one triangle deep a level, so it costs
/// O(side) triangles, not O(side²).
fn border_set_apart(side: usize) -> Vec<f32> {
    let mut at = vec![0.0f32; side * side];
    let last = side - 1;
    for along in 0..side {
        for (x, y) in [(along, 0), (along, last), (0, along), (last, along)] {
            at[y * side + x] = f32::INFINITY;
        }
    }
    at
}

/// A mesh under construction, each grid point given an index once.
///
/// The register is one slot a grid point rather than a map: the cut is the
/// half that runs whenever a tile changes distance, and a hash a vertex is
/// most of its cost.
#[derive(Debug)]
struct Built {
    tin: Tin,
    side: usize,
    seen: Vec<u32>,
}

/// No index yet.
const UNSEEN: u32 = u32::MAX;

impl Built {
    fn over(side: usize) -> Self {
        let mut built = Self {
            tin: Tin::default(),
            side,
            seen: vec![UNSEEN; side * side],
        };
        // The grid's four corners first, the south-west one at nought.
        // A cut mesh is a mesh of its own order, but the corners are in
        // every one of them — the border is never cut — and a reader that
        // has always taken vertex nought for the tile's own corner goes on
        // being right. Cheaper than making every such reader search.
        let last = side as u32 - 1;
        for corner in [(0, 0), (last, 0), (0, last), (last, last)] {
            built.index(corner);
        }
        built
    }

    fn index(&mut self, p: Point) -> u32 {
        let slot = &mut self.seen[p.1 as usize * self.side + p.0 as usize];
        if *slot == UNSEEN {
            *slot = self.tin.points.len() as u32;
            self.tin.points.push(p);
        }
        *slot
    }

    fn cut(&mut self, errors: &Errors, a: Point, b: Point, c: Point, tolerance: f32) {
        if !is_leaf(a, b) {
            let m = middle(a, b);
            if errors.at(m) > tolerance {
                self.cut(errors, c, a, m, tolerance);
                self.cut(errors, b, c, m, tolerance);
                return;
            }
        }
        let (ia, ib, ic) = (self.index(a), self.index(b), self.index(c));
        // Counter-clockwise, whichever way the triangle was handed over.
        if twice_area(a, b, c) > 0 {
            self.tin.triangles.push([ia, ib, ic]);
        } else {
            self.tin.triangles.push([ia, ic, ib]);
        }
    }
}

/// Twice the signed area of a triangle of grid points, counter-clockwise
/// positive. Exact: a side is well under 2¹⁶ points.
fn twice_area(a: Point, b: Point, c: Point) -> i64 {
    let (ax, ay) = (i64::from(a.0), i64::from(a.1));
    let (bx, by) = (i64::from(b.0), i64::from(b.1));
    let (cx, cy) = (i64::from(c.0), i64::from(c.1));
    (bx - ax) * (cy - ay) - (by - ay) * (cx - ax)
}

/// The furthest any sample inside one triangle is from its plane,
/// vertically, in metres. Its corners count as zero, being on it.
///
/// Walked a row at a time with the three edge functions and the plane's own
/// height stepped by addition: all four are affine in the grid's
/// coordinates, so a row costs one add each a sample and no multiply, and
/// the row's own span is solved for rather than scanned — a right isoceles
/// triangle fills half its box, and scanning the box threw half the work
/// away. This is the inner loop of the one pass a tile, and the pass is
/// paid on every tile that lands.
fn clamp_u32(value: i64) -> u32 {
    value.clamp(0, i64::from(u32::MAX)) as u32
}

fn furthest_from_plane(grid: &Grid<'_>, a: Point, b: Point, c: Point) -> f32 {
    let area = twice_area(a, b, c);
    if area == 0 {
        return 0.0;
    }
    let (lo_x, hi_x) = (a.0.min(b.0).min(c.0), a.0.max(b.0).max(c.0));
    let (lo_y, hi_y) = (a.1.min(b.1).min(c.1), a.1.max(b.1).max(c.1));
    let (za, zb, zc) = (
        f64::from(grid.at(a)),
        f64::from(grid.at(b)),
        f64::from(grid.at(c)),
    );
    let area_f = area as f64;
    // Each edge function, as a value at the row's start and its step east.
    let edges = [(b, c), (c, a), (a, b)];
    let step_x: [i64; 3] = edges.map(|(p, q)| -(i64::from(q.1) - i64::from(p.1)));
    let step_y: [i64; 3] = edges.map(|(p, q)| i64::from(q.0) - i64::from(p.0));
    let zs = [za, zb, zc];
    let plane_step_x = (0..3).map(|i| step_x[i] as f64 * zs[i]).sum::<f64>() / area_f;
    let plane_step_y = (0..3).map(|i| step_y[i] as f64 * zs[i]).sum::<f64>() / area_f;
    let facing = area > 0;
    let mut row: [i64; 3] =
        std::array::from_fn(|i| twice_area(edges[i].0, edges[i].1, (lo_x, lo_y)));
    let mut plane_row = (0..3).map(|i| row[i] as f64 * zs[i]).sum::<f64>() / area_f;
    let mut worst = 0.0f32;
    for y in lo_y..=hi_y {
        // Where this row enters and leaves the triangle: each edge gives a
        // half-line, and the three together give one span.
        let (mut from, mut to) = (lo_x, hi_x);
        let mut empty = false;
        for i in 0..3 {
            let (value, step) = (row[i], step_x[i]);
            // Inside is `value + step * (x - lo_x)` at least zero when the
            // triangle faces one way, at most zero when it faces the other.
            let (value, step) = if facing {
                (value, step)
            } else {
                (-value, -step)
            };
            match step.cmp(&0) {
                std::cmp::Ordering::Equal => empty |= value < 0,
                std::cmp::Ordering::Greater => {
                    // The first x at which this edge lets the point in.
                    let need =
                        (-value).div_euclid(step) + i64::from((-value).rem_euclid(step) != 0);
                    from = from.max(lo_x.saturating_add(clamp_u32(need)));
                }
                std::cmp::Ordering::Less => {
                    // The last x before this edge shuts the point out.
                    if value < 0 {
                        empty = true;
                    } else {
                        to = to.min(lo_x.saturating_add(clamp_u32(value.div_euclid(-step))));
                    }
                }
            }
        }
        if !empty && from <= to {
            let mut plane = plane_row + plane_step_x * f64::from(from - lo_x);
            let base = y as usize * grid.side;
            for x in from..=to {
                let height = f64::from(grid.heights[base + x as usize]);
                worst = worst.max((height - plane).abs() as f32);
                plane += plane_step_x;
            }
        }
        for i in 0..3 {
            row[i] += step_y[i];
        }
        plane_row += plane_step_y;
    }
    worst
}

/// The furthest any sample of the grid is from the mesh, vertically, in
/// metres: the mesh's real error, measured against **every** sample rather
/// than read off the hierarchy that built it.
///
/// This is the figure a test holds a tolerance to. It costs a pass over the
/// grid, so it belongs in a test or a trial, never in a frame.
#[must_use]
pub fn worst_error(grid: &Grid<'_>, tin: &Tin) -> f32 {
    (0..tin.triangle_count()).fold(0.0f32, |worst, t| {
        let [a, b, c] = tin.corners(t);
        worst.max(furthest_from_plane(grid, a, b, c))
    })
}

/// Which pass fills the error of every point.
///
/// Both keep the promise — no sample is further out than the tolerance — and
/// differ in what they charge for it and in how many triangles the mesh then
/// costs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Pass {
    /// [`Errors::of`]: every sample measured against the plane of every
    /// triangle that covers it. Some milliseconds a tile, and the fewest
    /// triangles a tolerance can be met with. The default, because a
    /// triangle not drawn is paid back on every frame the tile is on
    /// screen, and the pass runs once, off whatever thread draws.
    #[default]
    Exact,
    /// [`Errors::bounded`]: one subtraction a point, never optimistic. About
    /// five times faster and some tens of a percent more triangles — for a
    /// host that would rather have the tile sooner than smaller.
    Fast,
}

/// How far the mesh may depart from the grid it is built from.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Tolerance {
    /// No simplification: the grid itself, every sample a vertex.
    Off,
    /// This many times the tile's own geometric error — the error the
    /// selection already assumed when it chose that tile, so `1.0` takes
    /// nothing the picture was promised. Above `1.0` trades the promise for
    /// triangles; below it spends triangles on ground finer than the tile
    /// claims to state.
    TimesOwnError(f32),
}

impl Default for Tolerance {
    fn default() -> Self {
        Self::TimesOwnError(1.0)
    }
}

/// What a host asks of the simplification: a [`Tolerance`], a [`Pass`] and
/// a [`WidestFacet`].
///
/// Every host names the same three things — a viewer's menu, a command line,
/// a film's settings — and the default is the same everywhere: the tile's own
/// error, measured exactly, over facets of at most two cells. Nothing here is
/// per-device.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Simplification {
    pub tolerance: Tolerance,
    pub pass: Pass,
    pub widest_facet: WidestFacet,
}

impl Simplification {
    /// Simplification off: the grid as it is sampled.
    pub fn off() -> Self {
        Self {
            tolerance: Tolerance::Off,
            pass: Pass::default(),
            widest_facet: WidestFacet::default(),
        }
    }

    /// Whether a mesh built under this differs from the grid at all. When
    /// it does not, a reader need not ask its service for a grid the
    /// halving can close, and nothing downstream changes.
    pub fn cuts(&self) -> bool {
        matches!(self.tolerance, Tolerance::TimesOwnError(f) if f > 0.0)
    }

    /// The tolerance in metres for a tile whose own geometric error is
    /// `own_error_m`, or `None` when nothing is to be cut.
    pub fn metres(&self, own_error_m: f64) -> Option<f32> {
        match self.tolerance {
            Tolerance::Off => None,
            Tolerance::TimesOwnError(f) if f > 0.0 => Some((own_error_m * f64::from(f)) as f32),
            Tolerance::TimesOwnError(_) => None,
        }
    }

    /// The errors of `grid` under [`Self::pass`], over facets no wider than
    /// [`Self::widest_facet`].
    pub fn errors(&self, grid: &Grid<'_>) -> Errors {
        let grid = &grid.facets_spanning(self.widest_facet);
        match self.pass {
            Pass::Exact => Errors::of(grid),
            Pass::Fast => Errors::bounded(grid),
        }
    }

    /// `grid` as a mesh stating ground whose own geometric error is
    /// `own_error_m`, or `None` when this asks for no simplification.
    ///
    /// A host that re-cuts on a change keeps the [`Errors`] and calls
    /// [`Errors::mesh`] instead: the heights are read once.
    pub fn mesh(&self, grid: &Grid<'_>, own_error_m: f64) -> Option<Tin> {
        let tolerance = self.metres(own_error_m)?;
        Some(self.errors(grid).mesh(tolerance))
    }
}

/// The side of the grid a reader asks its service for when it means to
/// simplify a tile of `steps` steps: the smallest `2^k + 1` that is no
/// smaller than `steps + 1`, held to [`WIDEST_GRID`].
///
/// A relevé's 152 steps give 153 samples a side, which no halving closes;
/// 257 does, and sampling finer than the tile is priced at costs the
/// service nothing and states the ground better.
pub fn grid_side_for(steps: u32) -> usize {
    let vertices = steps.max(1) as usize + 1;
    let mut side = 3;
    while side < vertices && side < WIDEST_GRID {
        side = side * 2 - 1;
    }
    side.min(WIDEST_GRID)
}

/// The widest grid a reader asks for: 257 samples a side, 256 steps.
pub const WIDEST_GRID: usize = 257;

#[cfg(test)]
mod tests {
    use super::*;

    fn heights_of(side: usize, f: impl Fn(u32, u32) -> f32) -> Vec<f32> {
        (0..side)
            .flat_map(|y| (0..side).map(move |x| (x as u32, y as u32)))
            .map(|(x, y)| f(x, y))
            .collect()
    }

    /// Enough bend to be worth simplifying, and the same every run.
    fn ridge(side: usize) -> Vec<f32> {
        heights_of(side, |x, y| {
            let (u, v) = (x as f32 / 8.0, y as f32 / 8.0);
            40.0 * u.sin() * v.cos() + 3.0 * (2.3 * u).sin() + 0.5 * v
        })
    }

    /// **No facet of the cut is wider than the grid's own sampling
    /// allows**, whatever the tolerance asks for
    /// ([`WidestFacet`]) — and the bound really binds, because the same
    /// grid cut to the same tolerance with no bound keeps facets many times
    /// wider.
    ///
    /// Width is the longest side in cells, so it is also what the departure
    /// from a body is the square of: bounding it is the whole point, and a
    /// tolerance never bounds it, which this test states by letting the
    /// tolerance go to a thousand metres over ground that bends by forty.
    #[test]
    fn no_facet_of_the_cut_spans_more_cells_than_the_grid_allows() {
        let heights = ridge(129);
        let grid = Grid::new(129, &heights).expect("a grid");
        let widest = |tin: &Tin| {
            (0..tin.triangle_count())
                .map(|t| {
                    let [a, b, c] = tin.corners(t);
                    let side = |p: Point, q: Point| p.0.abs_diff(q.0).max(p.1.abs_diff(q.1));
                    side(a, b).max(side(b, c)).max(side(c, a))
                })
                .max()
                .expect("a mesh with facets")
        };
        let cut = |widest_facet| {
            Simplification {
                tolerance: Tolerance::TimesOwnError(1.0),
                pass: Pass::Exact,
                widest_facet,
            }
            .mesh(&grid, 1000.0)
            .expect("a mesh")
        };
        for cells in [2u32, 4, 8, 16] {
            let tin = cut(WidestFacet::Cells(cells));
            assert!(
                widest(&tin) <= cells,
                "at {cells} cells the cut kept a facet {} wide",
                widest(&tin)
            );
        }
        // Unbounded, the same tolerance over the same ground keeps facets
        // thirty-two cells wide — sixteen times the departure from a body
        // that two cells allow. The bound is not measuring what the
        // tolerance was going to do anyway.
        assert_eq!(widest(&cut(WidestFacet::Whole)), 32);
        // One cell cuts nothing: every facet is a leaf of the grid.
        assert_eq!(widest(&cut(WidestFacet::Cells(1))), 1);
        assert_eq!(cut(WidestFacet::Cells(1)).triangle_count(), 2 * 128 * 128);
    }

    /// **A grid the halving cannot close is refused**, rather than half
    /// handled. 153 — what the relevé's 152 steps give — is one of them,
    /// which is why a reader asks its service for 257.
    #[test]
    fn a_grid_that_is_not_two_to_the_k_plus_one_is_refused() {
        let heights = vec![0.0; 153 * 153];
        assert_eq!(
            Grid::new(153, &heights).err(),
            Some(NotAGrid::SideIsNotAPowerOfTwoPlusOne(153))
        );
        let square = vec![0.0; 257 * 257];
        assert!(Grid::new(257, &square).is_ok());
        assert_eq!(
            Grid::new(257, &square[..100]).err(),
            Some(NotAGrid::WrongLength {
                side: 257,
                heights: 100
            })
        );
        let mut holed = vec![0.0f32; 33 * 33];
        holed[17] = f32::NAN;
        assert_eq!(Grid::new(33, &holed).err(), Some(NotAGrid::HasAHole));
    }

    /// **Ground that does not bend is its border and nothing else**: the
    /// interior collapses to as few triangles as the rim can be closed
    /// with, whatever the grid under it.
    ///
    /// Two triangles is what it would be if a tile's border were the
    /// tile's to simplify, and it is not ([`border_set_apart`]). What is
    /// left to assert is that the count is *linear* in the side rather
    /// than quadratic — the interior gone, the rim kept — and that the
    /// surface is still the plane it was.
    #[test]
    fn ground_that_does_not_bend_is_its_border_and_nothing_else() {
        for side in [5usize, 33, 257] {
            let heights = heights_of(side, |x, y| 10.0 + 0.5 * x as f32 - 0.25 * y as f32);
            let grid = Grid::new(side, &heights).expect("a grid");
            let tin = Errors::of(&grid).mesh(0.01);
            let full = 2 * (side - 1) * (side - 1);
            assert!(
                tin.triangle_count() <= 24 * (side - 1),
                "a plane over {side} points a side is {} triangles, not the rim",
                tin.triangle_count()
            );
            // The rim is linear and the grid quadratic, so what the cut
            // saves grows with the side: at 33 points the rim is still a
            // fifth of the grid, at 257 a fortieth. The tile a survey
            // actually lays is the latter.
            if side == 257 {
                assert!(
                    tin.triangle_count() < full / 32,
                    "a plane over {side} points a side kept {} of {full}",
                    tin.triangle_count()
                );
            }
            assert!(worst_error(&grid, &tin) < 0.001);
        }
    }

    /// **The tolerance is kept, measured against every sample** — not
    /// against the hierarchy's own numbers, which built the mesh and so
    /// cannot vouch for it.
    #[test]
    fn no_sample_is_further_out_than_the_tolerance_asked() {
        let side = 129;
        let heights = ridge(side);
        let grid = Grid::new(side, &heights).expect("a grid");
        let errors = Errors::of(&grid);
        for tolerance in [8.0f32, 2.0, 0.5, 0.1] {
            let tin = errors.mesh(tolerance);
            let measured = worst_error(&grid, &tin);
            assert!(
                measured <= tolerance,
                "asked {tolerance} m, the worst sample is {measured} m out"
            );
            assert!(
                tin.triangle_count() < 2 * (side - 1) * (side - 1),
                "and it is fewer triangles than the grid's"
            );
        }
    }

    /// **A looser tolerance is never more triangles**, or a budget cannot be
    /// set with the knob — and the count promised without building the mesh
    /// is the count built.
    #[test]
    fn loosening_the_tolerance_never_costs_more_triangles() {
        let side = 129;
        let heights = ridge(side);
        let grid = Grid::new(side, &heights).expect("a grid");
        let errors = Errors::of(&grid);
        let mut previous = usize::MAX;
        for tolerance in [0.05f32, 0.2, 0.5, 1.0, 4.0, 16.0, 64.0] {
            let tin = errors.mesh(tolerance);
            assert_eq!(
                errors.triangles_at(tolerance),
                tin.triangle_count(),
                "the count promised at {tolerance} m is the count built"
            );
            assert!(
                tin.triangle_count() <= previous,
                "{tolerance} m cost {} triangles against the tighter one's {previous}",
                tin.triangle_count()
            );
            previous = tin.triangle_count();
        }
        assert_eq!(
            errors.mesh(errors.worst()).triangle_count(),
            2,
            "at the worst error in the tile, the whole tile is two triangles"
        );
    }

    /// **Nothing hangs inside a tile.** A vertex on a neighbouring
    /// triangle's side is a tear: one triangle states the ground there and
    /// the other states the straight line between two points metres away.
    /// It is shut by taking the worst of both halves of a diamond, and this
    /// holds it shut.
    #[test]
    fn no_vertex_is_left_hanging_on_another_triangles_side() {
        let side = 65;
        let heights = ridge(side);
        let grid = Grid::new(side, &heights).expect("a grid");
        let errors = Errors::of(&grid);
        for tolerance in [0.1f32, 1.0, 5.0, 20.0] {
            let tin = errors.mesh(tolerance);
            for &v in &tin.points {
                for t in 0..tin.triangle_count() {
                    let k = tin.corners(t);
                    if k.contains(&v) {
                        continue;
                    }
                    let w = [
                        twice_area(k[1], k[2], v),
                        twice_area(k[2], k[0], v),
                        twice_area(k[0], k[1], v),
                    ];
                    assert!(
                        !(w.iter().all(|&x| x >= 0) || w.iter().all(|&x| x <= 0)),
                        "at {tolerance} m, {v:?} hangs on triangle {k:?}"
                    );
                }
            }
        }
    }

    /// **The mesh covers the tile, exactly once**: no gap for the ground to
    /// show through, no fold over itself, every triangle facing one way.
    #[test]
    fn the_triangles_cover_the_square_exactly_once() {
        let side = 65;
        let heights = ridge(side);
        let grid = Grid::new(side, &heights).expect("a grid");
        let errors = Errors::of(&grid);
        for tolerance in [0.05f32, 1.0, 10.0] {
            let tin = errors.mesh(tolerance);
            let steps = (side - 1) as i64;
            let total: i64 = (0..tin.triangle_count())
                .map(|t| {
                    let [a, b, c] = tin.corners(t);
                    twice_area(a, b, c)
                })
                .sum();
            assert!(
                (0..tin.triangle_count()).all(|t| {
                    let [a, b, c] = tin.corners(t);
                    twice_area(a, b, c) > 0
                }),
                "every triangle faces the same way"
            );
            assert_eq!(total, 2 * steps * steps, "the areas add up to the tile");
        }
    }

    /// **Every vertex is a point of the grid**, which is what lets the
    /// stitcher put a simplified side on one line with its neighbour's; and
    /// the four corners are always there for it to pin.
    #[test]
    fn every_vertex_is_a_point_of_the_grid() {
        let side = 65;
        let last = (side - 1) as u32;
        let heights = ridge(side);
        let grid = Grid::new(side, &heights).expect("a grid");
        let tin = Errors::of(&grid).mesh(2.0);
        for &(x, y) in &tin.points {
            assert!(x <= last && y <= last, "({x}, {y}) is off the grid");
        }
        for corner in [(0, 0), (last, 0), (last, last), (0, last)] {
            assert!(tin.points.contains(&corner), "the mesh keeps {corner:?}");
        }
    }

    /// **One error pass serves every tolerance**, which is why the expensive
    /// half may be done once a tile and the cheap half re-run as a camera
    /// moves.
    #[test]
    fn one_pass_serves_every_tolerance() {
        let side = 65;
        let heights = ridge(side);
        let grid = Grid::new(side, &heights).expect("a grid");
        let errors = Errors::of(&grid);
        assert_eq!(errors.mesh(1.0), errors.mesh(1.0));
        let fresh = Errors::of(&grid);
        assert_eq!(errors.mesh(0.3), fresh.mesh(0.3));
    }

    /// **The bounded pass is never optimistic.** It reads one number a
    /// node instead of measuring every sample, so it is far cheaper and it
    /// may say a triangle is worse than it is — it may never say it is
    /// better, because then a tolerance would be broken by the very thing
    /// that promised it. Measured on real relevé tiles it costs 30 to 45
    /// per cent more triangles and runs about five times faster.
    #[test]
    fn the_bounded_pass_is_never_under_the_measured_one() {
        let side = 129;
        let heights = ridge(side);
        let grid = Grid::new(side, &heights).expect("a grid");
        let measured = Errors::of(&grid);
        let bounded = Errors::bounded(&grid);
        for y in 0..side as u32 {
            for x in 0..side as u32 {
                assert!(
                    bounded.at((x, y)) >= measured.at((x, y)),
                    "the bound at ({x}, {y}) is under what was measured there"
                );
            }
        }
        for tolerance in [0.1f32, 1.0, 5.0] {
            let tin = bounded.mesh(tolerance);
            assert!(
                worst_error(&grid, &tin) <= tolerance,
                "the bounded mesh breaks its own tolerance at {tolerance} m"
            );
            assert!(
                tin.triangle_count() >= measured.mesh(tolerance).triangle_count(),
                "the bound cannot cost fewer triangles than the measurement"
            );
        }
    }

    /// **Ground that bends at every sample cannot be simplified, and this
    /// is not a fault.** It is worth a test because a run against exactly
    /// such ground was once read as a result: noise one sample wide held
    /// the mesh at the full grid whatever tolerance was asked, and that was
    /// taken for a plateau in the algorithm. Smooth ground at the same size
    /// cuts by a factor of sixteen — hundreds before a tile's border was
    /// set apart from its interior, and the border is now most of what a
    /// smooth tile keeps ([`border_set_apart`]).
    #[test]
    fn noise_a_sample_wide_cannot_be_simplified_and_smooth_ground_can() {
        let side = 129;
        let full = 2 * (side - 1) * (side - 1);
        let noisy = heights_of(side, |x, y| 4.0 * ((x * 7 + y * 13) % 11) as f32);
        let grid = Grid::new(side, &noisy).expect("a grid");
        let held = Errors::of(&grid).triangles_at(20.0);
        assert!(
            held > full / 2,
            "noise a sample wide holds the mesh near the full grid: {held} of {full}"
        );
        let smooth = ridge(side);
        let grid = Grid::new(side, &smooth).expect("a grid");
        let cut = Errors::of(&grid).triangles_at(20.0);
        assert!(
            cut < full / 16,
            "smooth ground at the same size cuts far below it: {cut} of {full}"
        );
    }

    /// **The pass is pure and sendable**, which is what lets a caller run it
    /// off the thread that draws and run tiles beside each other.
    #[test]
    fn the_pass_runs_off_the_calling_thread() {
        let heights = ridge(129);
        let meshes: Vec<usize> = std::thread::scope(|scope| {
            let hands: Vec<_> = (0..4)
                .map(|i| {
                    let heights = &heights;
                    scope.spawn(move || {
                        let grid = Grid::new(129, heights).expect("a grid");
                        Errors::of(&grid)
                            .mesh(0.5 * (i + 1) as f32)
                            .triangle_count()
                    })
                })
                .collect();
            hands
                .into_iter()
                .map(|h| h.join().expect("a tile"))
                .collect()
        });
        assert!(meshes.windows(2).all(|w| w[0] >= w[1]), "{meshes:?}");
    }

    /// **A reader asks for a grid the halving closes**, and never a wider
    /// one than it can hold: the relevé's 152 steps ask for 257 samples,
    /// the default 76 for 129, and a count already of that shape is left
    /// alone.
    #[test]
    fn the_side_asked_for_is_the_next_grid_the_halving_closes() {
        assert_eq!(grid_side_for(152), 257);
        assert_eq!(grid_side_for(76), 129);
        assert_eq!(grid_side_for(128), 129);
        assert_eq!(grid_side_for(256), 257);
        assert_eq!(grid_side_for(400), WIDEST_GRID);
        assert_eq!(grid_side_for(1), 3);
        for steps in [1u32, 4, 8, 60, 76, 100, 152, 200, 256, 999] {
            let side = grid_side_for(steps);
            assert!(
                Grid::new(side, &vec![0.0; side * side]).is_ok(),
                "{steps} steps asked for {side}"
            );
        }
    }

    /// **The south-west corner is vertex nought**, and the other three
    /// corners follow it: a cut mesh has an order of its own, and this is
    /// the one thing about it a reader may assume.
    #[test]
    fn the_corners_come_first_south_west_at_nought() {
        let side = 33usize;
        let heights = heights_of(side, |x, y| 3.0 * ((x * 5 + y * 3) % 7) as f32);
        let grid = Grid::new(side, &heights).expect("a grid");
        let last = side as u32 - 1;
        for tolerance in [0.0, 2.0, 1.0e6] {
            let tin = Errors::of(&grid).mesh(tolerance);
            assert_eq!(
                &tin.points[..4],
                &[(0, 0), (last, 0), (0, last), (last, last)],
                "tolerance {tolerance}"
            );
        }
    }

    /// **A tile's border is never cut, however coarse the tolerance** — so
    /// two neighbours of the same level, each cut from its own heights,
    /// still describe their shared edge with the same points.
    ///
    /// The ground opening along a tile edge is the fault this guards, and
    /// nothing downstream can close it: a vertex one side dropped has
    /// nothing on the other to weld to.
    #[test]
    fn a_tiles_border_is_kept_whole_at_every_tolerance() {
        let side = 33usize;
        // Ground that wants simplifying almost everywhere: flat but for one
        // bump well inside, so a coarse tolerance would drop nearly every
        // point if it were allowed to.
        let mut heights = vec![0.0f32; side * side];
        heights[17 * side + 17] = 40.0;
        let grid = Grid::new(side, &heights).expect("a grid");
        let errors = Errors::of(&grid);
        let last = side as u32 - 1;
        for tolerance in [0.0, 0.5, 5.0, 1.0e6] {
            let tin = errors.mesh(tolerance);
            let kept: std::collections::HashSet<Point> = tin.points.iter().copied().collect();
            for at in 0..=last {
                for point in [(at, 0), (at, last), (0, at), (last, at)] {
                    assert!(
                        kept.contains(&point),
                        "tolerance {tolerance}: the border lost {point:?}"
                    );
                }
            }
            // And the interior is still cut: a tolerance that coarse keeps
            // nowhere near the whole grid.
            assert!(
                tin.points.len() < side * side,
                "tolerance {tolerance} cut nothing at all"
            );
        }
        // The floor the border sets, and the ceiling a full grid is.
        let coarse = errors.mesh(1.0e6);
        assert!(
            coarse.triangles.len() > 4 * (side - 1),
            "a kept border is triangles: {}",
            coarse.triangles.len()
        );
        assert!(coarse.triangles.len() < 2 * (side - 1) * (side - 1));
    }

    /// A dome of radius `radius` steps, a metre a step.
    #[derive(Debug)]
    struct Dome {
        radius: f32,
    }

    impl LaidOn for Dome {
        fn facet_support_m(&self, corners: [Point; 3]) -> f32 {
            // A right facet's circumradius is half its hypotenuse, and a
            // dome stands over its plane by that squared over twice the
            // radius. The rise is the dome's to a part in its own radius,
            // which a test of a simplification need not carry.
            let span = |a: Point, b: Point| {
                let (x, y) = (a.0.abs_diff(b.0) as f32, a.1.abs_diff(b.1) as f32);
                x * x + y * y
            };
            let [a, b, c] = corners;
            let widest = span(a, b).max(span(b, c)).max(span(c, a));
            widest / (8.0 * self.radius)
        }
    }

    /// **A body only ever refuses to coarsen**: no point's error is under
    /// what the same heights give on a plane, so no vertex a flat grid keeps
    /// is dropped — and level ground, which a plane reduces to its rim, is
    /// cut until the dome is followed.
    #[test]
    fn a_body_only_ever_refuses_to_coarsen() {
        let side = 65;
        let dome = Dome { radius: 100.0 };
        for heights in [ridge(side), vec![0.0; side * side]] {
            let flat = Grid::new(side, &heights).expect("a grid");
            let curved = flat.laid_on(&dome);
            for pass in [Errors::of, Errors::bounded] {
                let (on_a_plane, on_the_dome) = (pass(&flat), pass(&curved));
                for y in 0..side as u32 {
                    for x in 0..side as u32 {
                        assert!(on_the_dome.at((x, y)) >= on_a_plane.at((x, y)));
                    }
                }
                for tolerance in [0.1f32, 1.0, 5.0] {
                    let kept = on_the_dome.mesh(tolerance).points;
                    for p in on_a_plane.mesh(tolerance).points {
                        assert!(kept.contains(&p), "{tolerance} m dropped {p:?}");
                    }
                }
            }
        }
        let level = vec![0.0; side * side];
        let flat = Grid::new(side, &level).expect("a grid");
        assert!(
            Errors::of(&flat.laid_on(&dome)).triangles_at(0.1)
                > Errors::of(&flat).triangles_at(0.1)
        );
    }

    /// **A body that cannot say keeps the span cut.**
    #[test]
    fn a_lift_that_is_no_number_coarsens_nothing() {
        let side = 17;
        let heights = vec![0.0; side * side];
        let grid = Grid::new(side, &heights).expect("a grid");
        let dome = Dome { radius: f32::NAN };
        for pass in [Errors::of, Errors::bounded] {
            assert_eq!(
                pass(&grid.laid_on(&dome)).triangles_at(1.0e9),
                2 * (side - 1) * (side - 1)
            );
        }
    }

    /// **The default states the tile at its own error, measured**, and off
    /// means off: the two things every host names, agreeing everywhere.
    #[test]
    fn the_default_is_the_tiles_own_error_measured_exactly() {
        let settings = Simplification::default();
        assert_eq!(settings.pass, Pass::Exact);
        assert_eq!(settings.tolerance, Tolerance::TimesOwnError(1.0));
        assert!(settings.cuts());
        assert_eq!(settings.metres(1.194), Some(1.194));
        let doubled = Simplification {
            tolerance: Tolerance::TimesOwnError(2.0),
            ..Simplification::default()
        };
        assert_eq!(doubled.metres(1.194), Some(2.388));
        assert!(!Simplification::off().cuts());
        assert_eq!(Simplification::off().metres(1.194), None);
        let heights = ridge(129);
        let grid = Grid::new(129, &heights).expect("a grid");
        assert!(Simplification::off().mesh(&grid, 1.0).is_none());
    }

    /// **Loosening the tolerance costs fewer triangles, and the fast pass
    /// more than the exact one** — the two dials a host turns, each in the
    /// direction it says.
    #[test]
    fn each_dial_moves_the_count_the_way_it_says() {
        let heights = ridge(129);
        let grid = Grid::new(129, &heights).expect("a grid");
        let count = |tolerance: f32, pass: Pass| {
            Simplification {
                tolerance: Tolerance::TimesOwnError(tolerance),
                pass,
                // The widest facet is its own test below: this one weighs
                // the two passes against each other, at one width.
                widest_facet: WidestFacet::Whole,
            }
            .mesh(&grid, 1.0)
            .expect("a mesh")
            .triangle_count()
        };
        let exact: Vec<usize> = [0.5, 1.0, 2.0, 4.0]
            .iter()
            .map(|&t| count(t, Pass::Exact))
            .collect();
        assert!(exact.windows(2).all(|w| w[0] >= w[1]), "{exact:?}");
        for &t in &[0.5f32, 1.0, 2.0, 4.0] {
            assert!(
                count(t, Pass::Fast) >= count(t, Pass::Exact),
                "at {t}: fast {} exact {}",
                count(t, Pass::Fast),
                count(t, Pass::Exact)
            );
        }
    }
}
