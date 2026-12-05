# Versioning

shotglass has one version number, the crate version in `Cargo.toml`. It is also the
**engine contract** version (`library::CONTRACT`): a project's `shotglass = "0.2"` in
`shotglass.toml` and a library's `requires_shotglass` are semver ranges checked against
it, and a film is refused when the range doesn't match. Changes are recorded in
[CHANGELOG.md](../CHANGELOG.md).

## What the contract is

Everything a film or library can depend on:

- uniforms and their meaning (`iTime`, `iFrame`, `iChannel*`, `iSubframe*`, …);
- shader entry points and headers the engine provides (`mainImage`, sound entry points,
  the layer footer, blend header, `audio_<name>()`, …);
- the transition interface;
- cue defines and other `#define`s the engine injects;
- the `movie.toml` / `shotglass.toml` / `library.toml` schemas and what each field does,
  including defaults;
- channel spellings (`@prev`, `@<layer>`, …) and reserved names;
- the GLSL dialect baseline (`330 core` / `300 es`).

Not contract: CLI flags and output, the player UI, performance, exact pixel values across
GPU stacks (see the determinism invariant), and Rust APIs (shotglass is a binary).

## What counts as breaking

A change is **breaking** if an existing film or library that worked can now fail to
compile, be refused at load or check, or look or sound different for the same input:
removing or renaming a uniform, entry point, define, field or channel spelling; changing a
default (e.g. the shutter's centring); changing a meaning or units; reserving a new name a
film might already use; tightening validation.

**Additive**: a new uniform, field (with a default that keeps old films the same), channel
spelling, command or library feature. **Fix**: making behaviour match the documented
contract.

## When to bump

Before 1.0, semver's minor number plays the major's role (Cargo's `^0.1` matches
`0.1.x` only):

| change | before 1.0 | from 1.0 |
|---|---|---|
| breaking | `0.x+1.0` | `x+1.0.0` |
| additive | `0.x.y+1` | `x.y+1.0` |
| fix only | `0.x.y+1` | `x.y.z+1` |

Bump `Cargo.toml` in the same PR as the contract change, and add the entry to
`CHANGELOG.md` under `[Unreleased]` (breaking changes in **Breaking**, with what a film
should do instead). A release moves `[Unreleased]` to a dated version heading. Several
changes can share one bump when they land together; a version once in `main` is never
reused for a different contract.

When a minor bump breaks films, update `templates/new/shotglass.toml`, the demo and
shotglass-kit's `requires_shotglass` in step.
