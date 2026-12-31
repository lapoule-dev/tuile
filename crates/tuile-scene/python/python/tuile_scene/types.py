# SPDX-License-Identifier: MIT OR Apache-2.0
# Copyright (c) lapoule.dev
#
# GENERATED from the Rust model: the types of crates/tuile-scene, through
# their specta derive (feature `types`). Do not edit: change the model and run
#   TUILE_SCENE_WRITE_TYPES=1 cargo test -p tuile-scene --features types --test types

from __future__ import annotations

from typing import Literal

from typing_extensions import NotRequired, TypeAlias, TypedDict


Degrees: TypeAlias = "float"
"""
An angle in degrees: any finite number, read modulo a turn, interpolated
the short way round.
"""


Ease: TypeAlias = "Literal['linear', 'smooth', 'pass', 'step']"
"""
How a key's value leaves it for the next key's.

- ``Literal['linear']``: At a constant rate: the speed changes at once at each key. The ease of a key that writes none.

- ``Literal['smooth']``: Starts at rest and comes to rest at the next key (a cubic with no slope at either end).

- ``Literal['pass']``: Through the key without stopping: a monotone cubic (Fritsch and Carlson, 1980), whose speed carries across a key between two `pass` stretches and whose value never leaves the interval between two neighbouring keys. A key that is not between two `pass` stretches, and the first and the last key, are passed at rest.

- ``Literal['step']``: Holds the key's value and cuts to the next one at its time.
"""


KeyAngle: TypeAlias = "tuple[float, Degrees] | tuple[float, Degrees, Ease]"
"""
One key: `[time, value]`, or `[time, value, ease]`.

- ``tuple[float, Degrees]``: `[time, value]`: seconds on the part's clock, then the value, left linearly for the next key.

- ``tuple[float, Degrees, Ease]``: `[time, value, ease]`: the value, left for the next key as the ease says.
"""


class KeysAngle(TypedDict, closed=True):
    """
    The `keys` operator: keys whose times strictly increase, at least one.
    """
    keys: list[KeyAngle]
    """
    `[time, value]` or `[time, value, ease]`: seconds on the part's
    clock, the value, and how it leaves for the next key (`linear` when
    none is written).
    """


class AddNumber(TypedDict, closed=True):
    """
    The `add` operator: two arguments or more, summed number by number at
    every instant. An angle sums as it is written — the short way round is
    for moving between two angles, not for adding them.
    """
    add: list[ExprNumber]


KeyNumber: TypeAlias = "tuple[float, float] | tuple[float, float, Ease]"
"""
One key: `[time, value]`, or `[time, value, ease]`.

- ``tuple[float, float]``: `[time, value]`: seconds on the part's clock, then the value, left linearly for the next key.

- ``tuple[float, float, Ease]``: `[time, value, ease]`: the value, left for the next key as the ease says.
"""


class KeysNumber(TypedDict, closed=True):
    """
    The `keys` operator: keys whose times strictly increase, at least one.
    """
    keys: list[KeyNumber]
    """
    `[time, value]` or `[time, value, ease]`: seconds on the part's
    clock, the value, and how it leaves for the next key (`linear` when
    none is written).
    """


LerpArgsNumber = TypedDict(
    'LerpArgsNumber',
    {
        'from': 'ExprNumber',
        'to': 'ExprNumber',
        'by': 'ExprNumber',
    },
    closed=True,
)
"""
`lerp`'s arguments. "Between" is the value's own: an angle goes the
short way round, a triple channel by channel, a number straight.
"""


class LerpNumber(TypedDict, closed=True):
    """
    The `lerp` operator: two values and the share of the way between them.
    """
    lerp: LerpArgsNumber


class MulArgsNumber(TypedDict, closed=True):
    """
    `mul`'s arguments. The factor is a number whatever the value is: an
    angle times an angle has no meaning, an angle times a number has.
    """
    of: ExprNumber
    """
    The value multiplied.
    """
    by: ExprNumber
    """
    What it is multiplied by, on the same clock.
    """


class MulNumber(TypedDict, closed=True):
    """
    The `mul` operator: a value and the number it is multiplied by.
    """
    mul: MulArgsNumber


ExprNumber: TypeAlias = "float | KeysNumber | AddNumber | MulNumber | LerpNumber"
"""
A property's value: a constant, or a function of the part's clock.

- ``float``: A literal.

- ``KeysNumber``: `{ keys: [[time, value], …] }`.

- ``AddNumber``: `{ add: [a, b, …] }`: its arguments summed, number by number.

- ``MulNumber``: `{ mul: { of: a, by: n } }`: a value times a number.

- ``LerpNumber``: `{ lerp: { from: a, to: b, by: s } }`: a share of the way from one value to another.
"""


LerpArgsAngle = TypedDict(
    'LerpArgsAngle',
    {
        'from': 'ExprAngle',
        'to': 'ExprAngle',
        'by': 'ExprNumber',
    },
    closed=True,
)
"""
`lerp`'s arguments. "Between" is the value's own: an angle goes the
short way round, a triple channel by channel, a number straight.
"""


class LerpAngle(TypedDict, closed=True):
    """
    The `lerp` operator: two values and the share of the way between them.
    """
    lerp: LerpArgsAngle


class MulArgsAngle(TypedDict, closed=True):
    """
    `mul`'s arguments. The factor is a number whatever the value is: an
    angle times an angle has no meaning, an angle times a number has.
    """
    of: ExprAngle
    """
    The value multiplied.
    """
    by: ExprNumber
    """
    What it is multiplied by, on the same clock.
    """


class MulAngle(TypedDict, closed=True):
    """
    The `mul` operator: a value and the number it is multiplied by.
    """
    mul: MulArgsAngle


ExprAngle: TypeAlias = "Degrees | KeysAngle | AddAngle | MulAngle | LerpAngle"
"""
A property's value: a constant, or a function of the part's clock.

- ``Degrees``: A literal.

- ``KeysAngle``: `{ keys: [[time, value], …] }`.

- ``AddAngle``: `{ add: [a, b, …] }`: its arguments summed, number by number.

- ``MulAngle``: `{ mul: { of: a, by: n } }`: a value times a number.

- ``LerpAngle``: `{ lerp: { from: a, to: b, by: s } }`: a share of the way from one value to another.
"""


class AddAngle(TypedDict, closed=True):
    """
    The `add` operator: two arguments or more, summed number by number at
    every instant. An angle sums as it is written — the short way round is
    for moving between two angles, not for adding them.
    """
    add: list[ExprAngle]


class Place(TypedDict, closed=True):
    """
    A place: WGS 84 longitude and latitude in degrees, and a height in
    metres above the ellipsoid.
    """
    lon: float
    """
    Degrees, east positive, -180 to 180.
    """
    lat: float
    """
    Degrees, north positive, -90 to 90.
    """
    height_m: float
    """
    Metres above the WGS 84 ellipsoid. Not above the ground: the relief
    is a source, not known when the document is read.
    """


KeyPlace: TypeAlias = "tuple[float, Place] | tuple[float, Place, Ease]"
"""
One key: `[time, value]`, or `[time, value, ease]`.

- ``tuple[float, Place]``: `[time, value]`: seconds on the part's clock, then the value, left linearly for the next key.

- ``tuple[float, Place, Ease]``: `[time, value, ease]`: the value, left for the next key as the ease says.
"""


class KeysPlace(TypedDict, closed=True):
    """
    The `keys` operator: keys whose times strictly increase, at least one.
    """
    keys: list[KeyPlace]
    """
    `[time, value]` or `[time, value, ease]`: seconds on the part's
    clock, the value, and how it leaves for the next key (`linear` when
    none is written).
    """


LerpArgsPlace = TypedDict(
    'LerpArgsPlace',
    {
        'from': 'ExprPlace',
        'to': 'ExprPlace',
        'by': 'ExprNumber',
    },
    closed=True,
)
"""
`lerp`'s arguments. "Between" is the value's own: an angle goes the
short way round, a triple channel by channel, a number straight.
"""


class LerpPlace(TypedDict, closed=True):
    """
    The `lerp` operator: two values and the share of the way between them.
    """
    lerp: LerpArgsPlace


class MulArgsPlace(TypedDict, closed=True):
    """
    `mul`'s arguments. The factor is a number whatever the value is: an
    angle times an angle has no meaning, an angle times a number has.
    """
    of: ExprPlace
    """
    The value multiplied.
    """
    by: ExprNumber
    """
    What it is multiplied by, on the same clock.
    """


class MulPlace(TypedDict, closed=True):
    """
    The `mul` operator: a value and the number it is multiplied by.
    """
    mul: MulArgsPlace


ExprPlace: TypeAlias = "Place | KeysPlace | AddPlace | MulPlace | LerpPlace"
"""
A property's value: a constant, or a function of the part's clock.

- ``Place``: A literal.

- ``KeysPlace``: `{ keys: [[time, value], …] }`.

- ``AddPlace``: `{ add: [a, b, …] }`: its arguments summed, number by number.

- ``MulPlace``: `{ mul: { of: a, by: n } }`: a value times a number.

- ``LerpPlace``: `{ lerp: { from: a, to: b, by: s } }`: a share of the way from one value to another.
"""


class AddPlace(TypedDict, closed=True):
    """
    The `add` operator: two arguments or more, summed number by number at
    every instant. An angle sums as it is written — the short way round is
    for moving between two angles, not for adding them.
    """
    add: list[ExprPlace]


Colour: TypeAlias = "str | tuple[float, float, float, float]"
"""
A colour (section 4, "Values"): a hex string is sRGB, as every design
tool writes it; four numbers are linear red, green, blue and alpha.

- ``str``: `#rrggbb`, sRGB.

- ``tuple[float, float, float, float]``: `[r, g, b, a]`, linear; each channel at least zero, alpha at most one.
"""


Arg: TypeAlias = "bool | float | str | Colour"
"""
An argument given to a module's parameter: a literal of its type.
"""


Interface: TypeAlias = "Literal['scalar-signal', 'pose-signal', 'constraint', 'layer', 'surface', 'medium', 'air', 'body', 'backdrop', 'format', 'provider', 'scale']"
"""
The language's extension interfaces (section 5b, "The extension
interfaces").
"""


class ModuleSource(TypedDict, closed=True):
    """
    Where a module's bytes come from.
    """
    url: str
    """
    The address the module is fetched from. Its content is pinned by the
    declaration's digest, so the address may change and the scene not.
    """


ParamType: TypeAlias = "Literal['number', 'angle', 'point', 'pose', 'colour', 'text', 'bool', 'data']"
"""
The type of a module's parameter: the language's value types (section
4, "Values").
"""


Module = TypedDict(
    'Module',
    {
        'from': 'ModuleSource',
        'digest': 'str',
        'implements': 'Interface',
        'params': 'NotRequired[dict[str, ParamType]]',
    },
    closed=True,
)
"""
A module: sandboxed code that implements one extension interface,
named by its digest.
"""


Brought = TypedDict(
    'Brought',
    {
        'module': 'Module',
        'with': 'NotRequired[dict[str, Arg]]',
    },
    closed=True,
)
"""
Something an author brings in place of a shipped part: a module and
the arguments it is called with.
"""


class Haze(TypedDict, closed=True):
    """
    A layer of haze and where it ends.
    """
    density: ExprNumber
    """
    How thick, at least zero. The design gives it no unit yet.
    """
    top_m: ExprNumber
    """
    The height its top stands at, in metres.
    """


Preset: TypeAlias = "Literal['clear', 'hazy']"
"""
A shipped atmosphere, by name: a partial overlay of the defaults, as
the calibration file's `[[preset]]` entries are.

- ``Literal['clear']``: After rain, all but free of aerosols: the engine's `AtmosphereParams::clear`.

- ``Literal['hazy']``: A hazy summer's day: the engine's `AtmosphereParams::hazy`.
"""


Switch: TypeAlias = "Literal['on', 'off']"
"""
`on` or `off`. Written as the words: the profile reads `on` and `off`
as strings, never as booleans.
"""


class Towns(TypedDict, closed=True):
    """
    The lights of towns at night.
    """
    glow: ExprNumber
    """
    How bright, at least zero.
    """


class Air(TypedDict, closed=True):
    """
    An air.
    """
    use: NotRequired[Preset]
    """
    A shipped atmosphere the rest overrides.
    """
    clarity: NotRequired[ExprNumber]
    """
    1: after rain; 0: a hazy summer afternoon. The aerosols' amount, in
    words an author tunes.
    """
    haze: NotRequired[Haze]
    refraction: NotRequired[Switch]
    """
    Whether the air lifts what is near the horizon.
    """
    aerial_perspective: NotRequired[Switch]
    """
    Whether distance fades and tints the ground.
    """
    towns: NotRequired[Towns]
    medium: NotRequired[Brought]
    """
    The author's own composition of the air, given by a module
    implementing `medium`.
    """
    air: NotRequired[Brought]
    """
    The author's own air, whole, given by a module implementing `air`.
    """


class AlongMetres(TypedDict, closed=True):
    """
    `{ along_m: … }`.
    """
    along_m: float
    """
    Metres from the line's start, along it.
    """


Along: TypeAlias = "float | AlongMetres"
"""
Where along a line: a share of its length, or metres from its start.

- ``float``: From 0, the line's start, to 1, its end.

- ``AlongMetres``: `{ along_m: … }`: metres from the start, along the line.
"""


class AssetService(TypedDict, closed=True):
    """
    An asset of an asset service: the service by the name the host gave it
    (its address, account and credential are the host's configuration,
    never the document's), and the asset's number in it.
    """
    service: str
    """
    The service, by the host's name for it: `[A-Za-z0-9._-]`.
    """
    asset: int
    """
    The asset's number in that service, at least 1.
    """


At: TypeAlias = "str"
"""
The scene's date at the first picture.
"""


Off: TypeAlias = "Literal['off']"
"""
The word `off`.
"""


Atmosphere: TypeAlias = "Off | Air"
"""
`atmosphere`: `off`, or an air.

- ``Off``: No air: a globe in space light.
"""


Auto: TypeAlias = "Literal['auto']"
"""
The word `auto`.
"""


BroughtBody = TypedDict(
    'BroughtBody',
    {
        'name': 'str',
        'module': 'Module',
        'with': 'NotRequired[dict[str, Arg]]',
    },
    closed=True,
)
"""
A body of the author's given by a module implementing `body`.
"""


class Direction(TypedDict, closed=True):
    """
    A true direction in the sky, each angle an expression of scene time.
    """
    azimuth_deg: ExprAngle
    """
    Degrees clockwise from true north.
    """
    elevation_deg: ExprNumber
    """
    Degrees above the true horizon, -90 to 90.
    """


class ConstantBody(TypedDict, closed=True):
    """
    A body of the author's that answers where it is, how large and how
    bright, and never moves with the date unless its expressions do.
    """
    name: str
    direction: Direction
    radiance: ExprNumber
    """
    Its brightness, at least zero. The design gives it no unit yet.
    """
    colour: Colour
    size_deg: ExprNumber
    """
    Its apparent diameter, in degrees: more than zero, at most 180.
    """


Body: TypeAlias = "ConstantBody | BroughtBody"
"""
A body beyond the Sun, the Moon and the stars.
"""


Subject: TypeAlias = "Literal['subject']"
"""
The word `subject`.
"""


class Ref(TypedDict, closed=True):
    """
    `{ ref: name }`: what `define` holds under that name.
    """
    ref: str
    """
    A name of `define`.
    """


class Line(TypedDict, closed=True):
    """
    A line: its points, each with its height.
    """
    line: list[tuple[float, float, float]]
    """
    `[lon, lat, height_m]`: WGS 84 degrees and metres above the
    ellipsoid, at least two points.
    """


LineSource: TypeAlias = "Line | Ref"
"""
A line read where one is needed: written in place, or a reference.

- ``Line``: `{ line: … }`.

- ``Ref``: `{ ref: name }`: a line of `define`. A compiled scene holds none.
"""


When: TypeAlias = "float | At"
"""
An instant of the scene: seconds after `time.at`, or a date.

- ``float``: Scene seconds after `time.at`.

- ``At``: An RFC 3339 instant with its zone; `time.at` must then be one too.
"""


Stop: TypeAlias = "tuple[Along, When]"
"""
A stop: `[where, when]`.
"""


class TimedArgs(TypedDict, closed=True):
    """
    `timed`'s arguments.
    """
    of: LineSource
    """
    The line travelled: written in place, or named in `define`.
    """
    stops: NotRequired[list[Stop]]
    """
    `[where, when]`: where along the line the subject is at an instant
    of the scene. The places never go back and the instants strictly
    increase; two stops at one place are a dwell, the subject standing
    there while the world's clock goes on. Between two stops the
    subject moves at a constant speed along the line; before the first
    and after the last it stands at their place. On the scene's clock;
    `along` and `along_m` say it on the shown one instead.
    """
    along: NotRequired[ExprNumber]
    """
    Where along the line the subject is at each authored second, as a
    share of its length from 0 (its start) to 1 (its end): a constant,
    or `{ keys: [[shown_s, share, ease], …] }` on the shown clock, each
    key's ease carrying the subject to the next. The share never goes
    back; a key that repeats the one before holds the subject there
    while the world's clock (`time.pace`) goes on. In place of `stops`.
    """
    along_m: NotRequired[ExprNumber]
    """
    `along` in metres from the line's start, within its length.
    """


class Timed(TypedDict, closed=True):
    """
    The `timed` operator: a line given times by the author's stops.
    """
    timed: TimedArgs


Track: TypeAlias = "ExprPlace | Timed | Ref"
"""
A place over time: a constant place, keys of places on the shown clock,
a line timed by stops on the scene's clock, or a reference to one.

- ``ExprPlace``: A place, or `{ keys: [[shown_s, place], …] }`.

- ``Timed``: `{ timed: { of: { line: … }, stops: … } }`.

- ``Ref``: `{ ref: name }`: a place or a timed line of `define`. A compiled scene holds none.
"""


OffsetOf: TypeAlias = "Subject | Track"
"""
Where an offset starts.

- ``Subject``: The subject of the `follow` the offset is in.

- ``Track``: A place over time.
"""


class OffsetArgs(TypedDict, closed=True):
    """
    `offset`'s arguments: a point, and metres from it in one of two frames.
    `east_m` and `north_m` are along the local level at the point (east and
    true north); `ahead_m` and `right_m` are along the level too, turned to
    the camera's heading (`ahead_m` where the eye looks, `right_m` to its
    right). The two pairs are never mixed. `up_m` is along the vertical of
    the ellipsoid at the point, in both. Each number left out is 0; each is
    an expression of the shown clock.
    """
    of: OffsetOf
    """
    The point the offset starts from: `subject`, the subject of the
    `follow` it is in, or a place.
    """
    up_m: NotRequired[ExprNumber]
    east_m: NotRequired[ExprNumber]
    north_m: NotRequired[ExprNumber]
    ahead_m: NotRequired[ExprNumber]
    right_m: NotRequired[ExprNumber]


class Offset(TypedDict, closed=True):
    """
    The `offset` operator.
    """
    offset: OffsetArgs


Gaze: TypeAlias = "Offset | Track"
"""
A gaze: a place to look at, or an offset from one.

- ``Offset``: `{ offset: … }`.

- ``Track``: A place over time.
"""


class CourseArgs(TypedDict, closed=True):
    """
    `course`'s arguments: the direction in which a timed line is travelled,
    at the instant of the scene. Through a dwell it is that of the place
    stood at.
    """
    of: Track
    """
    The timed line: written in place, or a `ref`.
    """
    over_m: NotRequired[float]
    """
    Metres of the line the direction is read over, half behind the
    place and half ahead, more than zero: the longer, the gentler the
    heading turns. Left out, the direction is that of the segment the
    place is on, and changes at once at each point of the line.
    """


class Course(TypedDict, closed=True):
    """
    The `course` operator.
    """
    course: CourseArgs


class TurnArgs(TypedDict, closed=True):
    """
    `turn`'s arguments: where it starts from, when, and how much it turns —
    a rate, or a number of turns over a time. A turn is a plain number of
    degrees, never read the short way: one turn and a half is 540°.
    """
    from_deg: NotRequired[ExprAngle]
    """
    The heading the turn starts from. An angle, or an expression the
    heading follows until the turn starts and turns from where it then
    is: one movement, never a swing back to a stated bearing. Left out,
    in a span of `then`, the heading the span before ends with, read
    once.
    """
    start_s: NotRequired[float]
    """
    Shown seconds at which the turn starts; the start of its span when
    left out, 0 for a camera of one span.
    """
    rate_deg_s: NotRequired[float]
    """
    Degrees a second, clockwise positive, for as long as the camera
    lasts.
    """
    turns: NotRequired[float]
    """
    Whole turns or parts of one, clockwise positive, made at a constant
    rate over `over_s`; the heading then holds.
    """
    over_s: NotRequired[float]
    """
    The seconds `turns` take, more than zero.
    """


class Turn(TypedDict, closed=True):
    """
    The `turn` operator.
    """
    turn: TurnArgs


Heading: TypeAlias = "ExprAngle | Turn | Course"
"""
A heading: an angle expression, a turn, or the course of a timed line.

- ``ExprAngle``: An angle, or `{ keys: … }` of angles, each read the short way.

- ``Turn``: `{ turn: … }`: a turn, which may go round more than once.

- ``Course``: `{ course: … }`: the direction a timed line is travelled along.
"""


class Follow(TypedDict, closed=True):
    """
    The eye behind a subject, at a distance, looking down at a pitch; the
    gaze on the subject, or on a place of its own.
    """
    subject: Track
    """
    What the camera follows.
    """
    heading_deg: Heading
    """
    The direction the eye looks along, degrees clockwise from north: the
    eye stands back from the subject against it.
    """
    pitch_deg: ExprNumber
    """
    How far above the subject the eye stands, as the angle below the
    horizon at which it sees the subject.
    """
    distance_m: ExprNumber
    """
    Metres from the eye to the subject, more than zero.
    """
    look_at: NotRequired[Gaze]
    """
    Where the eye looks; the subject when left out. The eye stays where
    the subject, heading, pitch and distance put it: only the line of
    sight changes.
    """
    smooth_s: NotRequired[float]
    """
    The authored seconds over which the subject's places are averaged
    before the camera follows them, under a raised cosine centred on
    each instant: a camera calmer than the subject it follows. More
    than zero; the subject's own places when left out. Only the
    camera's subject is smoothed: a trail of the same line is drawn as
    it is.
    """


Moment: TypeAlias = "float | str"
"""
An instant of the film: a shown second, or the chapter of
`time.chapters` at one.

- ``float``: Seconds of picture after the first one.

- ``str``: A name of `time.chapters`.
"""


class Pose(TypedDict, closed=True):
    """
    An eye and where it looks, each an expression of the shown clock.
    """
    eye: Track
    """
    Where the eye is.
    """
    heading_deg: Heading
    """
    Degrees clockwise from true north, a full turn either way, or a
    `turn`.
    """
    pitch_deg: ExprNumber
    """
    Degrees of the line of sight below the horizon: 0 level, 90 straight
    down, negative up.
    """


class CameraSpan(TypedDict, closed=True):
    """
    One span of `then`: a pose or a follow, and when it ends.
    """
    pose: NotRequired[Pose]
    """
    The eye where the pose puts it.
    """
    follow: NotRequired[Follow]
    """
    The eye behind a subject.
    """
    until: NotRequired[Moment]
    """
    When the span ends and the next one starts: a chapter of `time`, or
    a shown second. Every span but the last states one; the last one's,
    when stated, is the film's length. A span may end where the one
    before it ends: it lasts no time and is never on the picture, and
    the next one takes over from the one before it.
    """
    blend_s: NotRequired[float]
    """
    Shown seconds this span takes over from the one before, from the
    instant it starts: the camera's `blend_s` when left out, 0 a cut.
    Never longer than the span; not for the first one.
    """


class Clear(TypedDict, closed=True):
    """
    The eye's clearance over the ground.
    """
    clearance_m: float
    """
    Metres the eye is held above the ground under it, at least 0. An eye
    already higher is left where it is: the clearance only raises.
    """
    level: int
    """
    The level of the terrain source its ground is read at, along the
    eye's path and before anything is played ([`crate::clearance`]): the
    relief a renderer has loaded, finer or coarser, never moves the eye.
    Where the source stops short of it, the deepest it has.
    """
    smooth_s: NotRequired[float]
    """
    The time constant the raise is smoothed with, shown seconds, more
    than 0: the eye rises before a ridge and comes down after it, never
    under its clearance. Left out, it follows the ground as it is.
    """


Camera = TypedDict(
    'Camera',
    {
        'pose': 'NotRequired[Pose]',
        'follow': 'NotRequired[Follow]',
        'then': 'NotRequired[list[CameraSpan]]',
        'blend_s': 'NotRequired[float]',
        'clear': 'NotRequired[Clear]',
        'field_deg': 'NotRequired[ExprNumber]',
        'use': 'NotRequired[str]',
        'with': 'NotRequired[dict[str, object]]',
        'inputs': 'NotRequired[dict[str, Ref]]',
        'until': 'NotRequired[Moment]',
    },
    closed=True,
)
"""
`camera`: a planned span — a pose or a follow — or several in sequence,
the field of view, the blend between spans and the clearance.
"""


Daylight: TypeAlias = "Literal['daylight']"
"""
The word `daylight`.
"""


class ExtensionId(TypedDict, closed=True):
    """
    An extension, as a scene names it.
    """
    id: str
    """
    `owner.name`, lowercase.
    """
    version: str
    """
    The major version the scene was written for, `"1"`, or a major and
    the least minor it takes, `"1.2"`. A string, so that `1.10` is not
    read as `1.1`.
    """


class ExtensionDefinition(TypedDict, closed=True):
    """
    `{ extension: { id, version } }` in `define`: a host's extension, by
    its identifier and the version the scene was written for.
    """
    extension: ExtensionId


class ModuleDefinition(TypedDict, closed=True):
    """
    `{ module: … }` in `define`.
    """
    module: Module


class NamedPlace(TypedDict, closed=True):
    """
    A place of `define`: a place, and the name a layer may show there.
    """
    lon: float
    """
    Degrees, east positive, -180 to 180.
    """
    lat: float
    """
    Degrees, north positive, -90 to 90.
    """
    height_m: float
    """
    Metres above the WGS 84 ellipsoid.
    """
    name: NotRequired[str]
    """
    What the place is called: read by a `text` layer's `{ get: name }`.
    """


Definition: TypeAlias = "Line | Timed | ExtensionDefinition | ModuleDefinition | NamedPlace"
"""
What a name of `define` holds.

- ``Line``: `{ line: … }`: a line, with no times.

- ``Timed``: `{ timed: … }`: a line given times.

- ``ExtensionDefinition``: `{ extension: { id, version } }`: a host's extension, used by layers of kind `extension` ([`crate::extension`]).

- ``ModuleDefinition``: `{ module: { from, digest, implements, params } }`: an author's module, run by the host; a camera's `use` names one ([`crate::signal`]).

- ``NamedPlace``: A place, with a name or none.
"""


ProviderAssetService = TypedDict(
    'ProviderAssetService',
    {
        'asset-service': 'AssetService',
    },
    closed=True,
)


class ProviderCatalogue(TypedDict, closed=True):
    catalogue: str


class ProviderRef(TypedDict, closed=True):
    ref: str


Scheme: TypeAlias = "Literal['webmercator', 'geographic']"
"""
A tiling scheme of an imagery template.

- ``Literal['webmercator']``: Web Mercator (EPSG:3857), one tile at level 0, row 0 in the north.

- ``Literal['geographic']``: Geographic (EPSG:4326), two tiles at level 0, row 0 in the north.
"""


class Tiles(TypedDict, closed=True):
    """
    Imagery from a URL template.
    """
    template: str
    """
    An `http` or `https` address naming `{z}`, `{x}` and `{y}`.
    """
    scheme: NotRequired[Scheme]
    """
    `webmercator` when left out.
    """
    levels: NotRequired[tuple[int, int]]
    """
    The first and last level the template serves, each from 0 to 30.
    Deeper than the last, its tiles are stretched.
    """


class ProviderTiles(TypedDict, closed=True):
    tiles: Tiles


class ProviderUrl(TypedDict, closed=True):
    url: str


Provider: TypeAlias = "ProviderUrl | ProviderTiles | ProviderCatalogue | ProviderAssetService | ProviderRef"
"""
Where a source comes from: its provider, and that provider's own way of
naming the thing.

- ``ProviderUrl``: An address that speaks a protocol the engine knows: for the ground, a quantized-mesh terrain's `layer.json`.

- ``ProviderTiles``: Imagery from a URL template.

- ``ProviderCatalogue``: The id of an entry of the source catalogue the host loaded: lower case, `[a-z0-9._-]`.

- ``ProviderAssetService``: An asset of an asset service the host configured.

- ``ProviderRef``: A name of `define`: the timed line a `trail` draws, the place a `text` stands at.
"""


Surveyed = TypedDict(
    'Surveyed',
    {
        'from': 'Provider',
        'credential': 'NotRequired[str]',
        'attribution': 'NotRequired[str]',
    },
    closed=True,
)
"""
One surveyed relief laid over the ground ([`Ground::surveyed`]).
"""


Ground = TypedDict(
    'Ground',
    {
        'from': 'Provider',
        'surveyed': 'NotRequired[list[Surveyed]]',
        'credential': 'NotRequired[str]',
        'attribution': 'NotRequired[str]',
    },
    closed=True,
)
"""
`ground`: the relief everything stands on.
"""


LayerKind: TypeAlias = "Literal['imagery', 'tileset', 'trail', 'text', 'extension']"
"""
The kinds of layer this version reads.

- ``Literal['imagery']``: Pictures by tile, draped on the ground.

- ``Literal['tileset']``: OGC 3D Tiles content, drawn over the globe: where it has content it takes the ground's place, unless it says it stands on the ground ([`TilesetGround`]); elsewhere the globe shows.

- ``Literal['trail']``: A timed line of `define`, drawn up to the scene's clock: the route as it is travelled.

- ``Literal['text']``: A text at a place of `define`: its name.

- ``Literal['extension']``: A use of a host's extension, declared in `define` and named by `use`, with its arguments in `with` ([`crate::extension`]).
"""


Pictures: TypeAlias = "Literal['photograph', 'reflectance']"
"""
What an imagery layer's pictures are: `pictures:` of an `imagery` layer.
The words say what a pixel holds, and `reflectance` rather than
"albedo", which in this language is one number, the light the whole
ground sends back to the air (`atmosphere`'s `ground_albedo`).

- ``Literal['photograph']``: Photographs, which carry the light and the shade of the day they were taken. The default.

- ``Literal['reflectance']``: The ground's own colour, with no light in it: lit by the scene's sky and Sun alone.
"""


class Stalk(TypedDict, closed=True):
    """
    `stalk`: a line from a name's place up to its words, drawn in the
    picture, in the text's colour.
    """
    length_ln: float
    """
    How tall, in lines (thousandths of the picture's height), more
    than 0: the words stand that far above the place.
    """
    width_ln: NotRequired[float]
    """
    How wide, in lines, more than 0; 2 when left out.
    """


Field: TypeAlias = "Literal['name', 'altitude_m']"
"""
The fields a layer may read of a place.

- ``Literal['name']``: The place's name.

- ``Literal['altitude_m']``: The place's height above the sea (the EGM96 geoid), to the metre, with its unit: `3100 m`.
"""


class Get(TypedDict, closed=True):
    """
    `{ get: … }`: a field of what the layer reads.
    """
    get: Field


Part: TypeAlias = "str | Get"
"""
One part of a `text` written in parts.

- ``str``: These words.

- ``Get``: A field of the place.
"""


TextOf: TypeAlias = "str | Get | list[Part]"
"""
`text`: what a `text` layer writes.

- ``str``: These words.

- ``Get``: `{ get: name }` or `{ get: altitude_m }`: a field of the place, when it has one.

- ``list[Part]``: Words and fields, written one after the other on one line: `[{ get: name }, " ", { get: altitude_m }]`. Nothing is written when a field is missing.
"""


TilesetGround: TypeAlias = "Literal['replaced', 'kept']"
"""
What a tileset does to the ground under it: `ground:` of a `tileset`
layer.

- ``Literal['replaced']``: Its content is the surface where it has content — a mesh of the whole of it, the ground and what stands on it — and the ground under it, drawn where its tiles have not arrived, is refined coarser. The default.

- ``Literal['kept']``: Its content stands on the ground — trees, buildings — and the ground between them is refined as finely as anywhere else.
"""


During = TypedDict(
    'During',
    {
        'from': 'Moment',
        'for_s': 'float',
        'fade_s': 'NotRequired[float]',
    },
    closed=True,
)
"""
A layer shown from an instant of the film.
"""


class Near(TypedDict, closed=True):
    """
    A `text` shown each time a timed line comes within a distance of its
    place.
    """
    near: Ref
    """
    The timed line of `define` that comes near.
    """
    within_m: float
    """
    Metres between the two places on the map, their heights left out,
    more than zero.
    """
    for_s: float
    """
    Seconds of picture it is shown for, more than zero.
    """


Visible: TypeAlias = "bool | Near | During"
"""
`visible`: whether a layer is drawn, or the event that shows it for a
time of the film. Left out, it is drawn for the whole of it.

An event is the one place where a layer in the world reads the shown
clock: `for_s` is seconds of picture, whatever the pace of the scene.

- ``bool``: Drawn, or not.

- ``Near``: `{ near, within_m, for_s }`: from when a timed line comes near.

- ``During``: `{ from, for_s }`: from an instant of the film.
"""


Layer = TypedDict(
    'Layer',
    {
        'name': 'str',
        'kind': 'LayerKind',
        'from': 'NotRequired[Provider]',
        'credential': 'NotRequired[str]',
        'attribution': 'NotRequired[str]',
        'pictures': 'NotRequired[Pictures]',
        'visible': 'NotRequired[Visible]',
        'opacity': 'NotRequired[ExprNumber]',
        'detail': 'NotRequired[float]',
        'ground': 'NotRequired[TilesetGround]',
        'width_ln': 'NotRequired[float]',
        'text': 'NotRequired[TextOf]',
        'size_ln': 'NotRequired[float]',
        'under': 'NotRequired[TextOf]',
        'stalk': 'NotRequired[Stalk]',
        'colour': 'NotRequired[Colour]',
        'use': 'NotRequired[str]',
        'with': 'NotRequired[dict[str, object]]',
    },
    closed=True,
)
"""
One layer of `layers`.
"""


Exposure: TypeAlias = "Auto | ExprNumber"
"""
The exposure: the engine's own, or stops of the look's.

- ``Auto``: The engine's own: its default stops and its camera's response to the light.

- ``ExprNumber``: The look's stops, before the camera's response to the light (see the crate's README: the design reads a number as a fixed exposure, the engine as stops added to its own).
"""


GroundLight: TypeAlias = "Literal['lit', 'flat']"
"""
How the ground is lit.

- ``Literal['lit']``: Lit by the sun and the sky.

- ``Literal['flat']``: Flat, as the pictures are.
"""


class PhotoShade(TypedDict, closed=True):
    """
    How a photograph draped over the ground is shaded: its own picture under
    a reference light, darkened where the light there is less, in place of
    being lit a second time as a reflectance. `{}` shades it by the values
    given here, which are the engine's (`tuile_atmosphere::PhotoShade`),
    chosen by eye and not calibrated. A layer whose `pictures` are a
    reflectance is lit all the same.
    """
    own_facing: NotRequired[float]
    """
    How much of its own facing the ground takes: 0 shades a slope as
    level ground, 1 as its facet alone; 0.5 when left out.
    """
    most_gain: NotRequired[float]
    """
    The most the light on a slope facing the sun may gain over the
    reference's, a ratio of 1 or more; 1.5 when left out.
    """
    shade_tint: NotRequired[float]
    """
    How much of the shade's colour shaded ground takes, from 0, grey, to
    1; 0.8 when left out.
    """
    sunlit_tint: NotRequired[float]
    """
    The same for ground the sun lights more than the reference; 0.25
    when left out.
    """
    light_colour: NotRequired[float]
    """
    How much of the light's own colour the picture takes, from 0, grey,
    to 1; 0.5 when left out.
    """
    reference_facing: NotRequired[float]
    """
    The sine of the least height of the sun the reference ground is lit
    by, 0 to 1; 0.5, a sun 30 degrees up, when left out.
    """
    terminator: NotRequired[float]
    """
    The cosine of the sun on a facet over which its direct light fades
    in, more than 0 and at most 1; 0.25 when left out.
    """
    highlight: NotRequired[tuple[float, float]]
    """
    The two gains between which the tint goes from the shade's to the
    sunlit ground's, the first below the second; 0.7 and 1.1 when left
    out.
    """


WhiteBalance: TypeAlias = "Daylight | tuple[float, float, float]"
"""
The white balance, under the camera's own adaptation to the light.

- ``Daylight``: No correction of the look's: the engine's default, gains of one.

- ``tuple[float, float, float]``: Linear gains, red, green, blue, each more than zero.
"""


class Look(TypedDict, closed=True):
    """
    `look`.
    """
    exposure_ev: NotRequired[Exposure]
    compensation_ev: NotRequired[ExprNumber]
    """
    Stops the shot is opened by over what the camera meters; none when
    left out. The whole picture takes it, where `exposure_ev` leaves a
    ground that states the light it was photographed in as bright as it
    was.
    """
    contrast: NotRequired[ExprNumber]
    """
    A power on the picture's luminance about middle grey.
    """
    saturation: NotRequired[ExprNumber]
    """
    The picture's saturation.
    """
    white_balance: NotRequired[WhiteBalance]
    photo_shade: NotRequired[PhotoShade]
    """
    Photographs shaded rather than lit a second time; lit when left out.
    """
    ground: NotRequired[GroundLight]


class Encode(TypedDict, closed=True):
    """
    `picture.encode`: how the pictures are kept. The codec is a name the
    host knows, not a name the language fixes — what a machine can encode
    is the machine's, and a host refuses a name it has no encoder for.
    """
    codec: NotRequired[str]
    """
    The encoder's name, as the host knows it.
    """
    mbps: NotRequired[float]
    """
    Megabits a second. Left out: the encoder's own, by the picture's
    size.
    """


class Picture(TypedDict, closed=True):
    """
    `picture`: what is to be made of the scene. Nothing here describes the
    world — it is the picture the world is drawn into, and every mode of
    drawing makes one: a film of a stated size and rate, a window, a
    recording. Each value is optional, and a host that cannot set one says
    so at its node rather than drop it ([`crate::host::picture`]).

    Expressions are not read here: one picture is made of a whole scene,
    and a size that changed halfway through would be two films.
    """
    width_px: NotRequired[float]
    """
    The picture's width in pixels.
    """
    height_px: NotRequired[float]
    """
    The picture's height in pixels.
    """
    fps: NotRequired[float]
    """
    Pictures a second. The shown clock is this one: a film of 24 and a
    film of 60 show the same seconds, with different pictures in them.
    """
    samples: NotRequired[float]
    """
    Samples a pixel, on a side: 2 draws four samples for each pixel of
    the picture and resolves them.
    """
    error_px: NotRequired[float]
    """
    The largest screen-space error, in pixels of this picture, that the
    selection leaves on screen: the smaller, the finer the ground it
    climbs down to.
    """
    encode: NotRequired[Encode]
    """
    How the pictures are encoded, for a host that records them. A host
    that shows them and keeps none refuses this node.
    """


Ephemeris: TypeAlias = "Literal['real', 'off']"
"""
`real` or `off`.

- ``Literal['real']``: Where the body stands at the scene's date, by the engine's ephemerides.

- ``Literal['off']``: No such body in the sky.
"""


Sun: TypeAlias = "Ephemeris | Direction"
"""
The Sun: real, off, or set by hand.

- ``Direction``: Set by hand: a direction that does not follow the date.
"""


class Sky(TypedDict, closed=True):
    """
    `sky`.
    """
    sun: NotRequired[Sun]
    """
    The Sun: `real` by default.
    """
    moon: NotRequired[Ephemeris]
    """
    The Moon: `real` by default when the Sun is real; `off` by default
    when the Sun is set by hand or off — a document that sets the Sun by
    hand keeps a Moon only if it sets that too.
    """
    stars: NotRequired[Switch]
    """
    The shipped star catalogue: `on` by default, `off` by default when a
    backdrop replaces it.
    """
    bodies: NotRequired[list[Body]]
    """
    Bodies the author adds, each under its own name.
    """
    backdrop: NotRequired[Brought]
    """
    What arrives from beyond the air where no body is, brought by the
    author in place of the stars.
    """


KeyWhen: TypeAlias = "tuple[float, When] | tuple[float, When, Ease]"
"""
One key: `[time, value]`, or `[time, value, ease]`.

- ``tuple[float, When]``: `[time, value]`: seconds on the part's clock, then the value, left linearly for the next key.

- ``tuple[float, When, Ease]``: `[time, value, ease]`: the value, left for the next key as the ease says.
"""


class KeysWhen(TypedDict, closed=True):
    """
    The `keys` operator: keys whose times strictly increase, at least one.
    """
    keys: list[KeyWhen]
    """
    `[time, value]` or `[time, value, ease]`: seconds on the part's
    clock, the value, and how it leaves for the next key (`linear` when
    none is written).
    """


class UsePace(TypedDict, closed=True):
    """
    `{ use: name }` of `time.pace`.
    """
    use: str
    """
    The camera's module, by its name in `define`.
    """


Pace: TypeAlias = "float | KeysWhen | UsePace"
"""
`time.pace`: how the scene's clock follows the shown one.

- ``float``: Scene seconds for each shown second, at least 0: 1 is real time, 60 an hour a minute, 0 the world held while the pictures go on.

- ``KeysWhen``: `{ keys: [[shown_s, when], …] }`: the scene's clock itself, the instant of the scene at each shown second — seconds after `time.at`, or a date. It starts at `time.at` (0 at the first picture) and never goes back; a flat stretch holds the world while the pictures go on. Every ease keeps it between its keys, so an eased clock never runs backwards either; after the last key the world holds.

- ``UsePace``: `{ use: name }`: the scene's instant at each picture is the one the camera's module gives ([`crate::signal::SignalFrame::at_unix`]); `name` is the camera's `use`.
"""


class Time(TypedDict, closed=True):
    """
    `time`: the scene's clock. This version reads its date, `at`, its
    `pace` — a constant, or keys of the clock — its `chapters`, and
    `settle_s`, the ending that comes to rest.
    """
    at: NotRequired[At]
    """
    The scene's date at the first picture; `now` by default.
    """
    pace: NotRequired[Pace]
    """
    How the scene's clock follows the shown one: scene seconds for each
    shown second (1, real time, by default), or the clock's keys.
    """
    chapters: NotRequired[dict[str, float]]
    """
    Named instants of the film: shown seconds, by name. A span of the
    camera ends at one, a layer appears at one.
    """
    settle_s: NotRequired[float]
    """
    The shown seconds over which the film comes to rest. Every clock
    the document states — the camera's, the subject's, the scene's and
    so the Sun's, the layers' — slows over them at one constant rate,
    from its own speed to a standstill on the last picture: the last
    `settle_s` shown seconds cover half as many authored ones, and the
    film is `settle_s / 2` seconds longer than its camera's last span.
    Every second the document writes is an authored one. It needs the
    camera's length, and at most twice it.
    """


class Document(TypedDict, closed=True):
    """
    A scene document: the root, with the parts this version reads.

    Read it from either notation ([`crate::from_json`], [`crate::from_yaml`])
    or from a tree ([`Document::from_value`]); every refusal is a
    [`SceneError`] naming its node.
    """
    scene: int
    """
    The language's version: 0.
    """
    time: NotRequired[Time]
    define: NotRequired[dict[str, Definition]]
    """
    The parts several others read, by name: a line, a timed line, a
    place. Each is read with `{ ref: name }`.
    """
    sky: NotRequired[Sky]
    atmosphere: NotRequired[Atmosphere]
    look: NotRequired[Look]
    ground: NotRequired[Ground]
    layers: NotRequired[list[Layer]]
    """
    Everything drawn, in order: this version reads `imagery`, `tileset`,
    `trail`, `text` and `extension` layers.
    """
    camera: NotRequired[Camera]
    picture: NotRequired[Picture]
    """
    What is to be made of the scene, not what the scene is: the size of
    the picture, its rate, how it is sampled and how it is encoded.
    Every value optional, and a host takes only what it can set.
    """
    authoring: NotRequired[object]
    """
    The authoring tool's own value: anything it keeps to edit the scene
    again, never read by a player and outside the scene's digest.
    """
