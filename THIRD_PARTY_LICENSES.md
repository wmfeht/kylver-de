# Third-party notices

Kylver's [MIT license](LICENSE) covers its own code. The following assets and
vendored components retain their upstream terms. The installer keeps this file
and its linked license texts together, under `/usr/share/licenses/kylver-de/`
for the Arch package or `$XDG_DATA_HOME/kylver/licenses/` for a local install.

## Icons and emoji

- The SVG paths in `crates/kylver-kit/src/icons.rs` come from
  [Lucide](https://github.com/lucide-icons/lucide), including icons derived
  from [Feather](https://github.com/feathericons/feather).
  [Lucide ISC and Feather MIT notices](data/licenses/Lucide-ISC.txt).
- `data/emojis/emojis.json` contains emoji, names and search keywords derived
  from [Unicode CLDR](https://github.com/unicode-org/cldr).
  [Unicode License v3](data/licenses/Unicode-3.0.txt).

## Themes and wallpapers

- [Osaka Jade](https://github.com/omacom/omarchy-osaka-jade-theme/tree/bc18781cdd0102f86cbc3e82c6bd6d420c8025b9)
  supplies the palette for the stock Osaka Jade theme (`data/themes/osaka-jade.toml`).
  [Justin Lowry and David Heinemeier Hansson, MIT](data/licenses/Osaka-Jade-MIT.txt).
- The bundled theme photographs under `data/wallpapers/` retain the
  [Unsplash License](https://unsplash.com/license). Photographer credits,
  source links, dimensions, and SHA-256 digests are packaged alongside the
  assets in `data/wallpapers/CREDITS.md` and `data/wallpapers/sources.json`.

## Luau

Kylver enables `luau` and `vendored` on [mlua](https://github.com/mlua-rs/mlua)
0.11.6. `mlua-sys` 0.10.0 builds [Luau](https://github.com/luau-lang/luau)
709 from `luau0-src` 0.18.3+luau709. The Lua and LuaJIT source crates in
`Cargo.lock` are alternative backends. Kylver selects Luau.
See the [mlua and rlua](data/licenses/mlua-MIT.txt) and
[Luau and Lua](data/licenses/Luau-MIT.txt) MIT notices.

## Rune and its vendored dependencies

Kylver uses `rune`, `rune-kit` and their internal crates at
[Rune revision `77fbc5b60c2aaeffe11997446d6e6f74f6de1b6e`](https://github.com/anomalyco/rune/tree/77fbc5b60c2aaeffe11997446d6e6f74f6de1b6e).
[Rune MIT license](data/licenses/Rune-MIT.txt).

- The workspace patches [wgpu](https://github.com/gfx-rs/wgpu), `wgpu-hal`
  and `naga` to Rune's vendored versions, all 30.0.1. Rune maintains the
  [patches and sources](https://github.com/anomalyco/rune/tree/77fbc5b60c2aaeffe11997446d6e6f74f6de1b6e/vendor).
  All three are available under [MIT](data/licenses/wgpu-MIT.txt) or
  [Apache-2.0](data/licenses/Apache-2.0.txt).
- `rune-text` embeds [Inter](data/licenses/Inter-OFL-1.1.txt) and
  [IBM Plex Mono](data/licenses/IBMPlexMono-OFL-1.1.txt) under the SIL Open
  Font License 1.1. Kylver discovers Nerd Fonts on the user's system.
- `rune-text` and `rune-svg` include code derived from Skia and `tiny-skia-path`.
  [BSD-3-Clause notice](data/licenses/Skia-BSD-3-Clause.txt).
- Rune's Linux autoscroll cursors derive from Chromium's `ui/resources/cursors`.
  [Chromium BSD-3-Clause notice](data/licenses/Chromium-BSD-3-Clause.txt).
  `rune-a11y` also incorporates work from AccessKit, Chromium and kurbo.
  [Accessibility notices](data/licenses/Rune-a11y.md).
- `rune-highlights` translates the WebAssembly module from
  `@pierre/highlights` 0.2.0 into Rust at build time and uses its language
  and token tables. [Pierre Apache-2.0 license](data/licenses/Highlights-Apache-2.0.txt).

## TLS and bundled data

- Rustls uses [AWS-LC](https://github.com/aws/aws-lc) through
  [aws-lc-rs 1.19.0](data/licenses/aws-lc-rs.txt). `aws-lc-sys` 0.47.0
  builds the bundled native library. Its [license notices](data/licenses/AWS-LC.txt)
  cover AWS-LC, BoringSSL, OpenSSL and other included code.
  See also the [Fiat Cryptography MIT license](data/licenses/Fiat-Crypto-MIT.txt).
- `webpki-roots` 1.0.12 supplies Mozilla's root certificates.
  [Community Data License Agreement – Permissive 2.0](data/licenses/webpki-roots-CDLA-2.0.txt).
- `encoding_rs` 0.8.44 ([MIT](data/licenses/encoding_rs-MIT.txt) or
  [Apache-2.0](data/licenses/Apache-2.0.txt)) incorporates WHATWG Encoding
  Standard data. [WHATWG BSD-3-Clause notice](data/licenses/WHATWG-BSD-3-Clause.txt).
- `subtle` 2.6.1 provides constant-time primitives.
  [BSD-3-Clause notice](data/licenses/subtle-BSD-3-Clause.txt).

## Wayland protocols

- `protocols/frog-color-management-v1.xml` is an experimental color management
  protocol definition compiled into `kylver-protocol` as a server-only
  compatibility shim.
  [MIT notice](data/licenses/frog-color-management-MIT.txt).

## Rust dependencies

`Cargo.lock` records resolved versions. Each package declares its license in
its Cargo metadata. To review the dependency graph and check it against
`deny.toml`, run:

```sh
cargo tree --locked --workspace
cargo deny check licenses
```

When updating a vendored dependency or bundled asset, check its upstream
notices, refresh the texts in `data/licenses/` and update this list.
