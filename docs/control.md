# Player control channel

[README](../README.md) · [Movies](movies.md) · [Channels](channels.md) · [Layers and blends](layers.md) · [Feedback buffers](buffers.md) · [Linear HDR](hdr.md) · [Motion blur](motion-blur.md) · [Sound](sound.md) · [Audio files](audio-files.md) · [Loop films](loop-films.md) · [The player](player.md) · [Player control channel](control.md) · [Projects and libraries](libraries.md) · [Testing GLSL and quality metrics](testing-and-quality.md) · [Command line and export](cli.md) · [Testing shotglass](testing.md)

`shotglass play` can be driven by another program or a script: seek, play, pause,
scrub, wait for things, take screenshots of what the player drew, and read its
playback counters (drops, stalls, blocking loads). The protocol is JSON lines in,
JSON lines out, like mpv's `--input-ipc-server`.

```sh
shotglass play movies/big-shadow --control stdio                  # commands on stdin, replies on stdout
shotglass play movies/big-shadow --control tcp:127.0.0.1:7777     # a local socket (one client at a time)
shotglass play movies/big-shadow --script check.jsonl --report out.json   # run a file of commands, then quit
```

- `--script` runs the file's commands in order and quits after the last one. The
  whole file is parsed first, so a typo fails before the window opens. Blank lines
  and lines starting with `#` or `//` are skipped. With `--control` too, the script
  runs first and then the channel takes over.
- With `--control stdio`, closing stdin (end of file) quits the player, as the end
  of a script does.
- `tcp:` serves one client at a time; the next connection is served when the
  current one closes. Each client gets a `hello`.
- `--report` writes JSON when the player quits: the protocol version, `ok`, each
  command with its reply and how long it took (`ms`), and the final `stats`.
- The exit code isn't zero if any command failed: a bad line, a failed `expect`, a
  `wait` that timed out, or a reload that failed.

The window still opens and works as usual: you can use the keyboard and mouse
alongside the channel.

## Messages

A command is a JSON object with `cmd` and, if you want, an `id`. Commands run one at
a time, in order. Commands that take time (`wait`, `scrub`, `screenshot`) hold the
ones after them until they finish. Every command gets one reply, which echoes its
`id`:

```json
{"id": 3, "cmd": "seek", "frame": 90}
{"id": 3, "ok": true, "t": 3.0, "frame": 90}
{"id": 4, "cmd": "seek"}
{"id": 4, "ok": false, "error": "seek takes `t` or `frame`"}
```

Events are sent when they happen, with no `id`:

| event | when |
|---|---|
| `hello` | the channel opened (or a TCP client connected): `protocol`, `version` |
| `reloaded` | a live reload (or `reload`) worked: `reloads` |
| `compile_failed` | a reload failed, so the last working version stays up: `errors` |
| `context_lost` | the GPU driver reset |
| `end` | playback stopped at the end of the film |

The protocol has a version (`hello`'s `protocol`, now 1). Commands, their fields and
reply fields are part of the engine's contract: from version 1 they only change with
a new protocol version.

## Commands

| command | fields | what it does |
|---|---|---|
| `play` / `pause` | | Like the Space key. |
| `seek` | `t` (seconds) or `frame` | Moves the playhead. The reply gives where it landed. |
| `scrub` | `from`, `to`, `duration` (s, default 1) | Drags the timeline from `from` to `to`, the same way the mouse does (scrub preview, #137). If the film was playing, it plays again after the release. |
| `wait` | `seconds`, or `until` + `timeout` (s, default 30) | `until`: `"ready"` (shaders compiled, textures loaded, buffers caught up and the exact frame drawn), `"reloaded"` (the next reload that works), `"frame"` with `frame: n` (the playhead reaches n, or a loop film wraps), `"end"`. |
| `hide_layer` / `solo_layer` | `layer` (its id) | The player's layer mute and solo. Only the preview changes, never an export. |
| `show_all` | | Clears mutes and solo. |
| `subframes` | `on` (bool) and/or `cap` (1–64) | The sub-frame preview (B, [Motion blur](motion-blur.md#where-it-applies)): turns it on or off and/or sets the adaptive cap, which keeps adapting from there while playing. Only the preview changes, never an export. |
| `screenshot` | `path` | Draws the frame under the playhead and saves it as a PNG: the film's picture at the current render scale, without the UI. The reply gives `w`, `h`, `t` and `frame`. |
| `stats` | `reset` (bool) | Replies with the stats below. `reset` starts the counters and samples from zero again after this reply. |
| `reload` | | Forces a live reload. Scripts can also edit the film's files and then `wait` for `"reloaded"`. |
| `resize` | `w`, `h` | Sets the window's inner size in points. |
| `expect` | `stat`, `min` and/or `max` | Checks a stat (dotted names reach nested ones, like `gpu_ms.p95`) and fails if it's out of range. |
| `quit` | | Writes the report and closes the player. |

## Stats

Counters (since the last `stats` reset):

| stat | meaning |
|---|---|
| `frames_rendered` | frames drawn |
| `drops` | film frames that were never shown while playing |
| `stalls`, `stalls_sound` | late frames caused by our own housekeeping (compiles, uploads, sound), not by the GPU; `stalls_sound` counts the ones where sound took the most time |
| `blocking_texture_loads`, `blocking_footage_loads`, `blocking_audio_reads`, `blocking_catchups` | work that had to wait. While playing there should be none (paused or scrubbing, some are expected) |
| `footage_misses` | frames that waited for a footage frame |
| `underruns` | sound samples the audio callback didn't have in time |
| `scrub_preview_frames`, `scrub_exact_frames` | frames drawn while scrubbing with an approximate buffer state, and with an exact one |

State and samples: `renderer` (the GL renderer string, so you don't compare a
llvmpipe report with a real GPU's by mistake), `film`, `t`, `frame`, `playing`,
`ready`, `compile` / `textures` (`ready`/`loaded` of `total`), `render_scale`,
`scale_mode`, `scale_history` (`[seconds, scale]` at each auto scale change),
`subframes` (`preview` on or off, `drawn` and `film`: the last frame's sub-frames drawn and
the film's count there, `cap`: the adaptive cap),
`gpu_ms` and `frame_ms` (`p50`/`p95`/`max`/`n` while playing), `time_to_exact_ms`
(from a scrub's release until the exact frame is up), `sound_buffered_s`, `audio`,
`reloads`, `compile_failures`, `gpu_lost`.

Timings only mean something on a real GPU. On software OpenGL (llvmpipe, CI), use
scripts to check what happens, not how fast.

## An example script

```jsonl
# Play through the demo and check nothing blocked.
{"cmd": "wait", "until": "ready", "timeout": 60}
{"cmd": "stats", "reset": true}
{"cmd": "play"}
{"cmd": "wait", "until": "frame", "frame": 150}
{"cmd": "pause"}
{"cmd": "expect", "stat": "blocking_texture_loads", "max": 0}
{"cmd": "expect", "stat": "blocking_audio_reads", "max": 0}
{"cmd": "scrub", "from": 1, "to": 6, "duration": 1.5}
{"cmd": "wait", "until": "ready"}
{"cmd": "seek", "frame": 90}
{"cmd": "screenshot", "path": "frame90.png"}
```

## Guarantees

- The channel never blocks the render thread. Commands are read on a thread and
  applied at the top of a frame. Replies are written on another thread.
- `stats` adds no GPU→CPU syncs. A `screenshot` is a single readback of the frame it
  asks for.
- With `--control` on, playback is the same: no extra passes, no waits. A screenshot
  only redraws the current frame once.

CI runs the scripts in [`.github/control/`](../.github/control/) on llvmpipe under Xvfb
(behaviour only) and uploads their reports and screenshots with the demo strip.
