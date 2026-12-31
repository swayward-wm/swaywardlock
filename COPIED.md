# Code copied from swayward

swaywardlock shares no crates with swayward (see the spec, D2). These files are copies, taken
from swayward at one commit so the shared KDL vocabulary and the shaders match the compositor.

Source: `swayward-wm/swayward` at `339f99e8d70c099f75aaad86dcc8b23c9cd32bd2`.

| Destination | Source | Treatment |
|---|---|---|
| `crates/swayward-ui/src/config/copied/macros.rs` | `swayward-config/src/macros.rs` | verbatim |
| `crates/swayward-ui/src/config/copied/merge_with.rs` | `swayward-config/src/utils/merge_with.rs` | verbatim |
| `crates/swayward-ui/src/config/copied/error.rs` | `swayward-config/src/error.rs` | verbatim |
| `crates/swayward-ui/src/config/copied/utils.rs` | `swayward-config/src/utils.rs` | trimmed: `RegexEq` removed, `merge_with` imported from the sibling module |
| `crates/swayward-ui/src/config/copied/color.rs` | `swayward-config/src/appearance/color.rs` | trimmed: `DEFAULT_*_COLOR` and `GradientRelativeTo` removed |
| `crates/swayward-ui/src/config/copied/effects.rs` | `swayward-config/src/appearance/effects.rs` | trimmed: `BackgroundEffect*` removed, imports adjusted |
| `crates/swayward-ui/src/config/copied/shadow.rs` | `swayward-config/src/appearance/border.rs` | trimmed: only `Shadow`, `ShadowOffset`, `ShadowRule` |
| `crates/swayward-ui/src/config/include.rs` (`decode_include`, `parse_with_includes`) | `swayward-config/src/decode.rs` | trimmed: swayward's root sections replaced with generic root decoder, MRU tracking removed, `warn!` qualified |
| `crates/swayward-ui/src/render/memory.rs` | `src/render_helpers/memory.rs` | verbatim |
| `crates/swayward-ui/src/render/texture.rs` | `src/render_helpers/texture.rs` | trimmed: `warn!` qualified as `tracing::warn!` |
| `crates/swayward-ui/src/render/solid_color.rs` | `src/render_helpers/solid_color.rs` | verbatim |
| `crates/swayward-ui/src/render/blur.rs` | `src/render_helpers/blur.rs` | trimmed: tracy spans removed, log macros qualified, paths adjusted |
| `crates/swayward-ui/src/render/shader_element.rs` | `src/render_helpers/shader_element.rs` | trimmed: `TtyRenderer` impl and `AsGlesFrame` removed, tracy spans removed; local fix for non-instanced damage batching |
| `crates/swayward-ui/src/render/border.rs` | `src/render_helpers/border.rs` | trimmed: `TtyRenderer` impl removed, `NiriRenderer` → `GlesRenderer`, tracy spans removed |
| `crates/swayward-ui/src/render/shadow.rs` | `src/render_helpers/shadow.rs` | trimmed: as `border.rs` |
| `crates/swayward-ui/src/render/resources.rs` | `src/render_helpers/resources.rs` | trimmed: tracy span removed, log macros qualified, batch limit shared with `shader_element.rs` |
| `crates/swayward-ui/src/render/offscreen.rs` (`encompassing_geo`, `create_texture`, `render_to_encompassing_texture`, `render_to_texture`, `render_elements`) | `src/render_helpers/mod.rs` | trimmed: only these functions; tracy span and sync point removed, `Transform::Normal` fixed, `Abgr8888` fixed, transparent padding and a texture size check added, elements drawn in the order given |
| `crates/swayward-ui/src/render/shadow_geometry.rs` | `src/layout/shadow.rs` | trimmed: `NiriRenderer` → `GlesRenderer`, config paths adjusted |
| `crates/swayward-ui/src/animation/mod.rs` | `src/animation/mod.rs` | trimmed: config paths adjusted, tracy span removed |
| `crates/swayward-ui/src/animation/bezier.rs`, `spring.rs` | `src/animation/` | verbatim |
| `crates/swayward-ui/src/animation/clock.rs` | `src/animation/clock.rs` | trimmed: `get_monotonic_time` inlined (libc instead of rustix) |
| `crates/swayward-ui/src/config/copied/animations/decode.rs` | `swayward-config/src/animations/decode.rs` | trimmed: imports, `decode_node` made public, product name in an error message |
| `crates/swayward-ui/src/config/copied/animations/types.rs` | `swayward-config/src/animations/types.rs` | trimmed: only `Animation`, `Kind`, `EasingParams`, `Curve`, `SpringParams` |
| `crates/swayward-ui/src/render/shaders/mod.rs` | `src/render_helpers/shaders/mod.rs` | rewritten from the original: only border, shadow and blur programs |
| `crates/swayward-ui/src/render/shaders/postprocess.frag` (`hash12`, `saturate`) | `src/render_helpers/shaders/postprocess.frag` | ported: the two functions and the noise/saturation lines of `postprocess()`, in a new shader with hyprlock's vibrancy (see Other copied files); not checked by `contrib/copied-diff`. `hash12` is David Hoskins' (MIT) |
| `contrib/package-version` | `contrib/package-version` | verbatim |
| `contrib/check-release-consistency` | `contrib/check-release-consistency` | trimmed: one package, no workspace crates, no `.SRCINFO`, tag `swaywardlock-vVERSION`; adds the `Cargo.lock` check for a single package |
| `contrib/test-release-consistency` | `contrib/test-release-consistency` | trimmed: swaywardlock's spec and `build-deb` greps instead of the foot recommendation, no `.SRCINFO` case, adds a wrong-tag case |
| `contrib/build-deb` | `contrib/build-deb` | rewritten around the same skeleton: one binary, the PAM conffile, man page, completions, converters, examples; the same shlibdeps handling, with `login` and `python3` added by hand |
| `flake.nix` | `flake.nix` | adapted: same Linux systems, package/debug/checks/dev-shell/formatter/overlay structure; locker dependencies, Cargo version, GPL-3.0-or-later, PAM and package checks instead of compositor resources |
| `flake.lock` | `flake.lock` | generated by Nix with the same nixpkgs pin; identical lock graph |
| `.github/workflows/release.yml` | `.github/workflows/release.yml` | modelled on it, not diffed: same jobs and names, no wiki checks, nothing compositor-specific; verify jobs run `contrib/verify-installed` (not copied; written here) |
| `crates/swayward-ui/src/render/shaders/blur.vert`, `blur_down.frag`, `blur_up.frag`, `border.frag`, `shadow.frag`, `rounding_alpha.frag`, `texture.vert` | `src/render_helpers/shaders/` | verbatim |

Not copied, written for swaywardlock: the widget nodes (`crates/swayward-ui/src/config/widgets.rs`), the ring
(`crates/swayward-ui/src/render/ring.rs`, a port of swaylock's `render.c`), background fitting
(`crates/swayward-ui/src/render/background.rs`, after swaylock's `background-image.c`), the rotated texture element
(`crates/swayward-ui/src/render/rotated.rs`) and everything else.

## Other copied files

Not swayward code, so outside the table above and not checked by `contrib/copied-diff`.

| Destination | Source | Licence |
|---|---|---|
| `crates/swayward-ui/src/render/shaders/postprocess.frag` (`doubleCircleSigmoid`, `rgb2hsl`, `hsl2rgb`, `vibrancyBoost`) | hyprlock `src/renderer/Shaders.hpp` `FRAGBLUR1` at `0332e40`, ported: the vibrancy branch of its `main` became `vibrancyBoost`, out of the blur pass | BSD-3-Clause, Copyright (c) 2024, Hypr Development (hyprlock `LICENSE`) |
| `contrib/fixtures/hyprlock-example.conf` | hyprlock `assets/example.conf` at `0332e40`, verbatim apart from a two-line header comment naming the source | BSD-3-Clause, Copyright (c) 2024, Hypr Development (hyprlock `LICENSE`) |

## Keeping up

Copies drift on purpose. To check them:

```
contrib/copied-diff [path/to/swayward] [sha]
```

For every file above it reports whether our copy still matches swayward at the source sha (a
`verbatim` copy that differs fails the script), and whether swayward changed the source between
that sha and `sha` (default: the checkout's HEAD). Run it by hand when swayward fixes something in
a copied file; it is not a CI gate. When you take a change, update the source sha here.
