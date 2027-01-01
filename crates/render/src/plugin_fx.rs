//! Plug-in effects: effects that run in a helper program (`filmcraft-helper-host`), such as
//! OpenFX plug-ins.
//!
//! [`scan`] starts the helpers it finds and registers their effects with `filmcraft-project`, so
//! they are listed, keyframed and saved like built-in ones. [`apply`] renders one: it sends the
//! layer to the helper and takes the result back. An effect that fails leaves the layer as it was,
//! and [`failures`] counts it so an export can say so. [`transition`] does the same for a transition
//! between two clips; one that fails is a plain cut.
//!
//! Plug-ins get display-encoded colour (premultiplied), which is what video plug-ins expect,
//! rather than FilmCraft's linear light. The curve has no clamp, so values above white survive.

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock, PoisonError, RwLock};

use filmcraft_color::{linear_to_srgb, srgb_to_linear};
use filmcraft_geom::Vec2;
use filmcraft_helper_host::client::{turn_id, with_turn_id};
use filmcraft_helper_host::plugin::{
    EffectPlugin, PluginFrame, PluginHost, PluginImage, PluginManifest, PluginParam, PluginParamKind, PluginParams, Share, TransitionParams, TransitionSpan,
    curve_points, curve_text, plugins,
};
use filmcraft_project::effect::{PLUGIN_PREFIX, PluginButton, PluginEffect, register_plugin_effects};
use filmcraft_project::{ClipId, EffectDef, EffectInstance, EffectKind, ItemId, ParamDef, ParamKind, ParamValue, Project, Sequence, TrackItem, Transition};
use filmcraft_time::Tick;
use rayon::prelude::*;

use crate::effects::FxCtx;
use crate::image::Image;

/// The most transparent pixels a plug-in may ask for around the layer.
const MAX_PADDING: u32 = 2048;

type Px = [f32; 4];

fn registry() -> &'static RwLock<HashMap<&'static str, Arc<dyn EffectPlugin>>> {
    static R: OnceLock<RwLock<HashMap<&'static str, Arc<dyn EffectPlugin>>>> = OnceLock::new();
    R.get_or_init(Default::default)
}

/// What [`scan`] found.
#[derive(Clone, Debug, Default)]
pub struct Scan {
    /// Effects registered by this scan.
    pub added: usize,
    /// Helpers or plug-ins that could not be loaded, and why.
    pub errors: Vec<String>,
}

/// Start the effect helpers installed next to the app, in `config_dir` and on
/// `FILMCRAFT_HELPER_PATH`, and register their effects. Does nothing when there is no helper.
/// Slow with large plug-in collections: call it off the UI thread.
pub fn scan(config_dir: Option<PathBuf>) -> Scan {
    if let Some(dir) = &config_dir {
        filmcraft_helper_host::blocklist::set_state_dir(dir.clone());
    }
    scan_paths(&filmcraft_helper_host::default_search_paths(config_dir.as_deref()))
}

/// Held while a scan runs.
static SCANNING: Mutex<()> = Mutex::new(());

/// Whether a scan is running: an effect that is missing now may be about to arrive.
pub fn scanning() -> bool {
    matches!(SCANNING.try_lock(), Err(std::sync::TryLockError::WouldBlock))
}

/// Wait for a running scan, so an export started right after launch has its plug-ins.
pub fn wait_for_scan() {
    drop(SCANNING.lock().unwrap_or_else(PoisonError::into_inner));
}

/// [`scan`] for the helper programs in `paths` only.
pub fn scan_paths(paths: &[PathBuf]) -> Scan {
    let _scanning = SCANNING.lock().unwrap_or_else(PoisonError::into_inner);
    let found = filmcraft_helper_host::scan_paths(paths, false);
    let errors = found["errors"].as_array().into_iter().flatten().filter_map(|e| e.as_str().map(str::to_owned)).collect();
    Scan { added: register(), errors }
}

/// Register the effects helpers offer that are not registered yet.
fn register() -> usize {
    let mut effects = Vec::new();
    let mut known = registry().write().unwrap_or_else(PoisonError::into_inner);
    for p in plugins() {
        let id = format!("{PLUGIN_PREFIX}{}", p.manifest().id);
        if known.contains_key(id.as_str()) {
            continue;
        }
        let id = leak(&id);
        effects.push(definition(id, p.manifest()));
        known.insert(id, p);
    }
    // the renderer knows them before anything can apply them
    drop(known);
    register_plugin_effects(effects)
}

/// Definitions live as long as the app, like the built-in ones.
fn leak(s: &str) -> &'static str {
    Box::leak(s.to_owned().into_boxed_str())
}

/// The parameter holding the depth of a 3D point, whose x and y are a point parameter.
fn depth_id(id: &str) -> String {
    format!("{id}__z")
}

/// The longest starting length a plug-in transition may ask for.
const MAX_TRANSITION_FRAMES: u32 = 10_000;

/// How the ids of our own plug-ins start.
const OWN_IDS: &[&str] = &["com.nangtani.", "local."];

/// The Effects panel folder of the plug-in `id`. The only helper there is hosts OpenFX.
fn folder(id: &str) -> &'static [&'static str] {
    use filmcraft_project::vtransition::{OFX_FOLDER_KEY, OWN_PLUGINS_FOLDER_KEY};
    if OWN_IDS.iter().any(|own| id.starts_with(own)) { &[OWN_PLUGINS_FOLDER_KEY] } else { &[OFX_FOLDER_KEY] }
}

fn definition(id: &'static str, m: &PluginManifest) -> PluginEffect {
    let mut points = Vec::new();
    // the host sets a transition's progress
    let shown = m.params.iter().filter(|p| m.transition.as_ref().is_none_or(|t| p.id != t.progress));
    let mut params: Vec<ParamDef> = shown.flat_map(|p| param_defs(p, &mut points)).collect();
    let kind = if m.transition.is_some() { EffectKind::VideoTransition } else { EffectKind::Video };
    if m.transition.is_some() {
        // like the built-in transitions, whose settings have no keyframes
        params.iter_mut().for_each(|p| p.animatable = false);
    }
    let category = folder(&m.id);
    let def = EffectDef { id, name: leak(&m.name), kind, category, params, intrinsic: false, accelerated: false, float32: true, yuv: false };
    // a length no one could mean is as good as none
    let transition_frames = m.transition.as_ref().and_then(|t| t.frames).filter(|f| (1..=MAX_TRANSITION_FRAMES).contains(f));
    let buttons = m.buttons.iter().map(|b| PluginButton {
        id: leak(&b.id),
        label: leak(&b.name),
        group: (!b.group.is_empty()).then(|| leak(&b.group)),
        at: m.params.iter().take(b.at).map(|p| rows(&p.kind)).sum(),
    });
    let buttons = buttons.collect();
    let files = m.params.iter().filter(|p| matches!(p.kind, PluginParamKind::Text { file: true, .. })).map(|p| leak(&p.id)).collect();
    let share = |p: &PluginParam| match p.kind {
        PluginParamKind::Slider { share: Some(Share::Width(part)), .. } => Some((leak(&p.id), (part, 0.0))),
        PluginParamKind::Slider { share: Some(Share::Height(part)), .. } => Some((leak(&p.id), (0.0, part))),
        _ => None,
    };
    let sizes = m.params.iter().filter_map(share).collect();
    PluginEffect { def, points, sizes, transition_frames, buttons, files }
}

/// How many definitions [`param_defs`] makes of a parameter.
fn rows(kind: &PluginParamKind) -> usize {
    match kind {
        PluginParamKind::Layer | PluginParamKind::Hidden { .. } => 0,
        PluginParamKind::Point3 { .. } => 2,
        _ => 1,
    }
}

/// The rows of a plug-in parameter. Layer inputs and hidden plug-in data have none.
fn param_defs(p: &PluginParam, points: &mut Vec<(&'static str, (f64, f64))>) -> Vec<ParamDef> {
    let id = leak(&p.id);
    let label = leak(&p.name);
    let group = (!p.group.is_empty()).then(|| leak(&p.group));
    let def = |id, label, kind, default, animatable| ParamDef { id, label, kind, default, animatable, group };
    let depth = |z| ParamKind::Float { min: -1e6, max: 1e6, soft_min: z - 1000.0, soft_max: z + 1000.0, unit: "", decimals: 2 };
    let auto = || ParamValue::Vec2(Vec2::new(f64::NAN, f64::NAN));
    match &p.kind {
        PluginParamKind::Slider { default, min, max, slider_min, slider_max, decimals, integer, .. } => {
            let kind = ParamKind::Float {
                min: *min,
                max: *max,
                soft_min: slider_min.unwrap_or(*min),
                soft_max: slider_max.unwrap_or(*max),
                unit: "",
                decimals: if *integer { 0 } else { *decimals },
            };
            vec![def(id, label, kind, ParamValue::Float(*default), true)]
        }
        PluginParamKind::Angle { default } => vec![def(id, label, ParamKind::Angle, ParamValue::Float(*default), true)],
        PluginParamKind::Checkbox { default } => vec![def(id, label, ParamKind::Bool, ParamValue::Bool(*default), true)],
        PluginParamKind::Popup { options, default } => {
            let options: Vec<&'static str> = options.iter().map(|o| leak(o)).collect();
            vec![def(id, label, ParamKind::Choice(Box::leak(options.into_boxed_slice())), ParamValue::Choice(*default), false)]
        }
        PluginParamKind::Point { default } => {
            points.push((id, (default[0], default[1])));
            vec![def(id, label, ParamKind::Point, auto(), true)]
        }
        PluginParamKind::Color { default } => vec![def(id, label, ParamKind::Color, ParamValue::Color(default.map(|v| v as f32)), true)],
        PluginParamKind::Point3 { default } => {
            let z = def(leak(&depth_id(id)), leak(&format!("{label} Z")), depth(default[2]), ParamValue::Float(default[2]), true);
            let mut xy = def(id, label, ParamKind::Point, ParamValue::Vec2(Vec2::new(default[0], default[1])), true);
            xy.group = group;
            vec![xy, z]
        }
        PluginParamKind::Text { default, .. } => vec![def(id, label, ParamKind::Text, ParamValue::Text(default.clone()), false)],
        PluginParamKind::Curve { default, range, values, red } => {
            vec![def(id, label, ParamKind::Curve { hue: red.is_some() }, ParamValue::Curve(to_graph(default, *range, *values, *red)), true)]
        }
        PluginParamKind::Layer | PluginParamKind::Hidden { .. } => Vec::new(),
    }
}

/// The points of a plug-in's curve as FilmCraft keeps them: `range` and `values`, in the plug-in's units, are 0 to 1,
/// and a hue curve starts at red.
fn to_graph(points: &[[f64; 2]], range: [f64; 2], values: [f64; 2], red: Option<f64>) -> Vec<[f32; 2]> {
    let unit = |v: f64, [a, b]: [f64; 2]| (v - a) / (b - a);
    let along = |x: f64| red.map_or_else(|| unit(x, range), |red| ((x - red) / (range[1] - range[0])).rem_euclid(1.0));
    let mut out: Vec<_> = points.iter().map(|p| [along(p[0]) as f32, unit(p[1], values) as f32]).collect();
    out.sort_by(|a, b| a[0].total_cmp(&b[0]));
    out
}

/// The inverse of [`to_graph`]. Without points it is what the graph draws then: the diagonal, or for a hue curve
/// the line in the middle.
fn from_graph(points: &[[f32; 2]], range: [f64; 2], values: [f64; 2], red: Option<f64>) -> Vec<[f64; 2]> {
    let points = match points {
        [] if red.is_some() => &[[0.0, 0.5]][..],
        [] => &[[0.0, 0.0], [1.0, 1.0]],
        _ => points,
    };
    let place = |v: f32, [a, b]: [f64; 2]| a + f64::from(v) * (b - a);
    let along = |x: f32| match red {
        None => place(x, range),
        Some(red) => {
            let period = range[1] - range[0];
            range[0] + (red - range[0] + f64::from(x) * period).rem_euclid(period)
        }
    };
    let mut out: Vec<_> = points.iter().map(|p| [along(p[0]), place(p[1], values)]).collect();
    out.sort_by(|a, b| a[0].total_cmp(&b[0]));
    out
}

/// Where the layer sits in the buffer a plug-in gets.
#[derive(Clone, Copy)]
struct Grid {
    /// Transparent pixels added on every side.
    pad: u32,
    /// Buffer pixels per full-resolution clip pixel.
    scale: f64,
    /// The layer's size in clip pixels.
    layer: [f64; 2],
}

/// Parameter values at `t` in declaration order, as plug-in API 2 wants them. A parameter the
/// instance does not have reads as its default.
fn flatten(m: &PluginManifest, e: &EffectInstance, t: Tick, g: Grid) -> (Vec<f64>, Vec<String>) {
    let (mut flat, mut texts) = (Vec::with_capacity(m.flat_len()), Vec::new());
    let value = |id: &str| e.param(id).map(|p| p.value_at(t));
    let number = |id: &str, default: f64| match value(id) {
        Some(ParamValue::Float(v)) if v.is_finite() => v,
        _ => default,
    };
    let place = |v: f64| v * g.scale + f64::from(g.pad);
    let point = |flat: &mut Vec<f64>, id: &str, default: [f64; 2]| {
        let v = match value(id) {
            Some(ParamValue::Vec2(v)) => [v.x, v.y],
            _ => default,
        };
        flat.extend([0, 1].map(|i| place(if v[i].is_finite() { v[i] } else { default[i] })));
    };
    for p in &m.params {
        match &p.kind {
            PluginParamKind::Slider { default, integer, min, max, share, .. } => {
                let v = number(&p.id, share.map_or(*default, |s| s.of(g.layer))).clamp(*min, *max);
                flat.push(if *integer { v.round() } else { v });
            }
            PluginParamKind::Angle { default } => flat.push(number(&p.id, *default)),
            PluginParamKind::Checkbox { default } => flat.push(f64::from(u8::from(value(&p.id).and_then(|v| v.as_bool()).unwrap_or(*default)))),
            PluginParamKind::Popup { default, options } => {
                let i = match value(&p.id) {
                    Some(ParamValue::Choice(i)) if (i as usize) < options.len() => i,
                    _ => *default,
                };
                flat.push(f64::from(i));
            }
            PluginParamKind::Point { default } => point(&mut flat, &p.id, [default[0] * g.layer[0], default[1] * g.layer[1]]),
            PluginParamKind::Point3 { default } => {
                point(&mut flat, &p.id, [default[0], default[1]]);
                flat.push(number(&depth_id(&p.id), default[2]));
            }
            PluginParamKind::Color { default } => match value(&p.id).and_then(|v| v.as_color()) {
                Some(c) => flat.extend(c.map(f64::from)),
                None => flat.extend(default),
            },
            PluginParamKind::Layer => flat.push(-1.0),
            PluginParamKind::Text { default, .. } | PluginParamKind::Hidden { default } => texts.push(match value(&p.id) {
                Some(ParamValue::Text(s)) => s,
                _ => default.clone(),
            }),
            PluginParamKind::Curve { default, range, values, red } => texts.push(match e.param(&p.id).map(|p| p.curve_at(t, red.is_some())) {
                // the default exactly as the plug-in has it
                Some(ParamValue::Curve(c)) if c != to_graph(default, *range, *values, *red) => curve_text(&from_graph(&c, *range, *values, *red)),
                _ => curve_text(default),
            }),
        }
    }
    (flat, texts)
}

/// The inverse of [`flatten`] for what differs between `before` and `after`: the parameters to set and
/// their values.
fn changes(m: &PluginManifest, before: (&[f64], &[String]), after: (&[f64], &[String]), g: Grid) -> Vec<(String, ParamValue)> {
    let mut out = Vec::new();
    let (mut at, mut text) = (0, 0);
    let unplace = |v: f64| (v - f64::from(g.pad)) / g.scale;
    for p in &m.params {
        if p.kind.is_text() {
            if let (Some(b), Some(a)) = (before.1.get(text), after.1.get(text))
                && a != b
            {
                let value = match &p.kind {
                    PluginParamKind::Curve { range, values, red, .. } => curve_points(a).map(|c| ParamValue::Curve(to_graph(&c, *range, *values, *red))),
                    _ => Some(ParamValue::Text(a.clone())),
                };
                out.extend(value.map(|v| (p.id.clone(), v)));
            }
            text += 1;
            continue;
        }
        let slots = at..at + p.kind.width();
        at = slots.end;
        let (Some(b), Some(v)) = (before.0.get(slots.clone()), after.0.get(slots)) else { break };
        if v == b || !v.iter().all(|v| v.is_finite()) {
            continue;
        }
        let point = || ParamValue::Vec2(Vec2::new(unplace(v[0]), unplace(v[1])));
        let value = match &p.kind {
            PluginParamKind::Slider { min, max, integer, .. } => {
                let v = v[0].clamp(*min, *max);
                ParamValue::Float(if *integer { v.round() } else { v })
            }
            PluginParamKind::Angle { .. } => ParamValue::Float(v[0]),
            PluginParamKind::Checkbox { .. } => ParamValue::Bool(v[0] != 0.0),
            PluginParamKind::Popup { options, .. } if v[0] >= 0.0 && (v[0] as usize) < options.len() => ParamValue::Choice(v[0] as u32),
            PluginParamKind::Point { .. } => point(),
            PluginParamKind::Point3 { .. } => {
                if v[2] != b[2] {
                    out.push((depth_id(&p.id), ParamValue::Float(v[2])));
                }
                if v[..2] == b[..2] {
                    continue;
                }
                point()
            }
            PluginParamKind::Color { .. } => ParamValue::Color([0, 1, 2, 3].map(|i| v[i] as f32)),
            _ => continue,
        };
        out.push((p.id.clone(), value));
    }
    out
}

/// Apply `f` to the straight colour of a premultiplied pixel.
#[inline]
fn map_colour(p: Px, f: impl Fn(f32) -> f32) -> Px {
    let a = p[3];
    if a == 1.0 {
        [f(p[0]), f(p[1]), f(p[2]), a]
    } else if a > 0.0 {
        [f(p[0] / a) * a, f(p[1] / a) * a, f(p[2] / a) * a, a]
    } else {
        p
    }
}

/// The layer in display-encoded colour with `pad` transparent pixels around it.
fn encode(img: &Image, pad: u32) -> (u32, u32, Vec<Px>) {
    let pad = pad as usize;
    let (w, h) = (img.w + 2 * pad, img.h + 2 * pad);
    let mut out = vec![[0.0; 4]; w * h];
    let (src, _) = img.px.as_chunks::<4>();
    out.par_chunks_mut(w).skip(pad).zip(src.par_chunks(img.w.max(1))).for_each(|(row, src)| {
        for (d, s) in row.iter_mut().skip(pad).zip(src) {
            *d = map_colour(*s, linear_to_srgb);
        }
    });
    (w as u32, h as u32, out)
}

/// Put a padded, display-encoded result back into the layer.
fn decode(img: &mut Image, pad: u32, width: u32, pixels: &[Px]) {
    let (pad, w) = (pad as usize, img.w.max(1));
    img.px.par_chunks_mut(w * 4).zip(pixels.par_chunks(width as usize).skip(pad)).for_each(|(row, src)| {
        for (d, s) in row.as_chunks_mut::<4>().0.iter_mut().zip(src.iter().skip(pad)) {
            *d = map_colour(*s, srgb_to_linear);
        }
    });
}

/// Answers a plug-in's questions during a render.
struct Host<'a> {
    e: &'a EffectInstance,
    cx: &'a FxCtx<'a>,
    manifest: &'a PluginManifest,
    grid: Grid,
    key: u64,
}

impl PluginHost for Host<'_> {
    fn input_at(&self, t: f64) -> Option<PluginImage> {
        let (env, e, dt) = (self.cx.env?, self.e, t - self.cx.seconds);
        let img = elsewhere(|| env.frame(dt, e))??;
        let (width, height, pixels) = encode(&img, 0);
        Some(PluginImage { width, height, pixels, origin: [0.0; 2], scale: self.grid.scale })
    }
    fn layer_input(&self, _: &str, _: f64) -> Option<PluginImage> {
        None
    }
    fn params_at(&self, t: f64) -> Option<(Vec<f64>, Vec<String>)> {
        let dt = t - self.cx.seconds;
        let at = self.cx.env.and_then(|env| env.effect_time(dt)).unwrap_or(self.cx.t + Tick::from_seconds_f64(dt));
        Some(flatten(self.manifest, self.e, at, self.grid))
    }
    fn param_key_times(&self, id: &str) -> Vec<f64> {
        let keys = self.e.param(id).map(|p| p.keyframes.as_slice()).unwrap_or_default();
        keys.iter().map(|k| (k.time - self.cx.t).seconds() + self.cx.seconds).collect()
    }
    fn frame_rate(&self) -> f64 {
        self.cx.frame_rate
    }
    fn time(&self) -> f64 {
        self.cx.seconds
    }
    fn instance_key(&self) -> u64 {
        self.key
    }
    fn frame_range(&self) -> Option<(f64, f64)> {
        self.cx.env.map(|env| (0.0, env.clip_seconds()))
    }
    fn cancelled(&self) -> bool {
        filmcraft_media::cancel::cancelled()
    }
}

/// Run `f` on a thread pool of its own and wait without taking other work.
///
/// Answering a plug-in renders another frame while this thread holds the helper's turn. On the
/// shared pool, this thread would pick up other frames while it waits, and threads doing part of
/// the answer could pick up a frame that needs the helper and block on that turn: neither would
/// finish. The answer still acts as this thread for the helper, so an effect of the same helper
/// inside it goes through. An answer that asks again, as plug-ins on adjustment layers over each
/// other do, holds one thread of its pool while it waits, so each level has a pool of its own.
fn elsewhere<R: Send>(f: impl FnOnce() -> R + Send) -> Option<R> {
    thread_local! {
        /// How many answers this thread is inside of.
        static LEVEL: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    }
    static POOLS: Mutex<Vec<Arc<rayon::ThreadPool>>> = Mutex::new(Vec::new());
    let level = LEVEL.get();
    let pool = {
        let mut pools = POOLS.lock().unwrap_or_else(PoisonError::into_inner);
        // (a level is only reached from a thread of the one before it)
        if pools.len() <= level {
            let threads = std::thread::available_parallelism().map_or(4, |n| n.get()).clamp(2, 16);
            let name = move |i| format!("filmcraft-plugin-input-{level}-{i}");
            let made = rayon::ThreadPoolBuilder::new().num_threads(threads).thread_name(name).start_handler(move |_| LEVEL.set(level + 1)).build();
            pools.push(Arc::new(made.ok()?));
        }
        pools.get(level)?.clone()
    };
    let (turn, hints) = (turn_id(), filmcraft_media::cancel::Context::current());
    std::thread::scope(|s| {
        let run = move || pool.install(|| hints.run(|| with_turn_id(turn, f)));
        std::thread::Builder::new().name("filmcraft-plugin-input".into()).spawn_scoped(s, run).ok()?.join().ok()
    })
}

#[derive(Default)]
struct Failures {
    count: u64,
    reason: String,
    /// The latest render failed.
    now: bool,
}

/// Renders that failed since the app started, by effect id.
fn failed() -> &'static Mutex<HashMap<String, Failures>> {
    static F: OnceLock<Mutex<HashMap<String, Failures>>> = OnceLock::new();
    F.get_or_init(Default::default)
}

/// How often plug-in effect `id` has failed to render since the app started, and the last reason.
pub fn failures(id: &str) -> Option<(u64, String)> {
    failed().lock().unwrap_or_else(PoisonError::into_inner).get(id).map(|f| (f.count, f.reason.clone()))
}

/// Why the latest render of plug-in effect `id` failed; `None` when it worked.
pub fn failing(id: &str) -> Option<String> {
    failed().lock().unwrap_or_else(PoisonError::into_inner).get(id).filter(|f| f.now).map(|f| f.reason.clone())
}

fn note_failure(e: &EffectInstance, reason: String) {
    let mut failed = failed().lock().unwrap_or_else(PoisonError::into_inner);
    let entry = failed.entry(e.effect.clone()).or_default();
    // a broken plug-in fails on every frame: log each reason once
    if entry.reason != reason {
        log::warn!("{}: {reason}", e.effect);
    }
    *entry = Failures { count: entry.count.saturating_add(1), reason, now: true };
}

/// Render `e` if it is a registered plug-in effect; `false` when it is not one.
pub(crate) fn apply(img: &mut Image, e: &EffectInstance, cx: &FxCtx) -> bool {
    if !e.effect.starts_with(PLUGIN_PREFIX) {
        return false;
    }
    let Some(plugin) = find(e) else { return false };
    let result = render(img, e, cx, plugin.as_ref());
    note(e, result);
    true
}

fn find(e: &EffectInstance) -> Option<Arc<dyn EffectPlugin>> {
    registry().read().unwrap_or_else(PoisonError::into_inner).get(e.effect.as_str()).cloned()
}

/// Remember whether a render of `e` worked, and pass its result on. One given up because nobody
/// wants it any more says nothing about the plug-in.
fn note<T>(e: &EffectInstance, result: Result<T, String>) -> Option<T> {
    match result {
        Err(_) if filmcraft_media::cancel::cancelled() => None,
        Err(reason) => {
            note_failure(e, reason);
            None
        }
        Ok(v) => {
            if let Some(f) = failed().lock().unwrap_or_else(PoisonError::into_inner).get_mut(&e.effect) {
                f.now = false;
            }
            Some(v)
        }
    }
}

fn render(img: &mut Image, e: &EffectInstance, cx: &FxCtx, plugin: &dyn EffectPlugin) -> Result<(), String> {
    let manifest = plugin.manifest();
    let scale = f64::from(cx.px_scale);
    if !(scale.is_finite() && scale > 0.0) {
        return Err("the layer has no usable size".into());
    }
    let key = instance_key(e, cx);

    let mut grid = Grid { pad: 0, scale, layer: [img.w as f64 / scale, img.h as f64 / scale] };
    let (mut flat, texts) = flatten(manifest, e, cx.t, grid);
    let params = PluginParams { manifest, flat: &flat, texts: &texts };
    grid.pad = plugin.padding_v2(&params, scale, grid.layer, &Host { e, cx, manifest, grid, key }).min(MAX_PADDING);
    if grid.pad > 0 {
        // points are measured in the padded buffer
        flat = flatten(manifest, e, cx.t, grid).0;
    }
    let params = PluginParams { manifest, flat: &flat, texts: &texts };
    let (width, height, mut pixels) = encode(img, grid.pad);
    let mut frame = PluginFrame { width, height, pixels: &mut pixels, scale, origin: [f64::from(grid.pad); 2], layer_size: grid.layer };
    plugin.render_v2(&mut frame, &params, cx.seconds, &Host { e, cx, manifest, grid, key })?;
    decode(img, grid.pad, width, &pixels);
    Ok(())
}

/// The same plug-in on the same clip keeps one native instance between frames.
fn instance_key(e: &EffectInstance, cx: &FxCtx) -> u64 {
    let mut h = DefaultHasher::new();
    (cx.env.map(|env| env.clip_key()), cx.clip_name, &e.effect).hash(&mut h);
    h.finish()
}

/// What pressing a plug-in's button did ([`press`]).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Pressed {
    /// The parameters the plug-in set, with their new values.
    pub changed: Vec<(String, ParamValue)>,
    /// What the plug-in tells the user.
    pub message: Option<String>,
}

/// Whether plug-in effect `id` wants to hear that the user changed its parameter `param` ([`press`]
/// with the parameter's id).
pub fn hears(id: &str, param: &str) -> bool {
    id.starts_with(PLUGIN_PREFIX)
        && registry().read().unwrap_or_else(PoisonError::into_inner).get(id).is_some_and(|p| p.manifest().notify.iter().any(|n| n == param))
}

/// Whether `id` is a plug-in effect that may read its layer at other times.
pub(crate) fn shows_other_frames(id: &str) -> bool {
    id.starts_with(PLUGIN_PREFIX) && registry().read().unwrap_or_else(PoisonError::into_inner).get(id).is_some_and(|p| p.manifest().other_frames)
}

/// Press `button` of the plug-in effect at `effect` on `clip`, with the effect as it is at timeline
/// `t` and the clip's picture there as its input: full-size for a button, which may measure it, and a
/// small one for a changed parameter ([`hears`]), as menus should answer fast and hardly ever look at
/// it. Changes nothing itself. May take long.
pub fn press(
    project: &Project,
    seq: ItemId,
    clip: ClipId,
    effect: usize,
    button: &str,
    t: Tick,
    sources: &dyn crate::SourceProvider,
) -> Result<Pressed, String> {
    let seq = project.sequence(seq).ok_or("the sequence is gone")?;
    let (_, item) = seq.find_item(clip).ok_or("the clip is gone")?;
    let e = item.effects.get(effect).ok_or("the effect is gone")?;
    let plugin = find(e).ok_or("the plug-in is not installed")?;
    let manifest = plugin.manifest();
    let small = !manifest.buttons.iter().any(|b| b.id == button);
    crate::with_effect_input(project, seq, item, effect, t, sources, small, |img, cx| {
        let scale = f64::from(cx.px_scale);
        let grid = Grid { pad: 0, scale, layer: [img.w as f64 / scale, img.h as f64 / scale] };
        let (flat, texts) = flatten(manifest, e, cx.t, grid);
        let (width, height, mut pixels) = encode(&img, 0);
        let mut frame = PluginFrame { width, height, pixels: &mut pixels, scale, origin: [0.0; 2], layer_size: grid.layer };
        let host = Host { e, cx, manifest, grid, key: instance_key(e, cx) };
        let done = plugin.press(button, &mut frame, &PluginParams { manifest, flat: &flat, texts: &texts }, cx.seconds, &host)?;
        Ok(Pressed { changed: changes(manifest, (&flat, &texts), (&done.flat, &done.texts), grid), message: done.message })
    })
    .ok_or("the clip has no picture here")?
}

/// A transition and where it is being rendered.
pub(crate) struct TransitionScene<'a> {
    pub project: &'a Project,
    pub seq: &'a Sequence,
    pub tr: &'a Transition,
    /// The outgoing and the incoming clip, where there is one.
    pub sides: [Option<&'a TrackItem>; 2],
    pub t: Tick,
    pub opts: crate::RenderOptions,
    pub sources: &'a dyn crate::SourceProvider,
    pub tc: &'a str,
}

/// A transition as the plug-in sees it: from its own first clip to its second, on a clock that is 0
/// where its progress is 0. Reversed, both the clock and the clips are swapped.
struct Bridge<'a> {
    scene: &'a TransitionScene<'a>,
    manifest: &'a PluginManifest,
    drive: &'a TransitionParams,
    grid: Grid,
    key: u64,
}

impl Bridge<'_> {
    /// The plug-in's time at timeline `t`, in seconds.
    fn clock(&self, t: Tick) -> f64 {
        let tr = self.scene.tr;
        if tr.reverse { (tr.end() - t).seconds() } else { (t - tr.start).seconds() }
    }

    /// The timeline time at the plug-in's `clock`, exactly on a frame when it is meant to be.
    fn timeline(&self, clock: f64) -> Tick {
        let (tr, rate) = (self.scene.tr, self.scene.seq.settings.frame_rate.sane());
        let d = Tick::from_seconds_f64(clock);
        let t = if tr.reverse { tr.end() - d } else { tr.start + d };
        let near = rate.snap_nearest(t);
        if (near - t).0.abs() < rate.frame_duration().0 / 1000 { near } else { t }
    }

    /// The plug-in's first (0) or second (1) clip.
    fn side(&self, i: usize) -> Option<&TrackItem> {
        self.scene.sides[if self.scene.tr.reverse { 1 - i } else { i }]
    }

    /// The frames the plug-in's clip `i` has. The renderer shows a clip through the whole transition,
    /// also past its own cut.
    fn range(&self, i: usize) -> (f64, f64) {
        let tr = self.scene.tr;
        let (first, end) = self.side(i).map_or((tr.start, tr.end()), |it| (it.start.min(tr.start), it.end().max(tr.end())));
        if tr.reverse {
            // counting backwards, the last frame comes first
            let frame = self.scene.seq.settings.frame_rate.sane().frame_duration();
            (self.clock(end - frame), self.clock(first - frame))
        } else {
            (self.clock(first), self.clock(end))
        }
    }

    /// Clip `i` at the plug-in's `clock`, as it is in the frame. `None` when it can't be rendered at
    /// another time.
    fn picture(&self, i: usize, clock: f64) -> Option<PluginImage> {
        let s = self.scene;
        let (w, h) = crate::output_size(s.seq, s.opts.scale);
        let img = match self.side(i) {
            None => Image::new(w, h),
            Some(it) if crate::is_adjustment(s.project, it) => return None,
            Some(it) => {
                let t = self.timeline(clock);
                let layer = elsewhere(|| crate::item_layer(s.project, s.seq, it, t, s.opts, s.sources, s.tc))?;
                layer.map_or_else(|| Image::new(w, h), |(img, op, _)| crate::with_opacity(img, op))
            }
        };
        let (width, height, pixels) = encode(&img, 0);
        Some(PluginImage { width, height, pixels, origin: [0.0; 2], scale: self.grid.scale })
    }

    /// Parameter values at the plug-in's `clock`, with the two only the host sets.
    fn values(&self, clock: f64) -> (Vec<f64>, Vec<String>) {
        let (mut flat, texts) = flatten(self.manifest, &self.scene.tr.effect, Tick::ZERO, self.grid);
        let mut at = 0;
        for p in &self.manifest.params {
            let value = if p.id == self.drive.to {
                Some(1.0)
            } else if p.id == self.drive.progress {
                Some((clock / self.scene.tr.duration.seconds()).clamp(0.0, 1.0))
            } else {
                None
            };
            if let (Some(v), Some(slot)) = (value, flat.get_mut(at)) {
                *slot = v;
            }
            at += p.kind.width();
        }
        (flat, texts)
    }
}

impl PluginHost for Bridge<'_> {
    fn input_at(&self, clock: f64) -> Option<PluginImage> {
        self.picture(0, clock)
    }
    fn layer_input(&self, param: &str, clock: f64) -> Option<PluginImage> {
        if param == self.drive.to { self.picture(1, clock) } else { None }
    }
    fn params_at(&self, clock: f64) -> Option<(Vec<f64>, Vec<String>)> {
        Some(self.values(clock))
    }
    fn frame_rate(&self) -> f64 {
        self.scene.seq.settings.frame_rate.as_f64()
    }
    fn time(&self) -> f64 {
        self.clock(self.scene.t)
    }
    fn instance_key(&self) -> u64 {
        self.key
    }
    fn frame_range(&self) -> Option<(f64, f64)> {
        Some(self.range(0))
    }
    fn transition(&self) -> Option<TransitionSpan> {
        Some(TransitionSpan { duration: self.scene.tr.duration.seconds(), to_range: self.range(1) })
    }
    fn cancelled(&self) -> bool {
        filmcraft_media::cancel::cancelled()
    }
}

/// Render a plug-in transition between the pictures `a` (outgoing) and `b` (incoming) at the scene's
/// time. `None` when its plug-in is not installed or fails: the clips then meet in a plain cut.
pub(crate) fn transition(scene: &TransitionScene, a: &Image, b: &Image) -> Option<Image> {
    let e = &scene.tr.effect;
    let plugin = find(e)?;
    let manifest = plugin.manifest();
    let drive = manifest.transition.as_ref()?;
    let scale = f64::from(scene.opts.scale);
    if !(scale.is_finite() && scale > 0.0 && scene.tr.duration.0 > 0) {
        return None;
    }
    let mut h = DefaultHasher::new();
    (scene.tr.id.0, scene.tr.from.map(|c| c.0), scene.tr.to.map(|c| c.0), &e.effect).hash(&mut h);
    let grid = Grid { pad: 0, scale, layer: [a.w as f64 / scale, a.h as f64 / scale] };
    let bridge = Bridge { scene, manifest, drive, grid, key: h.finish() };
    let clock = bridge.clock(scene.t);
    let (flat, texts) = bridge.values(clock);
    let (width, height, mut pixels) = encode(if scene.tr.reverse { b } else { a }, 0);
    let mut frame = PluginFrame { width, height, pixels: &mut pixels, scale, origin: [0.0; 2], layer_size: grid.layer };
    let result = plugin.render_v2(&mut frame, &PluginParams { manifest, flat: &flat, texts: &texts }, clock, &bridge);
    note(e, result)?;
    let mut out = Image::new(a.w, a.h);
    decode(&mut out, 0, width, &pixels);
    Some(out)
}

#[cfg(test)]
pub(crate) mod tests;
