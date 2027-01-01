# 22 — Films as one-off GPU jobs

One way to make a whole film on a cloud GPU without touching any running
service: a Cloud Run **job** per card, declared by Pulumi, and a launcher
that runs one execution per film and brings the film home.

## Pieces

| Piece | Where | What |
|---|---|---|
| Job definitions | declared outside this repository (Pulumi) | `tuile-film-oneoff` (L4, `europe-west1`: H.264, AV1) and `tuile-film-oneoff-spatial` (RTX PRO 6000, `europe-west4`: MV-HEVC). Command `tuile-film-produce`; image, identity and stores from config. One task, no retry, an hour at most (Cloud Run's limit for a task with a card): a longer film takes more tasks, or the same command again — a production resumes from the parts already in the store. |
| Image | `integrations/film/Dockerfile` | `tuile-film-produce`, `-render`, `-serve` on Vulkan + NVENC. Tagged by commit. |
| Launcher | `tuile-launch-job film` (`crates/tuile-farm`) | Puts the tape in the run's prefix (`renders/<run>/traj.mcap`, beside its manifest and receipt), starts an execution with the production's flags as its arguments, follows it, reads the receipt, downloads the film to `videos/` and opens it. |
| Production | `tuile-film-produce` | Bakes, renders in parts, joins (H.264 or spatial), writes `--receipt`. |

A job is a process. When the film is joined it exits and the card is
released: nothing is left running and nothing bills between films. The
production services keep their own names, images and configuration; the
jobs share none of them.

## Use

```bash
# once, and whenever the image changes
docker buildx build --builder <builder> -f integrations/film/Dockerfile \
  -t <registry>/film:<commit> --push .
# The jobs themselves are declared where the deployment is declared, which
# is not this repository. What this repository holds is the image they run
# and the launcher that starts an execution of them.

# a film: the tape states its frames' instants
tuile-film-timelapse sky.mcap place=0.14,42.94 height=4000 \
  start=2026-10-19T00:00Z days=14 length=120 fps=60 track=sun-moon pitch=-4 fov=70
TUILE_GCP_PROJECT=… TUILE_STORE_…=… \
  tuile-launch-job film --tape sky.mcap --name summit-14-days -- \
    --atmosphere --night-lights --sun-scale 3 --moon-scale 5 --fps 60 --mbps 20

# two eyes, for a headset
tuile-launch-job film --tape limb.mcap --spatial --name limb-300km-spatial -- \
  --atmosphere --night-lights --fps 60 --codec mv-hevc \
  --stereo side-by-side --stereo-convergence 440000
```

`--night-lights` reads the night lights at the finest level the film's
cameras resolve within `--night-texels` (16 Mi texels by default; see
`docs/21-sky-sun-moon.md`): a lower budget, a coarser level.

A tileset over the globe is one more input of the film, not of its packs:

```bash
# a 3D Tiles tileset drawn over the ground: an asset of the ground's
# service, or the URL of a tileset.json
tuile-launch-job film --tape travelling.mcap --name tileset-travelling -- \
  --tileset ion:<asset> --atmosphere --fps 30
```

The render opens the tileset itself and, for each frame, settles its
selection for the frame's camera, fetches what is missing, draws it and lets
it go. Nothing of the tileset is written anywhere: not in a pack, not in the
tile store, not on a disk — a provider's terms may forbid storing or
pre-fetching its tiles. An asset of the ground's service is resolved with
`TUILE_ION_TOKEN`, as the terrain is.
Where the tileset draws, it replaces the ground, which stays beneath as the
fallback; its content is lit as the viewer lights it (an unlit material by
the local vertical), and the credits its tiles name are written along the
bottom of every picture. `--tileset-sse` sets the error it is traversed at
(16 px, the error 3D Tiles authors choose for).

The base imagery's far levels can be drawn from a substitute layer
(`docs/explorations/imagery-layer-substitution.md` §5.3). The launcher
takes the file, a viewer's `[[<section>.imagery]]` layers, refuses it if it
carries a `token` (before anything is uploaded), puts it in the run beside
the tape (`renders/<run>/substitute.tuile`) and gives it to the production
as `--substitute store:<key>`:

```bash
tuile-launch-job film --tape travelling.mcap --name travelling-far \
  --substitute far.tuile -- --atmosphere --fps 30
```

The bake fetches the substitute's tiles into the tile store as a layer of
their own; the render reads them there and takes no argument for it. The
file stays outside the repository; a layer that takes a token names its
issuer, and the token is issued in the job, in memory only.

The frames' instants are in the tape (`tuile-film-timelapse` writes them);
the production reads them from it. `--dry-run` has the service validate the
request and run nothing; `--no-watch` returns once started, and
`TUILE_RUN=<run> … --attach <execution>` follows it later.

## Rules

- Never point the launcher at a service: it runs jobs, by name.
- A failed task is not retried by the job: its logs are read first.
- Every film is opened when it arrives (`CLAUDE.md`, "Every render gets
  opened"), and goes to `videos/` with its parameters in `videos/README.md`.
