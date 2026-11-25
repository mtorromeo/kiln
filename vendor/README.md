# Vendored crates

## librqbit-tracker-comms 9.1.0

Apache-2.0, https://github.com/ikatson/rqbit. Patched in
`src/tracker_comms_udp.rs` (`UdpTrackerClient::new`): the UDP tracker socket
falls back to `0.0.0.0` when binding `[::]` fails. The Miyoo Mini kernel has no
IPv6, so upstream fails with EAFNOSUPPORT when the session starts. Remove the
copy when upstream has the fallback (open pull request
https://github.com/ikatson/rqbit/pull/707).

## Slint 1.20.0 (upstream main, commit febf9fa)

Apache-2.0 OR GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR
LicenseRef-Slint-Software-3.0, https://github.com/slint-ui/slint.

`slint/` holds the crates of the Slint workspace that Kiln's build reaches, at
the same paths as upstream, so the `[patch.crates-io]` entries in the root
`Cargo.toml` point at them. Version 1.20.0 is not released yet, so Kiln builds
against this snapshot. The root manifest of `slint/` is upstream's workspace
manifest with `members` cut down to these crates. The root `Cargo.toml` of
Kiln excludes `vendor/slint`, because that directory is a workspace of its own.

Three changes differ from upstream. Each one is in a `Cargo.toml`:

- `internal/core`: `parley` has `default-features = false` and `std`. The
  `complex-scripts` feature, which is in `default`, turns on parley's
  `complex-scripts` feature. Without it, the crate forced ICU's dictionary and
  LSTM data (about 3 MB) into every non-wasm build.
- `internal/common`: `fontique` has `default-features = false` and `std`. The
  default features turn on `system`, which on Linux builds fontconfig, and
  fontconfig can't be linked into the static musl binary.
- `internal/renderers/software`: `systemfonts` is no longer part of `std`.
  `std` turned on the shared font path, and through it the system font
  features. Kiln does not use the system font list: it registers its own fonts
  in `kiln-slintui/src/fonts.rs`.

Kiln uses `unstable-fontique-012` for the shared font collection, and no longer
`software-renderer-systemfonts`.

The text layout cache of Slint 1.18.1 dropped the entries of text that stayed
on screen, so a title stopped redrawing. Upstream main fixed that in
https://github.com/slint-ui/slint/pull/14543, so this snapshot needs no change
for it. The copies of `fontique`, `parley` and `i-slint-core` that Kiln used to
vendor are gone.

To update the snapshot, copy the same crate directories from a newer upstream
revision and make the three changes again. Remove the snapshot when a Slint
release has all three changes.
