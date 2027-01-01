//! What a helper offers and how it is rendered: plug-in API 2.
//!
//! An effect is anything implementing [`EffectPlugin`]: a [`PluginManifest`] (stable id, display
//! name, category, typed parameters) and a render that processes a [`PluginFrame`] in place. The
//! app side sees each remote effect as one ([`crate::client::HelperEffect`]); the helper side
//! implements it for the effects it hosts. [`register_plugin`] keeps this process's list.
//!
//! The contract:
//! * pixels are premultiplied RGBA `f32`, row-major, row 0 on top, in the layer's buffer, which
//!   may be scaled (preview resolution) and padded;
//! * parameters are flattened to `f64`s in declaration order: slider / angle / checkbox (0 or 1)
//!   / popup (0-based index) take one value, point two (**frame pixels**), colour four (RGBA
//!   0–1), point3 three (x, y mapped like a point, z as is), layer one (its id, -1 for none);
//!   text / hidden strings and curves take no slot and are read with [`PluginParams::text`];
//! * `time` is layer time in seconds; `scale` is the buffer's pixels per layer pixel;
//! * rendering must be deterministic and may run on several threads at once.
//!
//! Adapted from EffectCraft's `effectcraft_effects::plugin` (MIT OR Apache-2.0). The manifest's
//! JSON form is part of the helper protocol, so it must stay the same in both apps.

use std::sync::{Arc, PoisonError, RwLock};

use serde::{Deserialize, Serialize};

/// The plug-in API version this build implements (manifests with API 1 or 2 are accepted).
pub const PLUGIN_API_VERSION: u32 = 2;

/// The most effects one process can register (large suites register a few hundred each).
pub const MAX_PLUGINS: usize = 4096;

/// A part of the layer's width or height.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Share {
    Width(f64),
    Height(f64),
}

impl Share {
    /// In pixels, for a layer of `size`.
    pub fn of(self, size: [f64; 2]) -> f64 {
        match self {
            Share::Width(part) => part * size[0],
            Share::Height(part) => part * size[1],
        }
    }
}

/// A plug-in parameter's kind, default and range.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum PluginParamKind {
    Slider {
        default: f64,
        #[serde(default)]
        min: f64,
        #[serde(default = "hundred")]
        max: f64,
        /// Slider range (defaults to min..max).
        #[serde(default, rename = "sliderMin")]
        slider_min: Option<f64>,
        #[serde(default, rename = "sliderMax")]
        slider_max: Option<f64>,
        #[serde(default = "two")]
        decimals: u8,
        /// Whole numbers (API 2; integer parameters): shown with 0 decimals.
        #[serde(default)]
        integer: bool,
        /// The default as a part of the layer's size, for a length or place in layer pixels. It counts instead of
        /// `default`, which is there for hosts that don't know it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        share: Option<Share>,
    },
    Angle {
        #[serde(default)]
        default: f64,
    },
    Checkbox {
        #[serde(default)]
        default: bool,
    },
    Popup {
        options: Vec<String>,
        /// 0-based index.
        #[serde(default)]
        default: u32,
    },
    /// Default as fractions of the layer size (`[0.5, 0.5]` = centre).
    Point {
        #[serde(default = "centre")]
        default: [f64; 2],
    },
    /// RGBA, 0–1.
    Color {
        #[serde(default = "white")]
        default: [f64; 4],
    },
    /// API 2: a 3D point (x, y in frame pixels like [`PluginParamKind::Point`], z as is). The
    /// default is in layer pixels (not fractions).
    Point3 {
        #[serde(default)]
        default: [f64; 3],
    },
    /// API 2: another layer of the composition (flattens to its id, -1 for none).
    Layer,
    /// API 2: a string, shown as a text field; read with [`PluginParams::text`].
    Text {
        #[serde(default)]
        default: String,
        /// The text is the path of a file, so the app can offer the project's files for it.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        file: bool,
    },
    /// API 2: a string that is not shown (opaque plug-in data); read with [`PluginParams::text`].
    Hidden {
        #[serde(default)]
        default: String,
    },
    /// API 2: a curve through control points `[x, y]`, rising in x, in the plug-in's own units. Its
    /// value is a string ([`curve_text`]), read with [`PluginParams::text`].
    Curve {
        default: Vec<[f64; 2]>,
        /// The first and last x.
        range: [f64; 2],
        /// The y at the bottom and at the top of its graph.
        values: [f64; 2],
        /// Set when x is a hue, which goes round: the curve goes on from the end of the range at its
        /// start. The x of red; yellow is a sixth of the range further.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        red: Option<f64>,
    },
}

/// The value of a [`PluginParamKind::Curve`] with these control points: `[[x,y],...]`.
pub fn curve_text(points: &[[f64; 2]]) -> String {
    serde_json::to_string(points).unwrap_or_default()
}

/// The control points in the value of a [`PluginParamKind::Curve`], in order of x; `None` when it isn't one.
pub fn curve_points(text: &str) -> Option<Vec<[f64; 2]>> {
    let mut points: Vec<[f64; 2]> = serde_json::from_str(text).ok()?;
    points.sort_by(|a, b| a[0].total_cmp(&b[0]));
    Some(points)
}

fn hundred() -> f64 {
    100.0
}
fn two() -> u8 {
    2
}
fn centre() -> [f64; 2] {
    [0.5, 0.5]
}
fn white() -> [f64; 4] {
    [1.0; 4]
}

impl PluginParamKind {
    /// How many `f64`s the parameter flattens to.
    pub fn width(&self) -> usize {
        match self {
            PluginParamKind::Point { .. } => 2,
            PluginParamKind::Point3 { .. } => 3,
            PluginParamKind::Color { .. } => 4,
            PluginParamKind::Text { .. } | PluginParamKind::Hidden { .. } | PluginParamKind::Curve { .. } => 0,
            _ => 1,
        }
    }
    /// Whether the parameter holds a string (it flattens to no `f64`s but one entry of
    /// [`PluginParams::texts`]).
    pub fn is_text(&self) -> bool {
        matches!(self, PluginParamKind::Text { .. } | PluginParamKind::Hidden { .. } | PluginParamKind::Curve { .. })
    }
    /// Whether the kind needs plug-in API 2 (WebAssembly plug-ins can't carry it).
    pub fn needs_v2(&self) -> bool {
        self.is_text() || matches!(self, PluginParamKind::Point3 { .. } | PluginParamKind::Layer)
    }
}

/// One parameter of a plug-in effect.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PluginParam {
    /// Stable id (the property's match name; letters, digits, `_`).
    pub id: String,
    pub name: String,
    /// API 2: the group / page path the parameter belongs to (`Advanced/Edges`). Hosts may
    /// ignore it.
    #[serde(default)]
    pub group: String,
    #[serde(flatten)]
    pub kind: PluginParamKind,
}

/// The parameters through which the app drives a transition; the user doesn't set them.
///
/// The frame a transition renders into holds the outgoing picture, and
/// [`PluginHost::input_at`] is the outgoing clip at another time.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TransitionParams {
    /// The Layer parameter that is the incoming clip.
    pub to: String,
    /// The slider that runs from 0 (all outgoing) to 1 (all incoming).
    pub progress: String,
    /// How many frames a new one lasts when the effect asks for a length of its own; `None` leaves
    /// it to the app.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frames: Option<u32>,
}

/// The time one render of a transition lies in, in **layer time** seconds: 0 is where its progress
/// is 0. [`PluginHost::frame_range`] is the outgoing clip's range.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct TransitionSpan {
    /// When the progress reaches 1.
    pub duration: f64,
    /// The incoming clip's range as (first, end), like [`PluginHost::frame_range`].
    pub to_range: (f64, f64),
}

/// A button of a plug-in: it has no value, and pressing it ([`EffectPlugin::press`]) may change the
/// values of the parameters (an analysis, say).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PluginButton {
    pub id: String,
    pub name: String,
    /// As [`PluginParam::group`].
    #[serde(default)]
    pub group: String,
    /// How many of the manifest's parameters come before it.
    #[serde(default)]
    pub at: usize,
}

/// What pressing a button, or telling of a changed parameter, did.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Pressed {
    /// All parameter values afterwards, flattened like [`PluginParams::flat`]. Those the plug-in did
    /// not set are exactly the ones it was given.
    pub flat: Vec<f64>,
    pub texts: Vec<String>,
    /// What the plug-in tells the user.
    pub message: Option<String>,
}

/// What a plug-in declares about itself.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PluginManifest {
    /// The plug-in API version it was written for (1, or 2 up to [`PLUGIN_API_VERSION`]).
    pub api: u32,
    /// Stable, reverse-domain effect id (`org.example.posterize`); `ec.` is reserved.
    pub id: String,
    pub name: String,
    /// The category the effect is listed under.
    pub category: String,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub author: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub params: Vec<PluginParam>,
    /// Set when the effect is a transition between two clips.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transition: Option<TransitionParams>,
    /// Its buttons. Not among `params`, so that an app that doesn't know them ignores them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub buttons: Vec<PluginButton>,
    /// The parameters whose change by the user the plug-in wants to hear about
    /// ([`EffectPlugin::press`] with the parameter's id): it may set others then, as a preset menu does.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notify: Vec<String>,
    /// Whether it may ask for its layer at other times ([`PluginHost::input_at`]), so its picture also
    /// depends on other frames.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub other_frames: bool,
}

impl PluginManifest {
    /// Check the manifest against this API version.
    pub fn validate(&self) -> Result<(), String> {
        // API 2 effects from large third-party suites can declare far more parameters.
        let max_params: usize = if self.api >= 2 { 4096 } else { 256 };
        // Opaque plug-in data can be large (some effects keep look-up tables of a few MB).
        const MAX_TEXT: usize = 64 << 20;
        if !(1..=PLUGIN_API_VERSION).contains(&self.api) {
            return Err(format!("plug-in `{}` targets plug-in API {} but this build implements API 1 to {PLUGIN_API_VERSION}", self.id, self.api));
        }
        let ok_id = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
        if !ok_id(&self.id) || self.id.starts_with("ec.") {
            return Err(format!("bad plug-in id `{}` (reverse-domain, letters, digits, `.`, `_`, `-`; `ec.` is reserved)", self.id));
        }
        if self.name.trim().is_empty() || self.category.trim().is_empty() {
            return Err(format!("plug-in `{}` needs a name and a category", self.id));
        }
        if self.params.len() > max_params {
            return Err(format!("plug-in `{}` has {} parameters (at most {max_params})", self.id, self.params.len()));
        }
        let mut seen = std::collections::HashSet::new();
        for p in &self.params {
            if p.id.is_empty() || !p.id.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') || !seen.insert(p.id.as_str()) {
                return Err(format!("plug-in `{}`: bad or duplicate parameter id `{}`", self.id, p.id));
            }
            if let PluginParamKind::Popup { options, default } = &p.kind
                && (options.is_empty() || *default as usize >= options.len())
            {
                return Err(format!("plug-in `{}`: popup `{}` needs options and a default index in range", self.id, p.id));
            }
            if let PluginParamKind::Point3 { default } = &p.kind
                && default.iter().any(|v| !v.is_finite())
            {
                return Err(format!("plug-in `{}`: point3 `{}` needs a finite default", self.id, p.id));
            }
            if let PluginParamKind::Text { default, .. } | PluginParamKind::Hidden { default } = &p.kind
                && default.len() > MAX_TEXT
            {
                return Err(format!("plug-in `{}`: the default of `{}` is longer than {MAX_TEXT} bytes", self.id, p.id));
            }
            if let PluginParamKind::Curve { default, range, values, red } = &p.kind
                && (!default.iter().chain([range, values]).flatten().chain(red).all(|v| v.is_finite()) || range[0] >= range[1] || values[0] >= values[1])
            {
                return Err(format!("plug-in `{}`: curve `{}` needs finite points, a range and values from low to high", self.id, p.id));
            }
            if let PluginParamKind::Slider { default, min, max, slider_min, slider_max, .. } = &p.kind {
                let (lo, hi) = (slider_min.unwrap_or(*min), slider_max.unwrap_or(*max));
                if [*default, *min, *max, lo, hi].iter().any(|v| !v.is_finite()) || min > max || lo > hi || default < min || default > max {
                    return Err(format!("plug-in `{}`: slider `{}` needs min ≤ default ≤ max (and sliderMin ≤ sliderMax)", self.id, p.id));
                }
            }
        }
        if self.buttons.len() > max_params || self.buttons.iter().any(|b| b.id.is_empty() || !seen.insert(b.id.as_str())) {
            return Err(format!("plug-in `{}`: too many buttons, or one with a bad or duplicate id", self.id));
        }
        if let Some(t) = &self.transition {
            let kind = |id: &str| self.params.iter().find(|p| p.id == id).map(|p| &p.kind);
            if !matches!((kind(&t.to), kind(&t.progress)), (Some(PluginParamKind::Layer), Some(PluginParamKind::Slider { .. }))) {
                return Err(format!("plug-in `{}`: a transition needs a layer for the incoming clip and a slider for its progress", self.id));
            }
        }
        Ok(())
    }

    /// Total flattened parameter count.
    pub fn flat_len(&self) -> usize {
        self.params.iter().map(|p| p.kind.width()).sum()
    }
}

/// The pixels a plug-in renders, in place.
pub struct PluginFrame<'a> {
    pub width: u32,
    pub height: u32,
    /// Premultiplied RGBA, row-major (row 0 = top), `width * height` pixels.
    pub pixels: &'a mut [[f32; 4]],
    /// Buffer pixels per layer pixel (preview resolution).
    pub scale: f64,
    /// API 2: buffer-pixel position of layer pixel (0, 0) (padding shifts it).
    pub origin: [f64; 2],
    /// API 2: the layer's bounds in layer pixels.
    pub layer_size: [f64; 2],
}

/// An image the host hands an API 2 plug-in (the input at another time, or another layer).
/// Same layout as [`PluginFrame`]: premultiplied RGBA, row 0 = top, `origin` = buffer pixels of
/// layer pixel (0, 0) in this image.
#[derive(Clone, Debug, Default)]
pub struct PluginImage {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<[f32; 4]>,
    pub origin: [f64; 2],
    pub scale: f64,
}

impl PluginImage {
    /// This image resampled onto a `width × height` buffer grid at `origin`/`scale` (the current
    /// frame's); the pixels unchanged when the grids already match.
    pub fn on_grid(&self, width: u32, height: u32, origin: [f64; 2], scale: f64) -> Vec<[f32; 4]> {
        if self.width == width && self.height == height && self.origin == origin && self.scale == scale {
            return self.pixels.clone();
        }
        let k = self.scale / scale.max(1e-9);
        let mut out = Vec::with_capacity((width as usize).saturating_mul(height as usize));
        for y in 0..height {
            for x in 0..width {
                let lx = (f64::from(x) + 0.5 - origin[0]) * k + self.origin[0];
                let ly = (f64::from(y) + 0.5 - origin[1]) * k + self.origin[1];
                out.push(self.sample_bilinear(lx, ly));
            }
        }
        out
    }

    /// The pixel at `(x, y)`, transparent outside the image.
    fn at(&self, x: i64, y: i64) -> [f32; 4] {
        let (Ok(x), Ok(y)) = (u32::try_from(x), u32::try_from(y)) else { return [0.0; 4] };
        if x >= self.width || y >= self.height {
            return [0.0; 4];
        }
        let i = u64::from(y) * u64::from(self.width) + u64::from(x);
        usize::try_from(i).ok().and_then(|i| self.pixels.get(i)).copied().unwrap_or([0.0; 4])
    }

    /// Bilinear sample at a position in pixels (pixel centres at .5).
    fn sample_bilinear(&self, x: f64, y: f64) -> [f32; 4] {
        let (fx, fy) = (x - 0.5, y - 0.5);
        let (x0, y0) = (fx.floor(), fy.floor());
        let (tx, ty) = ((fx - x0) as f32, (fy - y0) as f32);
        let (xi, yi) = (x0 as i64, y0 as i64);
        let (x1, y1) = (xi.saturating_add(1), yi.saturating_add(1));
        let (a, b, c, d) = (self.at(xi, yi), self.at(x1, yi), self.at(xi, y1), self.at(x1, y1));
        std::array::from_fn(|i| {
            let top = a[i] + (b[i] - a[i]) * tx;
            let bottom = c[i] + (d[i] - c[i]) * tx;
            top + (bottom - top) * ty
        })
    }
}

/// Services available during an API 2 render ([`EffectPlugin::render_v2`]).
pub trait PluginHost {
    /// This effect's input (its layer with masks and the effects above this one) at another
    /// **layer time** in seconds, in its own extent (see [`PluginImage::origin`]; it is not
    /// padded). `None` when unavailable (adjustment layers, no host).
    fn input_at(&self, layer_time: f64) -> Option<PluginImage>;
    /// The layer chosen in Layer parameter `param_id` at **layer time** `layer_time` (converted
    /// to composition time), effects and masks applied, resampled into this layer's buffer
    /// (same size, origin and scale as the frame, centred when the layers differ in size).
    /// `None` when unset or unavailable.
    fn layer_input(&self, param_id: &str, layer_time: f64) -> Option<PluginImage>;
    /// All flattened parameter values (and texts) at another layer time.
    fn params_at(&self, layer_time: f64) -> Option<(Vec<f64>, Vec<String>)>;
    /// Stored keyframe times of a declared parameter, in ascending layer-time seconds.
    fn param_key_times(&self, _id: &str) -> Vec<f64> {
        Vec::new()
    }
    /// Composition frame rate (30 when unknown).
    fn frame_rate(&self) -> f64;
    /// Layer time of the current render, seconds.
    fn time(&self) -> f64;
    /// A stable id of the applied effect instance: the same on every frame of one effect on one
    /// layer, different for every layer and every application of the effect. Plug-ins that keep
    /// state between frames pool their native instances by it. 0 when unknown.
    fn instance_key(&self) -> u64 {
        0
    }
    /// The layer's source time range in **layer time** seconds as (first, end): the first source
    /// frame starts at `first` and the source ends at `end`.
    /// `None` when the source has no duration or the host does not know it (retimers then
    /// assume an unbounded range).
    fn frame_range(&self) -> Option<(f64, f64)> {
        None
    }
    /// Where the transition being rendered lies; `None` for any other effect.
    fn transition(&self) -> Option<TransitionSpan> {
        None
    }
    /// Nobody wants this render any more (a monitor has moved on to another frame), so one that is
    /// still waiting for its turn can give up. Never true of an export.
    fn cancelled(&self) -> bool {
        false
    }
}

/// Parameter values for one render, flattened (see the module docs) with typed accessors.
pub struct PluginParams<'a> {
    pub manifest: &'a PluginManifest,
    pub flat: &'a [f64],
    /// One string per text / hidden parameter, in declaration order.
    pub texts: &'a [String],
}

impl PluginParams<'_> {
    fn slot(&self, id: &str) -> Option<&[f64]> {
        let mut at = 0;
        for p in &self.manifest.params {
            let w = p.kind.width();
            if p.id == id {
                return self.flat.get(at..at + w);
            }
            at += w;
        }
        None
    }
    /// Slider / angle / popup index / checkbox (0 or 1).
    pub fn f(&self, id: &str) -> f64 {
        self.slot(id).and_then(|s| s.first().copied()).unwrap_or(0.0)
    }
    pub fn b(&self, id: &str) -> bool {
        self.f(id) != 0.0
    }
    /// Point in frame pixels.
    pub fn point(&self, id: &str) -> [f64; 2] {
        self.slot(id).and_then(|s| Some([*s.first()?, *s.get(1)?])).unwrap_or([0.0; 2])
    }
    /// 3D point: x, y in frame pixels, z as is.
    pub fn point3(&self, id: &str) -> [f64; 3] {
        self.slot(id).and_then(|s| Some([*s.first()?, *s.get(1)?, *s.get(2)?])).unwrap_or([0.0; 3])
    }
    pub fn color(&self, id: &str) -> [f64; 4] {
        self.slot(id).and_then(|s| Some([*s.first()?, *s.get(1)?, *s.get(2)?, *s.get(3)?])).unwrap_or([1.0; 4])
    }
    /// The layer chosen in a layer parameter.
    pub fn layer(&self, id: &str) -> Option<u64> {
        self.slot(id).and_then(|s| s.first().copied()).filter(|v| *v >= 0.0).map(|v| v as u64)
    }
    /// A text / hidden parameter's string (empty for other ids).
    pub fn text(&self, id: &str) -> &str {
        let mut at = 0;
        for p in &self.manifest.params {
            if p.kind.is_text() {
                if p.id == id {
                    return self.texts.get(at).map(String::as_str).unwrap_or("");
                }
                at += 1;
            }
        }
        ""
    }
}

/// An effect plug-in.
pub trait EffectPlugin: Send + Sync {
    fn manifest(&self) -> &PluginManifest;
    /// Process `frame` in place. `time` is layer time in seconds. An error leaves the frame as
    /// it was (the error is logged once).
    fn render(&self, frame: &mut PluginFrame, params: &PluginParams, time: f64) -> Result<(), String>;
    /// Where the plug-in came from (a file path, `built-in`…), for listings.
    fn source(&self) -> String {
        "built-in".into()
    }
    /// API 2: [`EffectPlugin::padding`] with host services, for a region that depends on the clip's length or
    /// frame rate. The host has no pictures to give here. The default calls `padding`.
    fn padding_v2(&self, params: &PluginParams, scale: f64, layer_size: [f64; 2], host: &dyn PluginHost) -> u32 {
        self.padding(params, host.time(), scale, layer_size, host.instance_key())
    }
    /// API 2: transparent pixels to add on every side of the buffer before rendering (glows,
    /// blurs, regions of definition larger than the input), in buffer pixels. `layer_size` is
    /// the layer's size in layer pixels (the frame's [`PluginFrame::layer_size`]; 0 when unknown)
    /// and `instance_key` the [`PluginHost::instance_key`] this render will have.
    fn padding(&self, _params: &PluginParams, _time: f64, _scale: f64, _layer_size: [f64; 2], _instance_key: u64) -> u32 {
        0
    }
    /// API 2: [`EffectPlugin::render`] with host services. The default calls `render`. May be
    /// called from several threads at once.
    fn render_v2(&self, frame: &mut PluginFrame, params: &PluginParams, time: f64, _host: &dyn PluginHost) -> Result<(), String> {
        self.render(frame, params, time)
    }
    /// Press the button `id` of [`PluginManifest::buttons`] with the effect as it is at `time`, or say
    /// that the user changed the parameter `id` of [`PluginManifest::notify`], which has its new value
    /// already: `frame` holds the effect's input and is only read. May take long.
    fn press(&self, id: &str, _frame: &mut PluginFrame, _params: &PluginParams, _time: f64, _host: &dyn PluginHost) -> Result<Pressed, String> {
        Err(format!("`{id}` can't be pressed"))
    }
    /// Whether rendering reads the layer at other times (its neighbouring frames). Default
    /// false; the render cache keys a layer with such an effect on its layer time. WebAssembly
    /// ABI 2 plug-ins return true.
    fn reads_other_times(&self) -> bool {
        false
    }
}

/// Registered effects, in registration order.
static PLUGINS: RwLock<Vec<Arc<dyn EffectPlugin>>> = RwLock::new(Vec::new());

/// The registered effects.
pub fn plugins() -> Vec<Arc<dyn EffectPlugin>> {
    PLUGINS.read().unwrap_or_else(PoisonError::into_inner).clone()
}

/// The registered effect `id`.
pub fn plugin(id: &str) -> Option<Arc<dyn EffectPlugin>> {
    PLUGINS.read().unwrap_or_else(PoisonError::into_inner).iter().find(|p| p.manifest().id == id).cloned()
}

/// Register an effect. Fails for a bad manifest, a taken id or when [`MAX_PLUGINS`] are
/// registered.
pub fn register_plugin(plugin: Arc<dyn EffectPlugin>) -> Result<(), String> {
    let m = plugin.manifest();
    m.validate()?;
    let mut all = PLUGINS.write().unwrap_or_else(PoisonError::into_inner);
    if all.iter().any(|p| p.manifest().id == m.id) {
        return Err(format!("an effect with id `{}` is already registered", m.id));
    }
    if all.len() >= MAX_PLUGINS {
        return Err(format!("too many plug-in effects: a session registers at most {MAX_PLUGINS}"));
    }
    all.push(plugin);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn on_grid_shifts_and_leaves_the_outside_transparent() {
        let img = PluginImage { width: 2, height: 1, pixels: vec![[1.0; 4], [0.5; 4]], origin: [0.0; 2], scale: 1.0 };
        assert_eq!(img.on_grid(2, 1, [0.0; 2], 1.0), img.pixels);
        assert_eq!(img.on_grid(3, 1, [1.0, 0.0], 1.0), vec![[0.0; 4], [1.0; 4], [0.5; 4]]);
    }
}
