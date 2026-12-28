# filmcraft-helper-ofx

A separate program that runs [OpenFX](https://openfx.org/) (OFX 1.4) image-effect plug-ins for
FilmCraft. Without this program installed,
FilmCraft has no plug-ins and behaves as before.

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

## Use it

1. Put `filmcraft-helper-ofx` in a `helpers` folder next to the FilmCraft program or in FilmCraft's
   data folder, or name it in `FILMCRAFT_HELPER_PATH`.
2. Install OpenFX plug-ins where they normally go (`C:\Program Files\Common Files\OFX\Plugins`,
   `/Library/OFX/Plugins`, `/usr/OFX/Plugins`), or name their folder in `OFX_PLUGIN_PATH`.
3. Start FilmCraft. The Effects panel lists effects and transitions together under OFX: drop a
   transition on a cut.

A project keeps an effect whose plug-in is not installed, with its settings: Effect Controls shows
it as "not installed", the picture is rendered without it, and an export reports it. A transition
whose plug-in is missing or fails is a plain cut.

A plug-in that has the transition context as well as a filter or general one is listed twice.
The transition reads its two clips at any time, also under the transition itself, so one
that bridges a jump cut (Glidecut) gets the frames either side of it.

A new transition gets the length set in Settings, Timeline. A plug-in can ask for another one: OpenFX has
no property for that, so FilmCraft reads its own, `org.filmcraft.PreferredTransitionDuration`, a double
with the length in frames, set on the effect descriptor in the describe action. Other hosts ignore it.
The user can still change the length afterwards.

## Buttons

A plug-in's push buttons are shown in Effect Controls where the plug-in puts them. Pressing one sends
the plug-in `kOfxActionInstanceChanged` with the clip's full-size picture at the playhead. FilmCraft then
saves the parameters it set as one undo step, and shows its message if it has one. This runs in the
background, and Cancel in the Progress panel drops the result. If the effect's settings change before it
is done, the result is dropped too. The command is `effects.pressButton`; `effects.list` names the buttons.

- A parameter that is animated gets a keyframe at the playhead. Keyframes the plug-in sets itself (a
  tracker) are not kept: the last value it sets counts.
- Values set on hidden number parameters are lost, as those are not saved. Hidden text is.
- A transition's buttons are not shown.
- Buttons that open the plug-in's own window or ask a question can't: a question is answered with yes.

## Preset menus

When the user changes a menu or a checkbox, the plug-in gets `kOfxActionInstanceChanged` as for a button,
but with a small version of the picture. The parameters it sets in answer (the settings of a preset, say)
join the change's undo step. A parameter the user changed again meanwhile keeps the newer value.
`effects.setParam` with `"wait": true` waits for the plug-in and lists what it set.

- Other parameters, such as sliders, are not reported this way, so a preset menu does not go back to
  "Custom" when one of its settings is changed by hand.
- A transition's parameters are not reported.

## Files

A string parameter in the mode `kOfxParamStringIsFilePath` gets a menu of the project's pictures and videos
beside its text field. Choosing one sets the parameter to the path of its file; for an image sequence that is
the first picture. The project keeps the path, not the item, so relinking the item does not change it.

## Curves

A parametric parameter is shown in Effect Controls as one curve per dimension, each with a button that
opens its graph. The curve suite's functions work on the points of that graph, and the value between
them is the one the graph draws. A curve that goes round (`OfxParamPropParametricIsPeriodic`, a hue)
does so in both, over a rainbow that starts at red. OpenFX has no property for where red is: with a
range of 0 to 6 it is taken to be at 1, as in openfx-misc.

OpenFX doesn't say which values a graph shows, so that goes by the plug-in's default: from 0, or its
lowest value, to 1 or its highest. A flat line has as much room above it as below, and one at 0 is
between -1 and 1. The plug-in's own drawing behind a curve and its colours are not shown.

Between two keyframes a curve changes shape evenly: at each place along the graph its height goes from the
one to the other. The two need not have the same number of points.

## Limits

- Filters and transitions only: no generators or retimers. A plug-in's extra layer inputs are empty.
- A transition's settings have no keyframes, like those of the built-in ones.
- On an adjustment layer, or in a transition to or from one, a plug-in can't read other frames.
- What a plug-in draws outside the clip's own picture (a glow past its edge) is cut off.

- CPU rendering only: no GPU or OpenGL, and no on-screen controls.
- Values a plug-in sets by itself are passed back only from a button, a menu or a checkbox.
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
