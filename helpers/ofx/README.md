# filmcraft-helper-ofx

A separate program that runs [OpenFX](https://openfx.org/) (OFX 1.4) image-effect plug-ins for
FilmCraft. **Status: the helper and its link work; FilmCraft itself does not use them yet.**

Plug-ins are closed-source native code, and calling them needs `unsafe`, which the FilmCraft
workspace forbids. So they run here, in another process with its own Cargo workspace. If a plug-in
crashes or hangs, only this program stops: the render reports an error and the helper is started
again. An effect that keeps crashing it is turned off.

| Part | What it is |
|---|---|
| `../../crates/helper-host` | FilmCraft's side and the protocol, in safe Rust |
| `ofx-host` | the OpenFX host: loads plug-ins and implements the OFX suites |
| `src/main.rs` | the helper program |
| `test-plugin` | a small OpenFX plug-in to test against |
| `examples/render_frame.rs` | sends one picture through an effect |

Messages are lines of JSON over stdin / stdout. Pixels go through a shared file as premultiplied
RGBA `f32`. The protocol is the same as EffectCraft's.

## Limits

- CPU rendering only: no GPU or OpenGL, and no on-screen controls.
- Push buttons and values a plug-in sets itself are not passed back.
- It is not a security sandbox: a plug-in has the user's own rights.

## Build and test

From this folder (Windows shown; on Linux use `Contents/Linux-x86-64` and `libfc_test_ofx.so`):

```sh
cargo build --release --manifest-path test-plugin/Cargo.toml
mkdir -p target/ofx-test/fc-test-ofx.ofx.bundle/Contents/Win64
cp test-plugin/target/release/fc_test_ofx.dll target/ofx-test/fc-test-ofx.ofx.bundle/Contents/Win64/fc-test-ofx.ofx
FC_TEST_OFX_BUNDLE=$PWD/target/ofx-test/fc-test-ofx.ofx.bundle cargo test --workspace
```

Without `FC_TEST_OFX_BUNDLE` the plug-in tests print a note and check nothing.
`filmcraft-helper-ofx --list [path]` prints the effects it finds.

Sources and licences: [ATTRIBUTION.md](ATTRIBUTION.md).
