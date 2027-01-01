// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev
//
// GENERATED from the Rust model: the types of crates/tuile-scene, through
// their specta derive (feature `types`). Do not edit: change the model and run
//   TUILE_SCENE_WRITE_TYPES=1 cargo test -p tuile-scene --features types --test types

/**
 * The `add` operator: two arguments or more, summed number by number at
 * every instant. An angle sums as it is written — the short way round is
 * for moving between two angles, not for adding them.
 */
export type AddAngle = {
  add: ExprAngle[];
};

/**
 * The `add` operator: two arguments or more, summed number by number at
 * every instant. An angle sums as it is written — the short way round is
 * for moving between two angles, not for adding them.
 */
export type AddNumber = {
  add: ExprNumber[];
};

/**
 * The `add` operator: two arguments or more, summed number by number at
 * every instant. An angle sums as it is written — the short way round is
 * for moving between two angles, not for adding them.
 */
export type AddPlace = {
  add: ExprPlace[];
};

/**
 * An air.
 */
export type Air = {
  /**
   * A shipped atmosphere the rest overrides.
   */
  use?: Preset;
  /**
   * 1: after rain; 0: a hazy summer afternoon. The aerosols' amount, in
   * words an author tunes.
   */
  clarity?: ExprNumber;
  haze?: Haze;
  /**
   * Whether the air lifts what is near the horizon.
   */
  refraction?: Switch;
  /**
   * Whether distance fades and tints the ground.
   */
  aerial_perspective?: Switch;
  towns?: Towns;
  /**
   * The author's own composition of the air, given by a module
   * implementing `medium`.
   */
  medium?: Brought;
  /**
   * The author's own air, whole, given by a module implementing `air`.
   */
  air?: Brought;
};

/**
 * Where along a line: a share of its length, or metres from its start.
 */
export type Along =
  /**
   * From 0, the line's start, to 1, its end.
   */
  | number
  /**
   * `{ along_m: … }`: metres from the start, along the line.
   */
  | AlongMetres;

/**
 * `{ along_m: … }`.
 */
export type AlongMetres = {
  /**
   * Metres from the line's start, along it.
   */
  along_m: number;
};

/**
 * An argument given to a module's parameter: a literal of its type.
 */
export type Arg = boolean | number | string | Colour;

/**
 * An asset of an asset service: the service by the name the host gave it
 * (its address, account and credential are the host's configuration,
 * never the document's), and the asset's number in it.
 */
export type AssetService = {
  /**
   * The service, by the host's name for it: `[A-Za-z0-9._-]`.
   */
  service: string;
  /**
   * The asset's number in that service, at least 1.
   */
  asset: number;
};

/**
 * The scene's date at the first picture.
 */
export type At = string;

/**
 * `atmosphere`: `off`, or an air.
 */
export type Atmosphere =
  /**
   * No air: a globe in space light.
   */
  | Off
  | Air;

/**
 * The word `auto`.
 */
export type Auto = "auto";

/**
 * A body beyond the Sun, the Moon and the stars.
 */
export type Body = ConstantBody | BroughtBody;

/**
 * Something an author brings in place of a shipped part: a module and
 * the arguments it is called with.
 */
export type Brought = {
  module: Module;
  /**
   * Arguments, by parameter name; each names a declared parameter.
   */
  with?: { [key: string]: Arg };
};

/**
 * A body of the author's given by a module implementing `body`.
 */
export type BroughtBody = {
  name: string;
  module: Module;
  /**
   * Arguments, by parameter name; each names a declared parameter.
   */
  with?: { [key: string]: Arg };
};

/**
 * `camera`: a planned span — a pose or a follow — or several in sequence,
 * the field of view, the blend between spans and the clearance.
 */
export type Camera = {
  /**
   * The eye where the pose puts it, for the whole scene.
   */
  pose?: Pose;
  /**
   * The eye behind a subject, for the whole scene.
   */
  follow?: Follow;
  /**
   * Spans one after another, the first from the first picture, each to
   * its `until`.
   */
  then?: CameraSpan[];
  /**
   * Shown seconds each span of `then` takes over from the one before,
   * from the instant it starts; a cut when left out. The span before
   * goes on moving as it was: the view leaves it at its own speed and
   * joins the next at the next one's. Never longer than a span it leads
   * into. A span's own `blend_s` is its own.
   */
  blend_s?: number;
  /**
   * The eye's clearance over the ground, for every span.
   */
  clear?: Clear;
  /**
   * The picture's vertical field of view, degrees, more than 0 and less
   * than 180, on the shown clock; the host's own when left out.
   */
  field_deg?: ExprNumber;
  /**
   * The eye an author's module gives: the name in `define` of a module
   * that implements `pose-signal` ([`crate::signal`]). In place of
   * `pose`, `follow` and `then`.
   */
  use?: string;
  /**
   * The module's arguments, by the name of the parameter it declares.
   */
  with?: { [key: string]: unknown };
  /**
   * What the module reads of `define`, by the name it knows each by:
   * a line, a timed line or a place, as written.
   */
  inputs?: { [key: string]: Ref };
  /**
   * The module's film ends here: a chapter of `time`, or a shown second.
   * Its pictures are known before any code runs.
   */
  until?: Moment;
};

/**
 * One span of `then`: a pose or a follow, and when it ends.
 */
export type CameraSpan = {
  /**
   * The eye where the pose puts it.
   */
  pose?: Pose;
  /**
   * The eye behind a subject.
   */
  follow?: Follow;
  /**
   * When the span ends and the next one starts: a chapter of `time`, or
   * a shown second. Every span but the last states one; the last one's,
   * when stated, is the film's length. A span may end where the one
   * before it ends: it lasts no time and is never on the picture, and
   * the next one takes over from the one before it.
   */
  until?: Moment;
  /**
   * Shown seconds this span takes over from the one before, from the
   * instant it starts: the camera's `blend_s` when left out, 0 a cut.
   * Never longer than the span; not for the first one.
   */
  blend_s?: number;
};

/**
 * The eye's clearance over the ground.
 */
export type Clear = {
  /**
   * Metres the eye is held above the ground under it, at least 0. An eye
   * already higher is left where it is: the clearance only raises.
   */
  clearance_m: number;
  /**
   * The level of the terrain source its ground is read at, along the
   * eye's path and before anything is played ([`crate::clearance`]): the
   * relief a renderer has loaded, finer or coarser, never moves the eye.
   * Where the source stops short of it, the deepest it has.
   */
  level: number;
  /**
   * The time constant the raise is smoothed with, shown seconds, more
   * than 0: the eye rises before a ridge and comes down after it, never
   * under its clearance. Left out, it follows the ground as it is.
   */
  smooth_s?: number;
};

/**
 * A colour (section 4, "Values"): a hex string is sRGB, as every design
 * tool writes it; four numbers are linear red, green, blue and alpha.
 */
export type Colour =
  /**
   * `#rrggbb`, sRGB.
   */
  | string
  /**
   * `[r, g, b, a]`, linear; each channel at least zero, alpha at most one.
   */
  | [number, number, number, number];

/**
 * A body of the author's that answers where it is, how large and how
 * bright, and never moves with the date unless its expressions do.
 */
export type ConstantBody = {
  name: string;
  direction: Direction;
  /**
   * Its brightness, at least zero. The design gives it no unit yet.
   */
  radiance: ExprNumber;
  colour: Colour;
  /**
   * Its apparent diameter, in degrees: more than zero, at most 180.
   */
  size_deg: ExprNumber;
};

/**
 * The `course` operator.
 */
export type Course = {
  course: CourseArgs;
};

/**
 * `course`'s arguments: the direction in which a timed line is travelled,
 * at the instant of the scene. Through a dwell it is that of the place
 * stood at.
 */
export type CourseArgs = {
  /**
   * The timed line: written in place, or a `ref`.
   */
  of: Track;
  /**
   * Metres of the line the direction is read over, half behind the
   * place and half ahead, more than zero: the longer, the gentler the
   * heading turns. Left out, the direction is that of the segment the
   * place is on, and changes at once at each point of the line.
   */
  over_m?: number;
};

/**
 * The word `daylight`.
 */
export type Daylight = "daylight";

/**
 * What a name of `define` holds.
 */
export type Definition =
  /**
   * `{ line: … }`: a line, with no times.
   */
  | Line
  /**
   * `{ timed: … }`: a line given times.
   */
  | Timed
  /**
   * `{ extension: { id, version } }`: a host's extension, used by
   * layers of kind `extension` ([`crate::extension`]).
   */
  | ExtensionDefinition
  /**
   * `{ module: { from, digest, implements, params } }`: an author's
   * module, run by the host; a camera's `use` names one
   * ([`crate::signal`]).
   */
  | ModuleDefinition
  /**
   * A place, with a name or none.
   */
  | NamedPlace;

/**
 * An angle in degrees: any finite number, read modulo a turn, interpolated
 * the short way round.
 */
export type Degrees = number;

/**
 * A true direction in the sky, each angle an expression of scene time.
 */
export type Direction = {
  /**
   * Degrees clockwise from true north.
   */
  azimuth_deg: ExprAngle;
  /**
   * Degrees above the true horizon, -90 to 90.
   */
  elevation_deg: ExprNumber;
};

/**
 * A scene document: the root, with the parts this version reads.
 *
 * Read it from either notation ([`crate::from_json`], [`crate::from_yaml`])
 * or from a tree ([`Document::from_value`]); every refusal is a
 * [`SceneError`] naming its node.
 */
export type Document = {
  /**
   * The language's version: 0.
   */
  scene: number;
  time?: Time;
  /**
   * The parts several others read, by name: a line, a timed line, a
   * place. Each is read with `{ ref: name }`.
   */
  define?: { [key: string]: Definition };
  sky?: Sky;
  atmosphere?: Atmosphere;
  look?: Look;
  ground?: Ground;
  /**
   * Everything drawn, in order: this version reads `imagery`, `tileset`,
   * `trail`, `text` and `extension` layers.
   */
  layers?: Layer[];
  camera?: Camera;
  /**
   * What is to be made of the scene, not what the scene is: the size of
   * the picture, its rate, how it is sampled and how it is encoded.
   * Every value optional, and a host takes only what it can set.
   */
  picture?: Picture;
  /**
   * The authoring tool's own value: anything it keeps to edit the scene
   * again, never read by a player and outside the scene's digest.
   */
  authoring?: unknown;
};

/**
 * A layer shown from an instant of the film.
 */
export type During = {
  /**
   * A chapter of `time`, or a shown second.
   */
  from: Moment;
  /**
   * Seconds of picture it is shown for, more than zero.
   */
  for_s: number;
  /**
   * An imagery layer: the shown seconds it takes to come in from
   * nothing at `from`, and to go back to nothing at the end of its
   * `for_s`, at a constant rate; 0, a cut, when left out. At most half
   * of `for_s`.
   */
  fade_s?: number;
};

/**
 * How a key's value leaves it for the next key's.
 */
export type Ease =
  /**
   * At a constant rate: the speed changes at once at each key. The ease
   * of a key that writes none.
   */
  | "linear"
  /**
   * Starts at rest and comes to rest at the next key (a cubic with no
   * slope at either end).
   */
  | "smooth"
  /**
   * Through the key without stopping: a monotone cubic (Fritsch and
   * Carlson, 1980), whose speed carries across a key between two `pass`
   * stretches and whose value never leaves the interval between two
   * neighbouring keys. A key that is not between two `pass` stretches,
   * and the first and the last key, are passed at rest.
   */
  | "pass"
  /**
   * Holds the key's value and cuts to the next one at its time.
   */
  | "step";

/**
 * `picture.encode`: how the pictures are kept. The codec is a name the
 * host knows, not a name the language fixes — what a machine can encode
 * is the machine's, and a host refuses a name it has no encoder for.
 */
export type Encode = {
  /**
   * The encoder's name, as the host knows it.
   */
  codec?: string;
  /**
   * Megabits a second. Left out: the encoder's own, by the picture's
   * size.
   */
  mbps?: number;
};

/**
 * `real` or `off`.
 */
export type Ephemeris =
  /**
   * Where the body stands at the scene's date, by the engine's
   * ephemerides.
   */
  | "real"
  /**
   * No such body in the sky.
   */
  | "off";

/**
 * The exposure: the engine's own, or stops of the look's.
 */
export type Exposure =
  /**
   * The engine's own: its default stops and its camera's response to
   * the light.
   */
  | Auto
  /**
   * The look's stops, before the camera's response to the light (see
   * the crate's README: the design reads a number as a fixed exposure,
   * the engine as stops added to its own).
   */
  | ExprNumber;

/**
 * A property's value: a constant, or a function of the part's clock.
 */
export type ExprAngle =
  /**
   * A literal.
   */
  | Degrees
  /**
   * `{ keys: [[time, value], …] }`.
   */
  | KeysAngle
  /**
   * `{ add: [a, b, …] }`: its arguments summed, number by number.
   */
  | AddAngle
  /**
   * `{ mul: { of: a, by: n } }`: a value times a number.
   */
  | MulAngle
  /**
   * `{ lerp: { from: a, to: b, by: s } }`: a share of the way from one
   * value to another.
   */
  | LerpAngle;

/**
 * A property's value: a constant, or a function of the part's clock.
 */
export type ExprNumber =
  /**
   * A literal.
   */
  | number
  /**
   * `{ keys: [[time, value], …] }`.
   */
  | KeysNumber
  /**
   * `{ add: [a, b, …] }`: its arguments summed, number by number.
   */
  | AddNumber
  /**
   * `{ mul: { of: a, by: n } }`: a value times a number.
   */
  | MulNumber
  /**
   * `{ lerp: { from: a, to: b, by: s } }`: a share of the way from one
   * value to another.
   */
  | LerpNumber;

/**
 * A property's value: a constant, or a function of the part's clock.
 */
export type ExprPlace =
  /**
   * A literal.
   */
  | Place
  /**
   * `{ keys: [[time, value], …] }`.
   */
  | KeysPlace
  /**
   * `{ add: [a, b, …] }`: its arguments summed, number by number.
   */
  | AddPlace
  /**
   * `{ mul: { of: a, by: n } }`: a value times a number.
   */
  | MulPlace
  /**
   * `{ lerp: { from: a, to: b, by: s } }`: a share of the way from one
   * value to another.
   */
  | LerpPlace;

/**
 * `{ extension: { id, version } }` in `define`: a host's extension, by
 * its identifier and the version the scene was written for.
 */
export type ExtensionDefinition = {
  extension: ExtensionId;
};

/**
 * An extension, as a scene names it.
 */
export type ExtensionId = {
  /**
   * `owner.name`, lowercase.
   */
  id: string;
  /**
   * The major version the scene was written for, `"1"`, or a major and
   * the least minor it takes, `"1.2"`. A string, so that `1.10` is not
   * read as `1.1`.
   */
  version: string;
};

/**
 * The fields a layer may read of a place.
 */
export type Field =
  /**
   * The place's name.
   */
  | "name"
  /**
   * The place's height above the sea (the EGM96 geoid), to the metre,
   * with its unit: `3100 m`.
   */
  | "altitude_m";

/**
 * The eye behind a subject, at a distance, looking down at a pitch; the
 * gaze on the subject, or on a place of its own.
 */
export type Follow = {
  /**
   * What the camera follows.
   */
  subject: Track;
  /**
   * The direction the eye looks along, degrees clockwise from north: the
   * eye stands back from the subject against it.
   */
  heading_deg: Heading;
  /**
   * How far above the subject the eye stands, as the angle below the
   * horizon at which it sees the subject.
   */
  pitch_deg: ExprNumber;
  /**
   * Metres from the eye to the subject, more than zero.
   */
  distance_m: ExprNumber;
  /**
   * Where the eye looks; the subject when left out. The eye stays where
   * the subject, heading, pitch and distance put it: only the line of
   * sight changes.
   */
  look_at?: Gaze;
  /**
   * The authored seconds over which the subject's places are averaged
   * before the camera follows them, under a raised cosine centred on
   * each instant: a camera calmer than the subject it follows. More
   * than zero; the subject's own places when left out. Only the
   * camera's subject is smoothed: a trail of the same line is drawn as
   * it is.
   */
  smooth_s?: number;
};

/**
 * A gaze: a place to look at, or an offset from one.
 */
export type Gaze =
  /**
   * `{ offset: … }`.
   */
  | Offset
  /**
   * A place over time.
   */
  | Track;

/**
 * `{ get: … }`: a field of what the layer reads.
 */
export type Get = {
  get: Field;
};

/**
 * `ground`: the relief everything stands on.
 */
export type Ground = {
  from: Provider;
  /**
   * Reliefs surveyed from the air — a region's heights at a metre or
   * less a sample — **laid over** `from`, in order, the first that has
   * a tile serving it.
   *
   * Empty or left out, and nothing is laid: a scene asks for a survey
   * or goes without. None is ever laid unasked, because each is read a
   * box at a time from a service of its own and the ones that cover a
   * place answer many times over for a view that spans it.
   *
   * A survey is never the ground itself. It has no tile at all below
   * the level it begins at — level 12 for most, which is a few hundred
   * metres a tile — so a globe whose relief were a survey would have no
   * ground to draw anywhere outside its box and nothing coarse to draw
   * inside it: black, everywhere. Over the world's relief it is the
   * finer ground where it reaches, and the world's where it stops.
   */
  surveyed?: Surveyed[];
  /**
   * The name of the credential the host resolves for this source.
   */
  credential?: string;
  /**
   * Whose relief, as the picture must credit it.
   */
  attribution?: string;
};

/**
 * How the ground is lit.
 */
export type GroundLight =
  /**
   * Lit by the sun and the sky.
   */
  | "lit"
  /**
   * Flat, as the pictures are.
   */
  | "flat";

/**
 * A layer of haze and where it ends.
 */
export type Haze = {
  /**
   * How thick, at least zero. The design gives it no unit yet.
   */
  density: ExprNumber;
  /**
   * The height its top stands at, in metres.
   */
  top_m: ExprNumber;
};

/**
 * A heading: an angle expression, a turn, or the course of a timed line.
 */
export type Heading =
  /**
   * An angle, or `{ keys: … }` of angles, each read the short way.
   */
  | ExprAngle
  /**
   * `{ turn: … }`: a turn, which may go round more than once.
   */
  | Turn
  /**
   * `{ course: … }`: the direction a timed line is travelled along.
   */
  | Course;

/**
 * The language's extension interfaces (section 5b, "The extension
 * interfaces").
 */
export type Interface = "scalar-signal" | "pose-signal" | "constraint" | "layer" | "surface" | "medium" | "air" | "body" | "backdrop" | "format" | "provider" | "scale";

/**
 * One key: `[time, value]`, or `[time, value, ease]`.
 */
export type KeyAngle =
  /**
   * `[time, value]`: seconds on the part's clock, then the value, left
   * linearly for the next key.
   */
  | [number, Degrees]
  /**
   * `[time, value, ease]`: the value, left for the next key as the ease
   * says.
   */
  | [number, Degrees, Ease];

/**
 * One key: `[time, value]`, or `[time, value, ease]`.
 */
export type KeyNumber =
  /**
   * `[time, value]`: seconds on the part's clock, then the value, left
   * linearly for the next key.
   */
  | [number, number]
  /**
   * `[time, value, ease]`: the value, left for the next key as the ease
   * says.
   */
  | [number, number, Ease];

/**
 * One key: `[time, value]`, or `[time, value, ease]`.
 */
export type KeyPlace =
  /**
   * `[time, value]`: seconds on the part's clock, then the value, left
   * linearly for the next key.
   */
  | [number, Place]
  /**
   * `[time, value, ease]`: the value, left for the next key as the ease
   * says.
   */
  | [number, Place, Ease];

/**
 * One key: `[time, value]`, or `[time, value, ease]`.
 */
export type KeyWhen =
  /**
   * `[time, value]`: seconds on the part's clock, then the value, left
   * linearly for the next key.
   */
  | [number, When]
  /**
   * `[time, value, ease]`: the value, left for the next key as the ease
   * says.
   */
  | [number, When, Ease];

/**
 * The `keys` operator: keys whose times strictly increase, at least one.
 */
export type KeysAngle = {
  /**
   * `[time, value]` or `[time, value, ease]`: seconds on the part's
   * clock, the value, and how it leaves for the next key (`linear` when
   * none is written).
   */
  keys: KeyAngle[];
};

/**
 * The `keys` operator: keys whose times strictly increase, at least one.
 */
export type KeysNumber = {
  /**
   * `[time, value]` or `[time, value, ease]`: seconds on the part's
   * clock, the value, and how it leaves for the next key (`linear` when
   * none is written).
   */
  keys: KeyNumber[];
};

/**
 * The `keys` operator: keys whose times strictly increase, at least one.
 */
export type KeysPlace = {
  /**
   * `[time, value]` or `[time, value, ease]`: seconds on the part's
   * clock, the value, and how it leaves for the next key (`linear` when
   * none is written).
   */
  keys: KeyPlace[];
};

/**
 * The `keys` operator: keys whose times strictly increase, at least one.
 */
export type KeysWhen = {
  /**
   * `[time, value]` or `[time, value, ease]`: seconds on the part's
   * clock, the value, and how it leaves for the next key (`linear` when
   * none is written).
   */
  keys: KeyWhen[];
};

/**
 * One layer of `layers`.
 */
export type Layer = {
  /**
   * The layer's name, unique in the scene: `[A-Za-z0-9._-]`.
   */
  name: string;
  kind: LayerKind;
  /**
   * Where its content comes from; every kind but `extension` has one.
   */
  from?: Provider;
  /**
   * The name of the credential the host resolves for this source.
   */
  credential?: string;
  /**
   * Whose content, as the picture must credit it. Credits the source
   * itself carries (a tileset's, a catalogue entry's) are shown too.
   */
  attribution?: string;
  /**
   * An imagery layer: whether its pictures are a `photograph` (the
   * default) or a `reflectance`, the ground's own colour.
   */
  pictures?: Pictures;
  /**
   * Whether it is drawn, or for a trail and a text the event that shows
   * it for a time of the film; drawn throughout when left out.
   */
  visible?: Visible;
  /**
   * An imagery layer above the first: how much of it is laid over the
   * layers under it, from 0 (none) to 1 (all of it, the default), on
   * the shown clock. The first imagery layer is the ground and is drawn
   * whole.
   */
  opacity?: ExprNumber;
  /**
   * A tileset: how finely it is refined, more than 0; 1 when left out.
   * The screen-space error it is refined to is the host's threshold
   * divided by `detail`: 2 refines until errors are half as large, 0.5
   * stops at errors twice as large.
   */
  detail?: number;
  /**
   * A tileset: whether the ground under it is `replaced` by its content
   * (the default) or `kept`, its content standing on it.
   */
  ground?: TilesetGround;
  /**
   * A trail: its width in lines, thousandths of the picture's
   * height, more than 0: the same drawing on a phone and in a 4K film.
   */
  width_ln?: number;
  /**
   * A text: what it writes. A place with no name to `get` is written
   * nothing.
   */
  text?: TextOf;
  /**
   * A text: the height of its letters' em in lines, thousandths of the
   * picture's height, more than 0.
   */
  size_ln?: number;
  /**
   * A text: a second line under the first, as `text` writes it, at
   * three quarters of its size.
   */
  under?: TextOf;
  /**
   * A text: a line from its place up to its words.
   */
  stalk?: Stalk;
  /**
   * A trail or a text: its colour.
   */
  colour?: Colour;
  /**
   * An extension layer: the name of its extension in `define`.
   */
  use?: string;
  /**
   * An extension layer: its arguments, by the name of the parameter the
   * host's extension declares.
   */
  with?: { [key: string]: unknown };
};

/**
 * The kinds of layer this version reads.
 */
export type LayerKind =
  /**
   * Pictures by tile, draped on the ground.
   */
  | "imagery"
  /**
   * OGC 3D Tiles content, drawn over the globe: where it has content it
   * takes the ground's place, unless it says it stands on the ground
   * ([`TilesetGround`]); elsewhere the globe shows.
   */
  | "tileset"
  /**
   * A timed line of `define`, drawn up to the scene's clock: the route
   * as it is travelled.
   */
  | "trail"
  /**
   * A text at a place of `define`: its name.
   */
  | "text"
  /**
   * A use of a host's extension, declared in `define` and named by
   * `use`, with its arguments in `with` ([`crate::extension`]).
   */
  | "extension";

/**
 * The `lerp` operator: two values and the share of the way between them.
 */
export type LerpAngle = {
  lerp: LerpArgsAngle;
};

/**
 * `lerp`'s arguments. "Between" is the value's own: an angle goes the
 * short way round, a triple channel by channel, a number straight.
 */
export type LerpArgsAngle = {
  /**
   * The value at a share of nought.
   */
  from: ExprAngle;
  /**
   * The value at a share of one.
   */
  to: ExprAngle;
  /**
   * The share of the way, nought to one, on the same clock.
   */
  by: ExprNumber;
};

/**
 * `lerp`'s arguments. "Between" is the value's own: an angle goes the
 * short way round, a triple channel by channel, a number straight.
 */
export type LerpArgsNumber = {
  /**
   * The value at a share of nought.
   */
  from: ExprNumber;
  /**
   * The value at a share of one.
   */
  to: ExprNumber;
  /**
   * The share of the way, nought to one, on the same clock.
   */
  by: ExprNumber;
};

/**
 * `lerp`'s arguments. "Between" is the value's own: an angle goes the
 * short way round, a triple channel by channel, a number straight.
 */
export type LerpArgsPlace = {
  /**
   * The value at a share of nought.
   */
  from: ExprPlace;
  /**
   * The value at a share of one.
   */
  to: ExprPlace;
  /**
   * The share of the way, nought to one, on the same clock.
   */
  by: ExprNumber;
};

/**
 * The `lerp` operator: two values and the share of the way between them.
 */
export type LerpNumber = {
  lerp: LerpArgsNumber;
};

/**
 * The `lerp` operator: two values and the share of the way between them.
 */
export type LerpPlace = {
  lerp: LerpArgsPlace;
};

/**
 * A line: its points, each with its height.
 */
export type Line = {
  /**
   * `[lon, lat, height_m]`: WGS 84 degrees and metres above the
   * ellipsoid, at least two points.
   */
  line: [number, number, number][];
};

/**
 * A line read where one is needed: written in place, or a reference.
 */
export type LineSource =
  /**
   * `{ line: … }`.
   */
  | Line
  /**
   * `{ ref: name }`: a line of `define`. A compiled scene holds none.
   */
  | Ref;

/**
 * `look`.
 */
export type Look = {
  exposure_ev?: Exposure;
  /**
   * Stops the shot is opened by over what the camera meters; none when
   * left out. The whole picture takes it, where `exposure_ev` leaves a
   * ground that states the light it was photographed in as bright as it
   * was.
   */
  compensation_ev?: ExprNumber;
  /**
   * A power on the picture's luminance about middle grey.
   */
  contrast?: ExprNumber;
  /**
   * The picture's saturation.
   */
  saturation?: ExprNumber;
  white_balance?: WhiteBalance;
  /**
   * Photographs shaded rather than lit a second time; lit when left out.
   */
  photo_shade?: PhotoShade;
  ground?: GroundLight;
};

/**
 * A module: sandboxed code that implements one extension interface,
 * named by its digest.
 */
export type Module = {
  from: ModuleSource;
  /**
   * `sha256:` and 64 lowercase hexadecimal digits: the module's bytes.
   */
  digest: string;
  /**
   * The interface it implements, which must be the one its place takes.
   */
  implements: Interface;
  /**
   * The parameters it takes, by name.
   */
  params?: { [key: string]: ParamType };
};

/**
 * `{ module: … }` in `define`.
 */
export type ModuleDefinition = {
  module: Module;
};

/**
 * Where a module's bytes come from.
 */
export type ModuleSource = {
  /**
   * The address the module is fetched from. Its content is pinned by the
   * declaration's digest, so the address may change and the scene not.
   */
  url: string;
};

/**
 * An instant of the film: a shown second, or the chapter of
 * `time.chapters` at one.
 */
export type Moment =
  /**
   * Seconds of picture after the first one.
   */
  | number
  /**
   * A name of `time.chapters`.
   */
  | string;

/**
 * The `mul` operator: a value and the number it is multiplied by.
 */
export type MulAngle = {
  mul: MulArgsAngle;
};

/**
 * `mul`'s arguments. The factor is a number whatever the value is: an
 * angle times an angle has no meaning, an angle times a number has.
 */
export type MulArgsAngle = {
  /**
   * The value multiplied.
   */
  of: ExprAngle;
  /**
   * What it is multiplied by, on the same clock.
   */
  by: ExprNumber;
};

/**
 * `mul`'s arguments. The factor is a number whatever the value is: an
 * angle times an angle has no meaning, an angle times a number has.
 */
export type MulArgsNumber = {
  /**
   * The value multiplied.
   */
  of: ExprNumber;
  /**
   * What it is multiplied by, on the same clock.
   */
  by: ExprNumber;
};

/**
 * `mul`'s arguments. The factor is a number whatever the value is: an
 * angle times an angle has no meaning, an angle times a number has.
 */
export type MulArgsPlace = {
  /**
   * The value multiplied.
   */
  of: ExprPlace;
  /**
   * What it is multiplied by, on the same clock.
   */
  by: ExprNumber;
};

/**
 * The `mul` operator: a value and the number it is multiplied by.
 */
export type MulNumber = {
  mul: MulArgsNumber;
};

/**
 * The `mul` operator: a value and the number it is multiplied by.
 */
export type MulPlace = {
  mul: MulArgsPlace;
};

/**
 * A place of `define`: a place, and the name a layer may show there.
 */
export type NamedPlace = {
  /**
   * Degrees, east positive, -180 to 180.
   */
  lon: number;
  /**
   * Degrees, north positive, -90 to 90.
   */
  lat: number;
  /**
   * Metres above the WGS 84 ellipsoid.
   */
  height_m: number;
  /**
   * What the place is called: read by a `text` layer's `{ get: name }`.
   */
  name?: string;
};

/**
 * A `text` shown each time a timed line comes within a distance of its
 * place.
 */
export type Near = {
  /**
   * The timed line of `define` that comes near.
   */
  near: Ref;
  /**
   * Metres between the two places on the map, their heights left out,
   * more than zero.
   */
  within_m: number;
  /**
   * Seconds of picture it is shown for, more than zero.
   */
  for_s: number;
};

/**
 * The word `off`.
 */
export type Off = "off";

/**
 * The `offset` operator.
 */
export type Offset = {
  offset: OffsetArgs;
};

/**
 * `offset`'s arguments: a point, and metres from it in one of two frames.
 * `east_m` and `north_m` are along the local level at the point (east and
 * true north); `ahead_m` and `right_m` are along the level too, turned to
 * the camera's heading (`ahead_m` where the eye looks, `right_m` to its
 * right). The two pairs are never mixed. `up_m` is along the vertical of
 * the ellipsoid at the point, in both. Each number left out is 0; each is
 * an expression of the shown clock.
 */
export type OffsetArgs = {
  /**
   * The point the offset starts from: `subject`, the subject of the
   * `follow` it is in, or a place.
   */
  of: OffsetOf;
  up_m?: ExprNumber;
  east_m?: ExprNumber;
  north_m?: ExprNumber;
  ahead_m?: ExprNumber;
  right_m?: ExprNumber;
};

/**
 * Where an offset starts.
 */
export type OffsetOf =
  /**
   * The subject of the `follow` the offset is in.
   */
  | Subject
  /**
   * A place over time.
   */
  | Track;

/**
 * `time.pace`: how the scene's clock follows the shown one.
 */
export type Pace =
  /**
   * Scene seconds for each shown second, at least 0: 1 is real time, 60
   * an hour a minute, 0 the world held while the pictures go on.
   */
  | number
  /**
   * `{ keys: [[shown_s, when], …] }`: the scene's clock itself, the
   * instant of the scene at each shown second — seconds after
   * `time.at`, or a date. It starts at `time.at` (0 at the first
   * picture) and never goes back; a flat stretch holds the world while
   * the pictures go on. Every ease keeps it between its keys, so an
   * eased clock never runs backwards either; after the last key the
   * world holds.
   */
  | KeysWhen
  /**
   * `{ use: name }`: the scene's instant at each picture is the one the
   * camera's module gives ([`crate::signal::SignalFrame::at_unix`]);
   * `name` is the camera's `use`.
   */
  | UsePace;

/**
 * The type of a module's parameter: the language's value types (section
 * 4, "Values").
 */
export type ParamType = "number" | "angle" | "point" | "pose" | "colour" | "text" | "bool" | "data";

/**
 * One part of a `text` written in parts.
 */
export type Part =
  /**
   * These words.
   */
  | string
  /**
   * A field of the place.
   */
  | Get;

/**
 * How a photograph draped over the ground is shaded: its own picture under
 * a reference light, darkened where the light there is less, in place of
 * being lit a second time as a reflectance. `{}` shades it by the values
 * given here, which are the engine's (`tuile_atmosphere::PhotoShade`),
 * chosen by eye and not calibrated. A layer whose `pictures` are a
 * reflectance is lit all the same.
 */
export type PhotoShade = {
  /**
   * How much of its own facing the ground takes: 0 shades a slope as
   * level ground, 1 as its facet alone; 0.5 when left out.
   */
  own_facing?: number;
  /**
   * The most the light on a slope facing the sun may gain over the
   * reference's, a ratio of 1 or more; 1.5 when left out.
   */
  most_gain?: number;
  /**
   * How much of the shade's colour shaded ground takes, from 0, grey, to
   * 1; 0.8 when left out.
   */
  shade_tint?: number;
  /**
   * The same for ground the sun lights more than the reference; 0.25
   * when left out.
   */
  sunlit_tint?: number;
  /**
   * How much of the light's own colour the picture takes, from 0, grey,
   * to 1; 0.5 when left out.
   */
  light_colour?: number;
  /**
   * The sine of the least height of the sun the reference ground is lit
   * by, 0 to 1; 0.5, a sun 30 degrees up, when left out.
   */
  reference_facing?: number;
  /**
   * The cosine of the sun on a facet over which its direct light fades
   * in, more than 0 and at most 1; 0.25 when left out.
   */
  terminator?: number;
  /**
   * The two gains between which the tint goes from the shade's to the
   * sunlit ground's, the first below the second; 0.7 and 1.1 when left
   * out.
   */
  highlight?: [number, number];
};

/**
 * `picture`: what is to be made of the scene. Nothing here describes the
 * world — it is the picture the world is drawn into, and every mode of
 * drawing makes one: a film of a stated size and rate, a window, a
 * recording. Each value is optional, and a host that cannot set one says
 * so at its node rather than drop it ([`crate::host::picture`]).
 *
 * Expressions are not read here: one picture is made of a whole scene,
 * and a size that changed halfway through would be two films.
 */
export type Picture = {
  /**
   * The picture's width in pixels.
   */
  width_px?: number;
  /**
   * The picture's height in pixels.
   */
  height_px?: number;
  /**
   * Pictures a second. The shown clock is this one: a film of 24 and a
   * film of 60 show the same seconds, with different pictures in them.
   */
  fps?: number;
  /**
   * Samples a pixel, on a side: 2 draws four samples for each pixel of
   * the picture and resolves them.
   */
  samples?: number;
  /**
   * The largest screen-space error, in pixels of this picture, that the
   * selection leaves on screen: the smaller, the finer the ground it
   * climbs down to.
   */
  error_px?: number;
  /**
   * How the pictures are encoded, for a host that records them. A host
   * that shows them and keeps none refuses this node.
   */
  encode?: Encode;
};

/**
 * What an imagery layer's pictures are: `pictures:` of an `imagery` layer.
 * The words say what a pixel holds, and `reflectance` rather than
 * "albedo", which in this language is one number, the light the whole
 * ground sends back to the air (`atmosphere`'s `ground_albedo`).
 */
export type Pictures =
  /**
   * Photographs, which carry the light and the shade of the day they
   * were taken. The default.
   */
  | "photograph"
  /**
   * The ground's own colour, with no light in it: lit by the scene's sky
   * and Sun alone.
   */
  | "reflectance";

/**
 * A place: WGS 84 longitude and latitude in degrees, and a height in
 * metres above the ellipsoid.
 */
export type Place = {
  /**
   * Degrees, east positive, -180 to 180.
   */
  lon: number;
  /**
   * Degrees, north positive, -90 to 90.
   */
  lat: number;
  /**
   * Metres above the WGS 84 ellipsoid. Not above the ground: the relief
   * is a source, not known when the document is read.
   */
  height_m: number;
};

/**
 * An eye and where it looks, each an expression of the shown clock.
 */
export type Pose = {
  /**
   * Where the eye is.
   */
  eye: Track;
  /**
   * Degrees clockwise from true north, a full turn either way, or a
   * `turn`.
   */
  heading_deg: Heading;
  /**
   * Degrees of the line of sight below the horizon: 0 level, 90 straight
   * down, negative up.
   */
  pitch_deg: ExprNumber;
};

/**
 * A shipped atmosphere, by name: a partial overlay of the defaults, as
 * the calibration file's `[[preset]]` entries are.
 */
export type Preset =
  /**
   * After rain, all but free of aerosols: the engine's
   * `AtmosphereParams::clear`.
   */
  | "clear"
  /**
   * A hazy summer's day: the engine's `AtmosphereParams::hazy`.
   */
  | "hazy";

/**
 * Where a source comes from: its provider, and that provider's own way of
 * naming the thing.
 */
export type Provider =
  /**
   * An address that speaks a protocol the engine knows: for the ground,
   * a quantized-mesh terrain's `layer.json`.
   */
  | ProviderUrl
  /**
   * Imagery from a URL template.
   */
  | ProviderTiles
  /**
   * The id of an entry of the source catalogue the host loaded:
   * lower case, `[a-z0-9._-]`.
   */
  | ProviderCatalogue
  /**
   * An asset of an asset service the host configured.
   */
  | ProviderAssetService
  /**
   * A name of `define`: the timed line a `trail` draws, the place a
   * `text` stands at.
   */
  | ProviderRef;

export type ProviderAssetService = {
  "asset-service": AssetService;
};

export type ProviderCatalogue = {
  catalogue: string;
};

export type ProviderRef = {
  ref: string;
};

export type ProviderTiles = {
  tiles: Tiles;
};

export type ProviderUrl = {
  url: string;
};

/**
 * `{ ref: name }`: what `define` holds under that name.
 */
export type Ref = {
  /**
   * A name of `define`.
   */
  ref: string;
};

/**
 * A tiling scheme of an imagery template.
 */
export type Scheme =
  /**
   * Web Mercator (EPSG:3857), one tile at level 0, row 0 in the north.
   */
  | "webmercator"
  /**
   * Geographic (EPSG:4326), two tiles at level 0, row 0 in the north.
   */
  | "geographic";

/**
 * `sky`.
 */
export type Sky = {
  /**
   * The Sun: `real` by default.
   */
  sun?: Sun;
  /**
   * The Moon: `real` by default when the Sun is real; `off` by default
   * when the Sun is set by hand or off — a document that sets the Sun by
   * hand keeps a Moon only if it sets that too.
   */
  moon?: Ephemeris;
  /**
   * The shipped star catalogue: `on` by default, `off` by default when a
   * backdrop replaces it.
   */
  stars?: Switch;
  /**
   * Bodies the author adds, each under its own name.
   */
  bodies?: Body[];
  /**
   * What arrives from beyond the air where no body is, brought by the
   * author in place of the stars.
   */
  backdrop?: Brought;
};

/**
 * `stalk`: a line from a name's place up to its words, drawn in the
 * picture, in the text's colour.
 */
export type Stalk = {
  /**
   * How tall, in lines (thousandths of the picture's height), more
   * than 0: the words stand that far above the place.
   */
  length_ln: number;
  /**
   * How wide, in lines, more than 0; 2 when left out.
   */
  width_ln?: number;
};

/**
 * A stop: `[where, when]`.
 */
export type Stop = [Along, When];

/**
 * The word `subject`.
 */
export type Subject = "subject";

/**
 * The Sun: real, off, or set by hand.
 */
export type Sun =
  | Ephemeris
  /**
   * Set by hand: a direction that does not follow the date.
   */
  | Direction;

/**
 * One surveyed relief laid over the ground ([`Ground::surveyed`]).
 */
export type Surveyed = {
  from: Provider;
  /**
   * The name of the credential the host resolves for this source.
   */
  credential?: string;
  /**
   * Whose relief, as the picture must credit it.
   */
  attribution?: string;
};

/**
 * `on` or `off`. Written as the words: the profile reads `on` and `off`
 * as strings, never as booleans.
 */
export type Switch = "on" | "off";

/**
 * `text`: what a `text` layer writes.
 */
export type TextOf =
  /**
   * These words.
   */
  | string
  /**
   * `{ get: name }` or `{ get: altitude_m }`: a field of the place,
   * when it has one.
   */
  | Get
  /**
   * Words and fields, written one after the other on one line:
   * `[{ get: name }, " ", { get: altitude_m }]`. Nothing is written
   * when a field is missing.
   */
  | Part[];

/**
 * Imagery from a URL template.
 */
export type Tiles = {
  /**
   * An `http` or `https` address naming `{z}`, `{x}` and `{y}`.
   */
  template: string;
  /**
   * `webmercator` when left out.
   */
  scheme?: Scheme;
  /**
   * The first and last level the template serves, each from 0 to 30.
   * Deeper than the last, its tiles are stretched.
   */
  levels?: [number, number];
};

/**
 * What a tileset does to the ground under it: `ground:` of a `tileset`
 * layer.
 */
export type TilesetGround =
  /**
   * Its content is the surface where it has content — a mesh of the
   * whole of it, the ground and what stands on it — and the ground under
   * it, drawn where its tiles have not arrived, is refined coarser. The
   * default.
   */
  | "replaced"
  /**
   * Its content stands on the ground — trees, buildings — and the ground
   * between them is refined as finely as anywhere else.
   */
  | "kept";

/**
 * `time`: the scene's clock. This version reads its date, `at`, its
 * `pace` — a constant, or keys of the clock — its `chapters`, and
 * `settle_s`, the ending that comes to rest.
 */
export type Time = {
  /**
   * The scene's date at the first picture; `now` by default.
   */
  at?: At;
  /**
   * How the scene's clock follows the shown one: scene seconds for each
   * shown second (1, real time, by default), or the clock's keys.
   */
  pace?: Pace;
  /**
   * Named instants of the film: shown seconds, by name. A span of the
   * camera ends at one, a layer appears at one.
   */
  chapters?: { [key: string]: number };
  /**
   * The shown seconds over which the film comes to rest. Every clock
   * the document states — the camera's, the subject's, the scene's and
   * so the Sun's, the layers' — slows over them at one constant rate,
   * from its own speed to a standstill on the last picture: the last
   * `settle_s` shown seconds cover half as many authored ones, and the
   * film is `settle_s / 2` seconds longer than its camera's last span.
   * Every second the document writes is an authored one. It needs the
   * camera's length, and at most twice it.
   */
  settle_s?: number;
};

/**
 * The `timed` operator: a line given times by the author's stops.
 */
export type Timed = {
  timed: TimedArgs;
};

/**
 * `timed`'s arguments.
 */
export type TimedArgs = {
  /**
   * The line travelled: written in place, or named in `define`.
   */
  of: LineSource;
  /**
   * `[where, when]`: where along the line the subject is at an instant
   * of the scene. The places never go back and the instants strictly
   * increase; two stops at one place are a dwell, the subject standing
   * there while the world's clock goes on. Between two stops the
   * subject moves at a constant speed along the line; before the first
   * and after the last it stands at their place. On the scene's clock;
   * `along` and `along_m` say it on the shown one instead.
   */
  stops?: Stop[];
  /**
   * Where along the line the subject is at each authored second, as a
   * share of its length from 0 (its start) to 1 (its end): a constant,
   * or `{ keys: [[shown_s, share, ease], …] }` on the shown clock, each
   * key's ease carrying the subject to the next. The share never goes
   * back; a key that repeats the one before holds the subject there
   * while the world's clock (`time.pace`) goes on. In place of `stops`.
   */
  along?: ExprNumber;
  /**
   * `along` in metres from the line's start, within its length.
   */
  along_m?: ExprNumber;
};

/**
 * The lights of towns at night.
 */
export type Towns = {
  /**
   * How bright, at least zero.
   */
  glow: ExprNumber;
};

/**
 * A place over time: a constant place, keys of places on the shown clock,
 * a line timed by stops on the scene's clock, or a reference to one.
 */
export type Track =
  /**
   * A place, or `{ keys: [[shown_s, place], …] }`.
   */
  | ExprPlace
  /**
   * `{ timed: { of: { line: … }, stops: … } }`.
   */
  | Timed
  /**
   * `{ ref: name }`: a place or a timed line of `define`. A compiled
   * scene holds none.
   */
  | Ref;

/**
 * The `turn` operator.
 */
export type Turn = {
  turn: TurnArgs;
};

/**
 * `turn`'s arguments: where it starts from, when, and how much it turns —
 * a rate, or a number of turns over a time. A turn is a plain number of
 * degrees, never read the short way: one turn and a half is 540°.
 */
export type TurnArgs = {
  /**
   * The heading the turn starts from. An angle, or an expression the
   * heading follows until the turn starts and turns from where it then
   * is: one movement, never a swing back to a stated bearing. Left out,
   * in a span of `then`, the heading the span before ends with, read
   * once.
   */
  from_deg?: ExprAngle;
  /**
   * Shown seconds at which the turn starts; the start of its span when
   * left out, 0 for a camera of one span.
   */
  start_s?: number;
  /**
   * Degrees a second, clockwise positive, for as long as the camera
   * lasts.
   */
  rate_deg_s?: number;
  /**
   * Whole turns or parts of one, clockwise positive, made at a constant
   * rate over `over_s`; the heading then holds.
   */
  turns?: number;
  /**
   * The seconds `turns` take, more than zero.
   */
  over_s?: number;
};

/**
 * `{ use: name }` of `time.pace`.
 */
export type UsePace = {
  /**
   * The camera's module, by its name in `define`.
   */
  use: string;
};

/**
 * `visible`: whether a layer is drawn, or the event that shows it for a
 * time of the film. Left out, it is drawn for the whole of it.
 *
 * An event is the one place where a layer in the world reads the shown
 * clock: `for_s` is seconds of picture, whatever the pace of the scene.
 */
export type Visible =
  /**
   * Drawn, or not.
   */
  | boolean
  /**
   * `{ near, within_m, for_s }`: from when a timed line comes near.
   */
  | Near
  /**
   * `{ from, for_s }`: from an instant of the film.
   */
  | During;

/**
 * An instant of the scene: seconds after `time.at`, or a date.
 */
export type When =
  /**
   * Scene seconds after `time.at`.
   */
  | number
  /**
   * An RFC 3339 instant with its zone; `time.at` must then be one too.
   */
  | At;

/**
 * The white balance, under the camera's own adaptation to the light.
 */
export type WhiteBalance =
  /**
   * No correction of the look's: the engine's default, gains of one.
   */
  | Daylight
  /**
   * Linear gains, red, green, blue, each more than zero.
   */
  | [number, number, number];
