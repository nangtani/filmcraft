//! [`OfxEffect`]: one OFX plug-in exposed as an FilmCraft [`EffectPlugin`].
//!
//! Plug-in instances are pooled per applied effect instance ([`PluginHost::instance_key`]), so a
//! plug-in that caches state between frames (temporal ones such as motion blur) never sees two
//! layers mixed up; concurrent renders of one key take different instances. Per render the effect:
//!
//! 1. decodes the flattened FilmCraft parameters into OFX values and applies them to the
//!    instance (sending `InstanceChanged` for the ones that changed),
//! 2. converts the frame to the OFX source image (the buffer minus the padding the host added
//!    for this effect, so the plug-in sees the layer's real region of definition),
//! 3. asks the plug-in for its region of definition and `IsIdentity`,
//! 4. runs `BeginSequenceRender` / `Render` / `EndSequenceRender` into a transparent output
//!    image covering the whole padded buffer, and
//! 5. converts the output back into the frame.
//!
//! [`padding`](EffectPlugin::padding) runs the same `GetRegionOfDefinition` against a layer of
//! the real size (a nominal one when it is not known) and reports how far the plug-in grows it,
//! so glows and borders are not clipped.

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use filmcraft_helper_host::plugin::{EffectPlugin, PluginFrame, PluginHost, PluginManifest, PluginParams, Pressed};

use crate::clips::{ClipImage, Comps};
use crate::ffi::*;
use crate::instance::*;
use crate::params::Bindings;
use crate::params::CoordCtx;
use crate::props::PVal;

/// The most idle instances kept per instance key.
const MAX_IDLE: usize = 8;
/// The most instance keys that keep idle instances (the least recently used are dropped).
const MAX_KEYS: usize = 64;
/// The largest buffer edge, in pixels, that padding is measured on (larger layers use the
/// nominal size).
const MAX_MEASURE_EDGE: f64 = 65536.0;
/// The most padding a plug-in may request per side; larger regions are treated as unbounded.
const MAX_PAD: i32 = 4096;

/// Idle plug-in instances, grouped by the applied effect instance that last used them.
#[derive(Default)]
struct Pool {
    /// Counts check-ins, for least-recently-used eviction.
    tick: u64,
    /// Instance key -> (tick of the last check-in, idle instances).
    idle: HashMap<u64, (u64, Vec<Instance>)>,
}

/// The geometry padding is measured on: a layer of `layer_size` at the origin with an unpadded
/// buffer, or the nominal layer when the size is unknown (or absurd).
fn measure_geometry(scale: f64, layer_size: [f64; 2]) -> Geometry {
    let [lw, lh] = layer_size;
    let (bw, bh) = (lw * scale, lh * scale);
    if lw.is_finite() && lh.is_finite() && bw >= 1.0 && bh >= 1.0 && bw <= MAX_MEASURE_EDGE && bh <= MAX_MEASURE_EDGE {
        Geometry { scale, layer: layer_size, origin: [0.0; 2], w: bw.round() as i32, h: bh.round() as i32, pad: 0 }
    } else {
        Geometry::nominal(scale)
    }
}

/// An OFX plug-in as an FilmCraft effect.
pub struct OfxEffect {
    pub(crate) manifest: PluginManifest,
    pub(crate) entry: Arc<PluginEntry>,
    pub(crate) cfg: Arc<EffectCfg>,
    /// The described effect; instances copy its parameters and clips.
    pub(crate) desc: Box<EffectObj>,
    pub(crate) bindings: Arc<Bindings>,
    pub(crate) source: String,
    pool: Mutex<Pool>,
    /// Instance key -> (hash of the measured inputs, padding).
    pad_cache: Mutex<HashMap<u64, (u64, i32)>>,
    /// The frame rate of the last render (padding queries have no host).
    fps_bits: AtomicU64,
}

/// The clip's frame rate, and its first and last frame when known.
#[derive(Clone, Copy)]
struct Timing {
    fps: f64,
    range: Option<(f64, f64)>,
}

impl OfxEffect {
    pub fn new(manifest: PluginManifest, entry: Arc<PluginEntry>, cfg: Arc<EffectCfg>, desc: Box<EffectObj>, bindings: Bindings, source: String) -> OfxEffect {
        OfxEffect {
            manifest,
            entry,
            cfg,
            desc,
            bindings: Arc::new(bindings),
            source,
            pool: Mutex::new(Pool::default()),
            pad_cache: Mutex::new(HashMap::new()),
            fps_bits: AtomicU64::new(30.0f64.to_bits()),
        }
    }

    fn fps(&self) -> f64 {
        f64::from_bits(self.fps_bits.load(Ordering::Relaxed))
    }

    /// An idle instance last used for `key`, or a new one.
    fn checkout(&self, key: u64) -> Result<Instance, String> {
        let pooled = {
            let mut pool = self.pool.lock().unwrap_or_else(PoisonError::into_inner);
            let popped = pool.idle.get_mut(&key).and_then(|(_, list)| list.pop());
            if pool.idle.get(&key).is_some_and(|(_, list)| list.is_empty()) {
                pool.idle.remove(&key);
            }
            popped
        };
        if let Some(i) = pooled {
            return Ok(i);
        }
        let mut inst = Instance::build(self.entry.clone(), self.cfg.clone(), &self.desc);
        inst.create()?;
        Ok(inst)
    }

    /// Return an instance to `key`'s idle list. Instances over the per-key or the key limit are
    /// dropped (DestroyInstance) after the pool lock is released.
    fn checkin(&self, key: u64, inst: Instance) {
        let mut evicted: Vec<Instance> = Vec::new();
        {
            let mut guard = self.pool.lock().unwrap_or_else(PoisonError::into_inner);
            let pool = &mut *guard;
            pool.tick = pool.tick.wrapping_add(1);
            let tick = pool.tick;
            let slot = pool.idle.entry(key).or_insert_with(|| (tick, Vec::new()));
            slot.0 = tick;
            if slot.1.len() < MAX_IDLE {
                slot.1.push(inst);
            } else {
                evicted.push(inst);
            }
            while pool.idle.len() > MAX_KEYS {
                let oldest = pool.idle.iter().filter(|(k, _)| **k != key).min_by_key(|(_, (t, _))| *t).map(|(k, _)| *k);
                let Some(oldest) = oldest else { break };
                if let Some((_, list)) = pool.idle.remove(&oldest) {
                    evicted.extend(list);
                }
            }
        }
        drop(evicted);
    }

    /// Serialise plug-ins that declare themselves render-thread-unsafe.
    fn serialise(&self) -> Option<std::sync::MutexGuard<'_, ()>> {
        (self.cfg.safety == Safety::Unsafe).then(|| self.entry.lock.lock().unwrap_or_else(PoisonError::into_inner))
    }

    fn input_comps(&self, prefs: &Prefs) -> Comps {
        self.cfg.clips.iter().find(|c| c.role == ClipRole::Input).map(|c| prefs.comps.get(&c.name).copied().unwrap_or(c.comps)).unwrap_or(Comps::Rgba)
    }

    /// What `host` says of the clip's time.
    fn timing(host: &dyn PluginHost) -> Timing {
        let fps = Some(host.frame_rate()).filter(|f| f.is_finite() && *f > 0.0).unwrap_or(30.0).clamp(1.0, 1000.0);
        Timing { fps, range: host.frame_range().and_then(|(first, end)| span_frames(first, end, fps)) }
    }

    /// The padding the plug-in's region of definition needs around a layer of `layer_size`
    /// (layer pixels; 0 when unknown) for the applied effect instance `key`.
    #[allow(clippy::too_many_arguments)]
    fn compute_pad(&self, params: &PluginParams, time: f64, timing: Timing, scale: f64, layer_size: [f64; 2], origin: [f64; 2], key: u64) -> i32 {
        // a transition fills the frame and has nothing around it
        if self.manifest.transition.is_some() {
            return 0;
        }
        let scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
        let mut h = DefaultHasher::new();
        params.flat.iter().for_each(|v| v.to_bits().hash(&mut h));
        params.texts.hash(&mut h);
        time.to_bits().hash(&mut h);
        scale.to_bits().hash(&mut h);
        timing.fps.to_bits().hash(&mut h);
        timing.range.map(|(a, b)| [a.to_bits(), b.to_bits()]).hash(&mut h);
        layer_size.iter().chain(&origin).for_each(|v| v.to_bits().hash(&mut h));
        let hash = h.finish();
        let cached = self.pad_cache.lock().unwrap_or_else(PoisonError::into_inner).get(&key).copied();
        if let Some((k, p)) = cached
            && k == hash
        {
            return p;
        }
        let pad = self.measure_pad(params, time, timing, scale, layer_size, origin, key).unwrap_or(0);
        let mut cache = self.pad_cache.lock().unwrap_or_else(PoisonError::into_inner);
        if cache.len() >= MAX_KEYS && !cache.contains_key(&key) {
            cache.clear();
        }
        cache.insert(key, (hash, pad));
        pad
    }

    #[allow(clippy::too_many_arguments)]
    fn measure_pad(&self, params: &PluginParams, time: f64, timing: Timing, scale: f64, layer_size: [f64; 2], origin: [f64; 2], key: u64) -> Option<i32> {
        let _serial = self.serialise();
        let inst = self.checkout(key).ok()?;
        let geom = measure_geometry(scale, layer_size);
        let values = self.bindings.decode(params.flat, params.texts, &CoordCtx { origin, ..geom.coord() });
        inst.apply_values(&values);
        let fps = timing.fps;
        let ctx = Arc::new(RenderCtx::new(
            self.cfg.clone(),
            geom,
            fps,
            time,
            None,
            self.bindings.clone(),
            self.bindings.layer_ids(params.flat),
            inst.prefs.depth,
            inst.prefs.comps.clone(),
            None,
        ));
        ctx.set_frame_range(timing.range);
        inst.begin(&ctx);
        let default = ctx.input_rod();
        let rod = inst.region_of_definition(time * fps, scale, default);
        inst.end();
        self.checkin(key, inst);
        let rod = geom.from_canon(rod?);
        let b = geom.bounds();
        let grow = (b.x1 - rod.x1).max(rod.x2 - b.x2).max(b.y1 - rod.y1).max(rod.y2 - b.y2).max(0);
        Some(if grow > MAX_PAD { 0 } else { grow })
    }

    fn render_impl(&self, frame: &mut PluginFrame, params: &PluginParams, time: f64, host: Option<&dyn PluginHost>) -> Result<(), String> {
        let timing = host.map_or(Timing { fps: 30.0, range: None }, Self::timing);
        let fps = timing.fps;
        self.fps_bits.store(fps.to_bits(), Ordering::Relaxed);
        let (w, h) = (frame.width as i32, frame.height as i32);
        if w <= 0 || h <= 0 || frame.pixels.len() != (w as usize) * (h as usize) {
            return Err("the frame buffer does not match its size".into());
        }
        let scale = if frame.scale.is_finite() && frame.scale > 0.0 { frame.scale } else { 1.0 };
        let layer = if frame.layer_size[0] > 0.0 && frame.layer_size[1] > 0.0 { frame.layer_size } else { [w as f64 / scale, h as f64 / scale] };
        let key = host.map_or(0, |h| h.instance_key());
        let pad = if host.is_some() { self.compute_pad(params, time, timing, scale, frame.layer_size, frame.origin, key) } else { 0 };
        let mut geom = Geometry { scale, layer, origin: frame.origin, w, h, pad: 0 };
        // the host may have given less room than the plug-in asked for
        geom.pad = pad.min(geom.room());

        let _serial = self.serialise();
        let mut inst = self.checkout(key)?;
        let result = self.run(&mut inst, frame, params, time, fps, geom, host);
        inst.end();
        let msg = inst.obj.message();
        self.checkin(key, inst);
        result.map_err(|e| if msg.is_empty() { e } else { format!("{e}: {msg}") })
    }

    /// Tell the plug-in of the parameters that `changed` since it last saw them. What it sets in
    /// answer is not kept: the project's `values` count.
    fn settle(&self, inst: &mut Instance, changed: &[String], values: &HashMap<String, Vec<PVal>>, t: f64) {
        if inst.rendered && !changed.is_empty() {
            for name in changed {
                inst.instance_changed(name, t);
            }
            inst.apply_values(values);
        }
    }

    /// Press the push button `button`, or tell of the changed parameter `button`, with `frame` as the
    /// effect's input.
    fn press_impl(&self, button: &str, frame: &mut PluginFrame, params: &PluginParams, time: f64, host: &dyn PluginHost) -> Result<Pressed, String> {
        let is_button = self.manifest.buttons.iter().any(|b| b.id == button);
        if !is_button && !self.manifest.notify.iter().any(|id| id == button) {
            return Err(format!("the plug-in has no button `{button}`"));
        }
        let fps = Self::timing(host).fps;
        let (w, h) = (frame.width as i32, frame.height as i32);
        if w <= 0 || h <= 0 || frame.pixels.len() != (w as usize) * (h as usize) {
            return Err("the frame buffer does not match its size".into());
        }
        let scale = if frame.scale.is_finite() && frame.scale > 0.0 { frame.scale } else { 1.0 };
        let geom = Geometry { scale, layer: frame.layer_size, origin: frame.origin, w, h, pad: 0 };

        let _serial = self.serialise();
        let key = host.instance_key();
        let mut inst = self.checkout(key)?;
        let values = self.bindings.decode(params.flat, params.texts, &geom.coord());
        let mut changed = inst.apply_values(&values);
        // the plug-in hears of this one below
        changed.retain(|name| name != button);
        let (rect, depth) = (geom.src_rect(), inst.prefs.depth);
        let has_input = self.cfg.clips.iter().any(|c| c.role == ClipRole::Input);
        let src_now = has_input.then(|| {
            Arc::new(ClipImage::from_rows(frame.pixels, w as usize, (0, 0, w as usize, h as usize), rect, rect, depth, self.input_comps(&inst.prefs)))
        });
        let ctx = Arc::new(RenderCtx::new(
            self.cfg.clone(),
            geom,
            fps,
            time,
            Some(HostPtr::new(host)),
            self.bindings.clone(),
            self.bindings.layer_ids(params.flat),
            depth,
            inst.prefs.comps.clone(),
            src_now,
        ));
        inst.begin(&ctx);
        self.settle(&mut inst, &changed, &values, time * fps);
        let result = inst.press(button, time * fps, scale, is_button);
        // the next render sees no change any more
        if !self.cfg.slave_params.is_empty() {
            inst.refresh_prefs();
        }
        inst.end();
        self.checkin(key, inst);

        let (edited, message) = result?;
        let (mut flat, mut texts) = (params.flat.to_vec(), params.texts.to_vec());
        for (name, values) in &edited {
            self.bindings.encode(name, values, &mut flat, &mut texts, &geom.coord());
        }
        Ok(Pressed { flat, texts, message: Some(message).filter(|m| !m.trim().is_empty()) })
    }

    #[allow(clippy::too_many_arguments)]
    fn run(
        &self,
        inst: &mut Instance,
        frame: &mut PluginFrame,
        params: &PluginParams,
        time: f64,
        fps: f64,
        geom: Geometry,
        host: Option<&dyn PluginHost>,
    ) -> Result<(), String> {
        let (w, h, pad) = (geom.w as usize, geom.h as usize, geom.pad as usize);
        let t = time * fps;
        let values = self.bindings.decode(params.flat, params.texts, &geom.coord());
        let changed = inst.apply_values(&values);

        // The plug-in's own layer at the current time: the buffer minus our padding.
        let src_rect = geom.src_rect();
        let in_comps = self.input_comps(&inst.prefs);
        let depth = inst.prefs.depth;
        let has_input = self.cfg.clips.iter().any(|c| c.role == ClipRole::Input);
        let src_now = has_input.then(|| {
            Arc::new(ClipImage::from_rows(frame.pixels, w, (pad, pad, w.saturating_sub(pad), h.saturating_sub(pad)), src_rect, src_rect, depth, in_comps))
        });
        let ctx = Arc::new(RenderCtx::new(
            self.cfg.clone(),
            geom,
            fps,
            time,
            host.map(HostPtr::new),
            self.bindings.clone(),
            self.bindings.layer_ids(params.flat),
            depth,
            inst.prefs.comps.clone(),
            src_now,
        ));
        inst.begin(&ctx);

        self.settle(inst, &changed, &values, t);
        if inst.rendered && changed.iter().any(|n| self.cfg.slave_params.contains(n)) {
            inst.refresh_prefs();
        }

        // Region of definition: where the output has pixels.
        let default_rod = ctx.input_rod();
        let rod = inst.region_of_definition(t, geom.scale, default_rod).unwrap_or(default_rod);
        *ctx.rod.lock().unwrap_or_else(PoisonError::into_inner) = rod;
        let bounds = geom.bounds();
        let rod_px = geom.from_canon(rod);
        let window = intersect(rod_px, bounds);
        if is_empty(window) {
            frame.pixels.fill([0.0; 4]);
            inst.rendered = true;
            return Ok(());
        }
        // Informational: every region is served from the full buffer.
        let _ = inst.regions_of_interest(t, geom.scale, geom.to_canon(window));

        // Identity: the plug-in may ask for a clip to be passed through.
        if let Some((clip, at)) = inst.is_identity(t, window, geom.scale)
            && let Some(cfg) = self.cfg.clip(&clip)
        {
            let same = (at - t).abs() < 1e-6;
            match (&cfg.role, same) {
                (ClipRole::Input, true) => {
                    inst.rendered = true;
                    return Ok(());
                }
                (ClipRole::Input | ClipRole::Layer(_), _) => {
                    if let Some(img) = ctx.image(&clip, at)
                        && img.bounds == bounds
                    {
                        img.write_rows(frame.pixels, false);
                        inst.rendered = true;
                        return Ok(());
                    }
                }
                _ => {}
            }
        }

        let out_comps = self
            .cfg
            .clips
            .iter()
            .find(|c| c.role == ClipRole::Output)
            .map(|c| inst.prefs.comps.get(&c.name).copied().unwrap_or(c.comps))
            .unwrap_or(Comps::Rgba);
        let out = Arc::new(ClipImage::blank(bounds, rod_px, depth, out_comps));
        *ctx.output.lock().unwrap_or_else(PoisonError::into_inner) = Some(out.clone());

        inst.begin_sequence(t, geom.scale);
        let status = inst.render(t, window, geom.scale);
        inst.end_sequence(t, geom.scale);
        inst.rendered = true;
        match status {
            K_STAT_OK | K_STAT_REPLY_DEFAULT => {}
            K_STAT_UNLICENSED => return Err("the plug-in reports it is unlicensed".into()),
            s => return Err(format!("the plug-in's render failed (OFX status {s})")),
        }
        out.write_rows(frame.pixels, inst.prefs.out_unpremult);
        Ok(())
    }
}

impl EffectPlugin for OfxEffect {
    fn manifest(&self) -> &PluginManifest {
        &self.manifest
    }

    fn render(&self, frame: &mut PluginFrame, params: &PluginParams, time: f64) -> Result<(), String> {
        self.render_impl(frame, params, time, None)
    }

    fn source(&self) -> String {
        self.source.clone()
    }

    fn padding(&self, params: &PluginParams, time: f64, scale: f64, layer_size: [f64; 2], instance_key: u64) -> u32 {
        // a host that doesn't say: at the rate of the last render
        let timing = Timing { fps: self.fps(), range: None };
        self.compute_pad(params, time, timing, scale, layer_size, [0.0; 2], instance_key).max(0) as u32
    }

    fn padding_v2(&self, params: &PluginParams, scale: f64, layer_size: [f64; 2], host: &dyn PluginHost) -> u32 {
        self.compute_pad(params, host.time(), Self::timing(host), scale, layer_size, [0.0; 2], host.instance_key()).max(0) as u32
    }

    fn render_v2(&self, frame: &mut PluginFrame, params: &PluginParams, time: f64, host: &dyn PluginHost) -> Result<(), String> {
        self.render_impl(frame, params, time, Some(host))
    }

    fn press(&self, id: &str, frame: &mut PluginFrame, params: &PluginParams, time: f64, host: &dyn PluginHost) -> Result<Pressed, String> {
        self.press_impl(id, frame, params, time, host)
    }
}
