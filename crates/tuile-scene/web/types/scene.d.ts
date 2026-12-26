// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev
//
// GENERATED from the Rust model: the types of crates/tuile-scene, through
// their specta derive (feature `types`). Do not edit: change the model and run
//   TUILE_SCENE_WRITE_TYPES=1 cargo test -p tuile-scene --features types --test types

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
 * `camera`: in this version, one fixed pose.
 */
export type Camera =
  /**
   * The eye held at one pose for the whole scene.
   */
  | CameraPose;

export type CameraPose = {
  pose: Pose;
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
 * The word `daylight`.
 */
export type Daylight = "daylight";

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
  sky?: Sky;
  atmosphere?: Atmosphere;
  look?: Look;
  ground?: Ground;
  /**
   * Everything drawn, in order. This version reads `imagery` layers.
   */
  layers?: Layer[];
  camera?: Camera;
  /**
   * The authoring tool's own value: anything it keeps to edit the scene
   * again, never read by a player and outside the scene's digest.
   */
  authoring?: unknown;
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
  | KeysAngle;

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
  | KeysNumber;

/**
 * `ground`: the relief everything stands on.
 */
export type Ground = {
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
 * The language's extension interfaces (section 5b, "The extension
 * interfaces").
 */
export type Interface = "scalar-signal" | "pose-signal" | "constraint" | "layer" | "surface" | "medium" | "air" | "body" | "backdrop" | "format" | "provider" | "scale";

/**
 * The `keys` operator: `[time, value]` pairs, times strictly increasing,
 * at least one.
 */
export type KeysAngle = {
  /**
   * `[time, value]` pairs: seconds on the part's clock, then the value.
   */
  keys: [number, Degrees][];
};

/**
 * The `keys` operator: `[time, value]` pairs, times strictly increasing,
 * at least one.
 */
export type KeysNumber = {
  /**
   * `[time, value]` pairs: seconds on the part's clock, then the value.
   */
  keys: [number, number][];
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
  from: Provider;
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
   * A tileset: whether it is drawn; `true` when left out.
   */
  visible?: boolean;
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
  | "tileset";

/**
 * `look`.
 */
export type Look = {
  exposure_ev?: Exposure;
  /**
   * A power on the picture's luminance about middle grey.
   */
  contrast?: ExprNumber;
  /**
   * The picture's saturation.
   */
  saturation?: ExprNumber;
  white_balance?: WhiteBalance;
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
 * The word `off`.
 */
export type Off = "off";

/**
 * The type of a module's parameter: the language's value types (section
 * 4, "Values").
 */
export type ParamType = "number" | "angle" | "point" | "pose" | "colour" | "text" | "bool";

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
 * An eye and where it looks.
 */
export type Pose = {
  /**
   * Where the eye is.
   */
  eye: Place;
  /**
   * Degrees clockwise from true north, a full turn either way.
   */
  heading_deg: number;
  /**
   * Degrees of the line of sight below the horizon: 0 level, 90 straight
   * down, negative up.
   */
  pitch_deg: number;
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
  | ProviderAssetService;

export type ProviderAssetService = {
  "asset-service": AssetService;
};

export type ProviderCatalogue = {
  catalogue: string;
};

export type ProviderTiles = {
  tiles: Tiles;
};

export type ProviderUrl = {
  url: string;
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
 * The Sun: real, off, or set by hand.
 */
export type Sun =
  | Ephemeris
  /**
   * Set by hand: a direction that does not follow the date.
   */
  | Direction;

/**
 * `on` or `off`. Written as the words: the profile reads `on` and `off`
 * as strings, never as booleans.
 */
export type Switch = "on" | "off";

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
 * `time`: the scene's clock. This version reads its date, `at`, and a
 * constant `pace`.
 */
export type Time = {
  /**
   * The scene's date at the first picture; `now` by default.
   */
  at?: At;
  /**
   * Scene seconds for each shown second, at least 0: 1 is real time (the
   * default), 60 an hour a minute, 0 the world held while the pictures go
   * on. A constant in this version.
   */
  pace?: number;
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
