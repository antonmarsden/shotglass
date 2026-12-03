# Contributing to shotglass

Thanks for helping. Notes for working on the code are in [CLAUDE.md](CLAUDE.md)
(it is written for agents, but it's the most complete map of the code and its
invariants); user docs are in [README.md](README.md) and [docs/](docs/).

## Building

`git clone --recursive` (or `git submodule update --init` in an existing clone)
fetches the pinned dependencies. A C++14 compiler builds `vendor/msdfgen` for
glyph atlases. `build.rs` also builds `vendor/SVT-AV1` for the `webm`
feature (built-in WebM export, #116). You need CMake and a C compiler, and nasm
2.14+ (from nasm.us, `brew install nasm`, `apt install nasm`; or set
`NASM` to it) for a fast encoder: without nasm the build warns and SVT-AV1 is C-only.
`SVT_AV1_SRC` builds another source tree, `SVT_AV1_DIR` links an installed SVT-AV1.

## Before you push

```sh
cargo fmt && cargo clippy --all-targets -- -D warnings
cargo test                      # Linux without a display: xvfb-run -a cargo test
cargo run -- check movies/big-shadow --web --no-gpu
```

`cargo test` runs the unit and property tests, `shotglass selftest` on your GPU
(tests/gpu.rs) and the golden-image and soundtrack tests (tests/golden.rs). On a machine without
OpenGL, `SHOTGLASS_SKIP_GPU_TESTS=1` skips the last two; CI still runs them (see
below).

Faster loops while you work:

```sh
cargo run -- selftest                 # just the GPU + sound checks; `selftest strips` filters by name
cargo run -- check movies/big-shadow --size 320x180 --frames 1   # compile and render one frame
```

### Look at the picture

Tests pass on pictures they can't judge. When a change could alter what a film looks
like, render a contact sheet and open it:

```sh
cargo run -- strip movies/big-shadow --count 8 --out target/tmp/strip.png
cargo run -- still movies/big-shadow --at 12.5,moon --out target/tmp/stills    # frames at times or shot ids
cargo run -- wav   movies/big-shadow --out target/tmp/sound.wav                 # the sound
```

A strip is `--count` frames spread evenly over the film, in rows of `--cols` (4),
left to right, top to bottom, each at `--size` (the golden tests use 8 at 320x180);
`--at` picks the times yourself. Compare it with the same command run on `main`, or
with `tests/golden/*.png`. For timing and frame rate, use a real GPU: software OpenGL
drops the render scale to 30% and its timings mean nothing.

## Pull requests

The [PR template](.github/pull_request_template.md) has a checklist. In short:

- one issue per PR; say which (`Closes #N`);
- a test for the change: a unit test, a selftest check for renderer behaviour (break
  the code and make sure it fails), or a golden case for a new look;
- every shader in the repo passes `check --web`;
- name each [invariant in CLAUDE.md](CLAUDE.md#invariants-each-was-a-real-bug-most-have-a-test)
  your change touches, and how you kept it;
- golden references re-blessed in the same commit only when the change is meant to
  look or sound different, never to make an unexplained diff go away.

The owner tests every change to the renderer, sound or player on Windows with a real
GPU before merging: CI has no GPU, and the dev GPU (NVIDIA) behaves differently from
the software renderers CI uses.

## Licensing

Contributions are accepted under the project's licence: by opening a pull request you
agree that your contribution is licensed under both Apache-2.0 and MIT, like the rest
of shotglass (inbound = outbound). No sign-off line (DCO) is needed.

Only contribute code you wrote or that you know is compatible. Shadertoy's default
licence, CC BY-NC-SA, is **non-commercial** and can't come into the engine, the
template or the demo. A permissively licensed snippet (MIT, Apache-2.0, public
domain, CC0) is fine if you name its source and licence in the file.

## Working with AI agents

Much of shotglass is written by coding agents (Claude Code) working from issues and
tested by the owner on a real GPU. If you work that way too:

- **One issue per session.** Start each session from an issue with a clear "done
  when", and keep unrelated fixes for their own issue. [CLAUDE.md](CLAUDE.md) is the
  agent's map; update it in the same PR when the code it describes changes.
- **One branch (or worktree) per issue**, named `claude/<topic>`, so sessions never
  share a working copy. `git worktree add ../shotglass-<topic> -b claude/<topic>`
  gives each its own folder.
- **Lanes.** Sessions can run in parallel when they touch different lanes:

  | safe in parallel | one change at a time |
  |---|---|
  | `app.rs` (player UI), `export.rs`, `library.rs`, `main.rs` subcommands, docs, kit libraries (another repo) | `gfx/`, `sound.rs`, `audio.rs` |

  The right-hand files hold the invariants about blocking, GPU syncs, the audio
  callback and bit-exact sound; two concurrent changes there interact in ways neither
  session's tests see. Finish, review and merge one before starting the next.
  `movie/`, `shader.rs` and `selftest/mod.rs` (the `CHECKS` list) are shared by many changes: expect
  conflicts and rebase rather than merge by hand.
- **Fresh-context review before the real-GPU test.** When the session says it's done,
  review the diff in a new session (`/code-review`, or a plain "review this branch
  against CLAUDE.md's invariants") that hasn't seen the reasoning behind it. Fix what
  it finds, then ask the owner to pull the branch and test on the real GPU.
- **Agents push, the owner pulls.** An agent in a remote or cloud session pushes its
  branch and asks the owner to `git pull`; it doesn't run git commands that write in
  the owner's working copy from a device shell.

## Issues

Use the templates: [bug](.github/ISSUE_TEMPLATE/bug.md) (with OS, GPU, driver and the
output of `shotglass selftest`), [feature](.github/ISSUE_TEMPLATE/feature.md), or
[library](.github/ISSUE_TEMPLATE/library.md) for the library system. New shader code
for the kit (functions, transitions) goes to the
[shotglass-kit issues](https://github.com/antonmarsden/shotglass-kit/issues).

## CI

CI (`.github/workflows/ci.yml`) runs fmt, clippy, `cargo test` (unit tests, GPU
selftest, golden images and soundtracks) and the strict `check --web --no-gpu` on
Linux, Windows and macOS, all with the same pinned `RUST_TOOLCHAIN`. macOS is the
slowest, so it runs only on pushes to `main` (after a merge) and when the workflow is
started by hand ("Run workflow" on the Actions tab, any branch): do that for a branch
that changes the renderer or the demo's shaders. Only CI fails a golden test that
can't fetch the films' libraries; an offline `cargo test` skips it with a message.
None of the machines has a real GPU:

| | OpenGL | skipped |
|---|---|---|
| Linux | Mesa llvmpipe under Xvfb | nothing (also renders and exports the demo) |
| Windows | Mesa llvmpipe ([mesa-dist-win](https://github.com/pal1000/mesa-dist-win)) | the selftest's video export (no ffmpeg; PNG + WAV export still checked) |
| macOS | Apple Software Renderer (OpenGL 4.1; the runners have no GPU) | none of the golden tests (they compare against the same llvmpipe references; this renderer's built-in `sin`/`cos` are ~5e-4 off, so the demo computes its camera rotation itself; it blends mipmaps a little differently, so the textures film `tests/films/channels` allows a mean difference of 0.4/255 instead of 0.25). The selftest's "sound matches exactly" comparisons (chunked, banded, streamed, exported) are reported, not failed: this renderer's sound differs by about 1e-5 with the size of the block drawn (`INEXACT_SOUND_RENDERERS` in `selftest/support.rs`); everything else in those checks still runs. Also the video export, as on Windows. |

### Testing on macOS (Apple Software Renderer)

The macOS runners have no GPU, so CI renders with the Apple Software Renderer, and it
behaves differently from llvmpipe and real GPUs in ways that matter for exact
comparisons. You can't reproduce it on Linux or Windows: test a hypothesis by pushing
a branch and starting the job by hand (`gh workflow run ci.yml --ref <branch>`, about
15 minutes). A temporary selftest check that returns its measurements in its `Ok`
note is the quickest probe (its line shows in the job log); take it out before merging.

Known behaviour:

- **Built-in `sin`/`cos` are about 5e-4 off** (see "Golden images" below).
- **Mipmaps blend slightly differently** (the channels film's golden tolerance).
- **Sound differs by about 1e-5 with the block size**, so exact sound comparisons are
  noted, not failed (`INEXACT_SOUND_RENDERERS`).
- **Scissored strips were left partly undrawn**, so slow frames use viewport strips.
- **2×2 pixel quads are grouped from the viewport origin.** A strip that started on an
  odd row changed `dFdy`/`fwidth` and texture LOD, so the picture depended on the
  timer-driven strip count. Strip edges are on even rows now; the strip selftest uses
  derivatives to pin it.
- **Multi-pass state differs by 1/255 depending on what was drawn before (unexplained).**
  A buffer fold reached by stepping through earlier frames can differ from a fresh
  render of the same frame by one level on a fraction of a percent of pixels; video
  played vs sought shows the same. The counts change from run to run, and the same film
  in the same process sometimes differs and sometimes doesn't. So the selftest's exact
  comparisons of buffer states and video frames are noted there, not failed
  (`expect_fold`). Ruled out so far: dithering (`GL_DITHER` off changed nothing), the
  renderer being non-deterministic for a single draw (the same frame drawn repeatedly
  is exact), a pass sampling its own target (none does), and a target's undrawn
  texels being read (clearing new targets changed nothing on NVIDIA). Untested leads:
  how the renderer reuses memory for textures created after others were freed, and the
  paths that copy targets (checkpoint blits, readbacks).

### Kit canary

The tests above never use shotglass-kit: the demo keeps its own shared GLSL
in `movies/big-shadow/lib/` (path libraries), and
the test films have no libraries. So a kit change can't turn CI red, and nothing is
fetched. `shotglass new`'s template does follow the kit's `main` (a new film gets the
kit's newest commit), so it has no golden reference; the kit canary
(`.github/workflows/canary.yml`, script `.github/canary.sh`) checks it instead: daily
and by hand ("Run workflow" on the Actions tab), never on pushes or PRs, so it can't
block a merge. On Linux (Mesa llvmpipe under Xvfb) it writes the template to a scratch
folder, fetches the kit's current `main`, and runs `check --web --no-gpu`, a one-frame
GPU check, and renders a strip and the soundtrack. On failure it uploads them and the
lock as `kit-canary-failures`. Locally: `xvfb-run -a .github/canary.sh`.

A red canary means the template no longer works with the kit's `main`: fix the kit (or
the engine, if it broke the kit's contract), or the template.

## Golden images

CI catches "compiles but looks wrong" (or sounds wrong): tests/golden.rs renders a
contact sheet (`shotglass strip`, 8 frames at 320x180) and the soundtrack
(`shotglass wav`, at 8 kHz) of the demo film (and of the test films in `tests/films/`: strips of `channels`, `text`, `layers`, `blends` and
`footage`, a two-period strip and the soundtrack of `loop`), and compares them with reference PNGs and WAVs in `tests/golden/`.

- A strip matches when few pixels differ by more than a small per-pixel tolerance
  and the average difference stays small (`strip --compare`'s defaults). Software
  OpenGL (llvmpipe, as in CI) and real GPUs round a little differently; that's what
  the tolerance is for.
- A soundtrack matches when, in every 50 ms window, the RMS and the peak of the
  difference from the reference stay small (`wav --compare`'s defaults). A failure
  names the first time that differs, and the worst.
- On a mismatch the test fails and writes the actual strip and a diff image
  (differences in magenta), or the actual WAV and the difference as `<name>.diff.wav`,
  to `target/tmp/golden/`. CI uploads them as the `golden-image-failures` artifact.
- **If the change in the picture or the sound is intended**, update the references in the same
  commit as the change, and look at them before committing:

  ```sh
  SHOTGLASS_BLESS=1 xvfb-run -a cargo test --test golden      # Linux, software GL (preferred)
  ```

  The references are rendered with Mesa's llvmpipe, like CI, so bless on Linux
  or in Docker (see below). A real GPU can't bless them: see the next point.
- **macOS checks every golden against the llvmpipe references**, and the Apple
  Software Renderer's built-in `sin`/`cos` are about 5e-4 off. That's harmless
  for colour, but a test film breaks wherever the error is magnified:
  - a rotation in a zoomed camera, which lands on different surface points
  - a large argument, such as `sin(iTime * 40.0)` late in a film, or angles
    accumulated over many steps
  - the classic hash `fract(sin(x) * 43758.5453)`, which turns the error into
    completely different noise
  - thresholds (`step`, `smoothstep` with a narrow edge) on a trigonometric value

  So:
  - **Run the macOS job on your branch** when you add a golden film, change one,
    or change the renderer or the demo's shaders. It doesn't run on PRs. Start it from
    "Run workflow" on the Actions tab, or
    `gh workflow run ci.yml --ref <your-branch>`. Linux and Windows passing proves
    nothing here: they share the llvmpipe maths the references were made with.
  - **Avoid the problematic operations in test films** when that doesn't make the
    test less useful. Use integer or bit hashes (PCG, `uint` maths) instead of
    `sin` hashes. Use `sincosPrecise` (the demo's `common.glsl`) or a
    precomputed rotation for cameras and zooms. Keep trig arguments small (wrap
    phases with `mod` first), and use slower motion. A test film exists to pin an
    engine feature, not a particular noise pattern, so these swaps usually cost
    nothing.
  - **Don't loosen tolerances to get macOS green** unless the difference is
    understood and inherent to that renderer (like the mipmap blending in
    `channels`). Say why in the test.
- **On a real GPU** (anything but llvmpipe or the Apple Software Renderer) the golden
  tests don't use `tests/golden/`: a GPU draws too differently, and changes with each
  driver. They compare against a local baseline in
  `target/golden-local/<renderer>-<GL version>/` (never committed). The first run
  writes it; later runs fail if the picture or sound moved since, with the same diff
  files. After an intended change, refresh it with `SHOTGLASS_BLESS=1`
  (`$env:SHOTGLASS_BLESS=1; cargo test --test golden` in PowerShell); a driver
  update gets a new folder by itself. This is for fast local iteration: CI still
  checks the committed references, so bless those on llvmpipe before you push a
  visual change. `SHOTGLASS_GOLDEN=ci` forces the committed references (to check an
  llvmpipe you installed yourself under another name), `=local` the local baseline.
- Docker, from any OS:

  ```sh
  docker build -f docker/test.Dockerfile -t shotglass-test .
  docker run --init --rm -v "$PWD/tests/golden:/src/tests/golden" -e SHOTGLASS_BLESS=1 \
      shotglass-test xvfb-run -a cargo test --release --no-default-features \
      --features strict-glsl,video,sound-stages --test golden
  ```

  The image leaves out the `webm` feature (it needs CMake and the SVT-AV1 sources),
  so pass the same features to `cargo test`, or it rebuilds with them and fails.
  It keeps `video` (rav1d; the image installs nasm for its asm): the video golden
  film needs a decoder.

  Keep `--init`: without it `xvfb-run` is the container's PID 1, misses Xvfb's
  "ready" signal and waits forever at 0% CPU.

You can compare any film against a reference of your own the same way:

```sh
shotglass strip movies/my-film --size 320x180 --count 8 --compare ref.png --bless   # once
shotglass strip movies/my-film --size 320x180 --count 8 --compare ref.png           # later
shotglass wav   movies/my-film --compare ref.wav --bless                            # sound
```

## Adding things

See "Adding things" in [CLAUDE.md](CLAUDE.md): new transitions go in the
[shotglass-kit](https://github.com/antonmarsden/shotglass-kit) repo, every
`movie.toml` field needs validation, a unit test and docs, and renderer behaviour
needs a selftest check that fails when you break the code.
