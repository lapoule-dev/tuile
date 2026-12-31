# The viewer as a macOS application

`tuile-wgpu-viewer` is a command-line program. On macOS it can also be packaged
as `Tuile.app`: the same executable, in a bundle with an icon, that starts from
the Dock or the Finder, can be steered by other programs, and can be granted
the current location.

## Building it

```bash
cargo run --release -p tuile-viewer-bundle -- app --out ~/Applications
```

This builds the viewer in release and writes `~/Applications/Tuile.app`
(`target/bundle/` without `--out`). The bundler lays out
`Contents/MacOS/tuile-wgpu-viewer`, `Contents/Info.plist`,
`Contents/Resources/Tuile.icns` and `Tuile.sdef`, signs the bundle and then
checks its own work with `plutil -lint`, `codesign --verify --strict` and
`sdef`; it fails if any of them does.

The executable inside the bundle still takes every command-line flag when it is
run from a terminal.

## The access token

**The one-step way: open a configuration file.** Double-click a `.tuile`
file, or use **File › Open Configuration…** (⌘O), or
`open my-tuile.tuile`. The token goes to the Keychain, the rest to the
application's settings, and a short message names what the file set up —
see [Try tuile](../../../docs/try-tuile.md) and the example,
`examples/wgpu-viewer/config.example.tuile`. A first launch with no token
opens its window, says so, and starts as soon as a file is opened. A link,
`tuile://import?src=https://…/file.tuile`, fetches and imports one the same
way; the token is never in the link.

An application started from an icon has no shell environment. The token is read

1. from `CESIUM_ION_TOKEN` in the environment, if it is set — always first;
2. from the file `--config` named, or `config.tuile` in the support
   directory, read for the session and not kept;
3. from the Keychain, where an opened configuration file kept it;
4. otherwise from `~/Library/Application Support/Tuile/token`.

The file holds the token on a line of its own (a `NAME=value` line also reads).
Create it yourself and keep it to yourself:

```bash
mkdir -p ~/Library/Application\ Support/Tuile
install -m 600 /dev/null ~/Library/Application\ Support/Tuile/token
$EDITOR ~/Library/Application\ Support/Tuile/token
```

No build creates this file, nothing puts a token in the bundle, and the token
is never logged. With neither the variable nor the file, the application says
so in a window and names the path.

## The menu bar

The application has a menu bar of its own, and every key of the window is on
it — the keys and the items are one table (`src/menu.rs`), so neither can do
something the other does not.

| menu | items (key) |
|---|---|
| *application* | About, Services, Hide, Hide Others, Show All, Quit (⌘Q) |
| View | Lighting ✓ (off by default: the imagery as sampled; on, lit by the sun and seen through the air — kept for the next session), Procedural Sea ✓ (off by default: the imagery's own water; on, waves where the terrain says water — kept for the next session), Wireframe (W) ✓, Freeze Selection (F) ✓, Diagnostic View: Normal / Unlit / Coverage / Geometry ✓, Next Diagnostic View (D), Save Snapshot (S), Record Session (O) ✓ |
| Go | North Up (N), Centre on Current Location (L), Copy Link to This View (C), Go to Copied Link (V) |
| Imagery | one item per layer ✓, Next Layer (I) |
| LiDAR | one item per survey terrain the catalogue names ✓ — **every one off by default**, several on at once, by publisher, saying what it is and where it reaches, one that waits for a credential listed greyed; while one is off that national LiDAR model is not laid, not resolved and not asked for at all, and a switch is laid from the next time the viewer opens. No menu where the catalogue names none |
| Window | Minimize, Zoom, Enter Full Screen, Bring All to Front |
| Help | Keys and Flags |

✓ marks an item that carries a check mark for the present state — whichever
way the state was changed: a key, a URL, a script.

The keys are shown without a modifier because they have none: `W` in the
window is the whole shortcut. A press therefore has two possible readers, the
window and the menu's key equivalent, and it must not act twice. It cannot:
what a key or an item asks for is turned into an absolute command — *wireframe
on*, *layer 2* — against the state as last published, so one press read by
both asks for the same thing twice. `Esc` still quits and is the window's
alone; the menu's Quit is ⌘Q, as the platform expects. A key held with ⌘, ⌃
or ⌥ is not one of these.

**Go to Copied Link** goes where a link on the clipboard says — one that `C`
copied, in this session or another. It accepts a `goto` link and nothing
else.

The layers have no key of their own: a digit is a different character on
every keyboard that keeps its digits under Shift. Shell mode (`TUILE_SHELL`)
is read once at start and is not on the menu.

## Steering the app

A running application — or one that is not running yet — is steered from
outside in two ways: URLs, and a scripting dictionary.

```bash
# a URL, from a shell
open "tuile://goto?lon=-2.86&lat=52.51&altitude=1200&heading=0&pitch=30"

# a URL, from AppleScript
osascript -e 'tell application "Tuile" to open location "tuile://north"'

# the dictionary: ask where the view is, and send it somewhere
osascript -e 'tell application "Tuile" to get {longitude, latitude, altitude, heading, pitch}'
osascript -e 'tell application "Tuile" to go to longitude -4.02 latitude 5.34 altitude 3000'
```

### URLs

| URL | effect |
|---|---|
| `tuile://goto?lon=&lat=&altitude=&heading=&pitch=` | puts the eye there; what is left out keeps its present value |
| `tuile://goto?…&time=&timeOffset=&timeRate=` | also sets the scene's clock, as `--time`, `--time-offset`, `--time-rate`; a sunset is the one where the link leads |
| `tuile://north` | north up, about the point at the centre of the view |
| `tuile://here` | centres on the current location |
| `tuile://snapshot` | saves the picture drawn, with the view in its EXIF, into `~/Pictures/Tuile` (`[snapshot]` of the configuration file moves it) |
| `tuile://view?freeze=on\|off&wireframe=on\|off` | the two display switches |
| `tuile://view?lighting=on\|off` | the ground lit by the sun and seen through the air, or the imagery as sampled (the default); kept for the next session |
| `tuile://view?sea=on\|off` | the procedural sea where the terrain says water, or the imagery's (the default); kept for the next session; `on,swell=3,wind=240` states it |
| `tuile://imagery?name=<layer>` | drapes another imagery layer; `name=next` takes the one after the present |
| `tuile://import?src=https://…` | fetches a configuration file and imports it, as opening it would |

The parameters are the command-line flags' — same names, same units, same
bounds, one table in the source; `time`, `timeOffset` and `timeRate` are read
by the flags' own parser. Without `time` the clock is left as it is. In the
window, `C` copies the `goto` link of the present view to the clipboard, with
its clock — counted from a sunset or a sunrise when the clock was started
from one:

```bash
open "tuile://goto?lon=0.1418&lat=42.9365&altitude=3100&heading=290&pitch=0&time=sunset&timeOffset=-30m&timeRate=30"
```

**A URL starts the application when it is not running**, and that start is a
plain one: it opens on the view the last session ended on (the default view the
first time), then goes where the URL says, and it carries no environment — a
`TUILE_SHELL` given to an earlier `open --env` is not there any more.

### The scripting dictionary

`sdef ~/Applications/Tuile.app` prints it; Script Editor opens it. On the
application object, read-only unless noted:

| property | |
|---|---|
| `longitude`, `latitude` | the eye, degrees, east and north positive |
| `altitude` | the eye, metres above the ellipsoid |
| `heading`, `pitch` | degrees clockwise from north; degrees below the horizon |
| `target longitude`, `target latitude`, `target height` | the point of the ellipsoid at the centre of the view |
| `range` | metres from the eye to that point |
| `field of view` | vertical, degrees |
| `view width`, `view height` | the drawable surface, device pixels |
| `wireframe`, `frozen` | the display switches — **read and write** |
| `view url` | the `tuile://goto?…` of the present view, with the scene's clock (`time=`, `timeOffset=`, `timeRate=`) |
| `tile count` | tiles drawn in the last frame |
| `settled` | every tile drawn is the one selected, no coarser stand-in left: wait for this before capturing |

| `imagery` | the imagery layer draped, by its key; **settable** |
| `imagery name`, `imagery attribution` | the same layer as a person reads it, and whose pictures they are |

and three commands: `go to` (`longitude`, `latitude`, `altitude`, `heading`,
`pitch`, all optional), `north up`, `center on current location`.

```applescript
tell application "Tuile"
    go to longitude 2.3522 latitude 48.8566 altitude 2500 pitch 35
    repeat until settled
        delay 0.5
    end repeat
    get {target longitude, target latitude, range}
end tell
```

The answers come from a snapshot the render loop publishes once a frame, so a
question never waits on a frame and is at most one frame old; a command is
queued and carried out by the render loop on its next turn, so read a property
a moment *after* a command, not in the same breath. The target is taken on the
ellipsoid, not on the relief: over mountains the true ground point is nearer
than `range` says. A value out of the flags' bounds is an error the script
receives (number -50, with the sentence the command line would print), and
nothing moves.

The window's title carries the position too — `Tuile — 52.5100°N 2.8600°W ·
1200 m` — refreshed a few times a second, for a person and for anything that
can read a window's name.

### Imagery layers

The layers are the host's list; the public viewer has three, shown by
`--help`:

| key | name | what it is |
|---|---|---|
| `aerial` | Aerial | aerial and satellite photography (the default) |
| `labels` | Aerial with labels | the same, with roads and place names drawn over it |
| `satellite` | Satellite | one cloudless mosaic of the whole planet: coarser, and the same colour everywhere |

A layer is chosen at start with `--imagery <key>`, and changed in a running
session by the `I` key (the next layer), by `tuile://imagery?name=<key>`, or
by a script:

```applescript
tell application "Tuile" to set imagery to "labels"
tell application "Tuile" to get {imagery, imagery name, imagery attribution}
```

**The ground is never bare while the layer changes.** Every tile keeps the old
imagery until its new drape has arrived, and is then replaced in place —
coarse tiles first, so the globe turns over and then sharpens. For a while the
two layers are on screen together. Each layer is stored under its own
namespace of the tile store, so coming back to one is served from disk. The
title bar names the layer and its attribution; the journal
(`~/Library/Logs/Tuile/viewer.log`) records how long each change took to cross
the screen and what it cost in GPU memory.

A layer the service does not have for this account changes nothing: the title
says it is not available and the present layer stays.

### What steering can and cannot do

It moves the camera, flips two display switches, picks among the host's
imagery layers, and reads the view. It reads
no file, runs no command and carries no credential; there is no network
listener and no socket. A URL that is malformed, unknown, out of bounds or over
512 bytes is dropped whole with one line in the log.

**The current location is not handed on.** `here` and `center on current
location` go through the system's own permission, like the key. Once the view
has been centred there, `longitude`, `latitude`, `target longitude`, `target
latitude` and `view url` answer `missing value`, the title says "position
withheld", and the view is not remembered for the next start — until a `go to`
puts the view somewhere named. The permission you gave the application is not
passed to whoever scripts it.

## When it stops

A session started from an icon has no terminal, so it leaves its reasons in
`~/Library/Logs/Tuile/viewer.log`: a line when it starts, a line saying why it
ended — the window was closed, Esc, quit from the menu, a signal, an error, a
panic. A failure to start is also shown in a window. A session whose last line
is `started` was killed outright.

## The current location

`L`, `--here` and `tuile://here` ask the system's location service. From the
bundle the system shows its permission dialog once — with the sentence in
`Info.plist` — and remembers the answer against the bundle's signature. Run
unbundled from a terminal, the same executable is never asked: the request
stays undetermined, and the viewer gives up after a minute and says so.

## What is signed, and what is not

The bundle is signed **ad hoc** (`codesign --sign -`): a seal with no signer.
That is enough for this machine — the system has a stable identity to attach
the location permission to, and the bundle is checked against tampering — and
it is worth nothing on another one. A build meant to be handed to someone else
additionally needs a Developer ID certificate, the hardened runtime with the
location entitlement, and notarisation; none of that is attempted here.
Rebuilding changes the ad-hoc signature, and the system may ask about the
location again.

## The icon

`icon-1024.png` is drawn by the bundler — a globe cut into the tiling scheme's
quadtree, finer toward the centre of the view — and not by hand:

```bash
cargo run --release -p tuile-viewer-bundle -- icon
```

No imagery and no third-party artwork go into it; a test holds the committed
file to the generator's output. The `.icns` (16 to 512 points, at 1× and 2×) is
packed from it at bundling time and is not committed.

## Why a small program and not a packaging tool

| tool | what it would do here | decision |
|---|---|---|
| `cargo-bundle` | `.app` from `[package.metadata.bundle]`, icon included | not used, and not tried: its documented metadata covers the identity, the icon and URL schemes; whether it can carry the two location strings was not established |
| `cargo-packager` | `.app`/`.dmg` from metadata, merges a custom plist, signing hooks | not used *yet*, and not tried: on paper it fits, and is the one to move to when a disk image or a Developer ID signature is wanted; today it is a large tool to install and pin for four files, and its output could not be checked by `cargo test` |
| `plist` | writes and reads back `Info.plist` | **used** |
| `icns` + `image` | packs the `.icns` from the master, in Rust, no `iconutil` | **used** |
| `apple-codesign` (`rcodesign`) | signing in Rust, ad hoc to notarised | not used: a very large dependency for one ad-hoc seal, and the system's `codesign` is the judge of the result either way |
| system `codesign`, `plutil` | sign, then verify | **used**, for the signature and as the bundler's own check |

The three crates are dependencies of `tuile-viewer-bundle` only. The two tools
marked "not tried" were judged from their documentation, not by running them.
