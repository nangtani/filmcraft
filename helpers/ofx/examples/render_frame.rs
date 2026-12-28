//! Sends one picture through an OpenFX effect by way of the helper, as FilmCraft will: this
//! program loads no plug-in itself.
//!
//! ```sh
//! cargo run --release --example render_frame -- <helper> <plug-in bundle> <effect id> in.ppm out.ppm
//! ```
//! Pictures are binary PPM (P6, 8 bits), which needs no image library. Values pass through as
//! stored (no conversion to linear light).

use std::error::Error;
use std::path::PathBuf;
use std::time::Instant;

use filmcraft_helper_host::plugin::{PluginFrame, PluginHost, PluginImage, PluginManifest, PluginParamKind, PluginParams, curve_text, plugin};

/// A still picture: the input is the same at every time.
struct Still {
    width: u32,
    height: u32,
    pixels: Vec<[f32; 4]>,
}

impl PluginHost for Still {
    fn input_at(&self, _: f64) -> Option<PluginImage> {
        Some(PluginImage { width: self.width, height: self.height, pixels: self.pixels.clone(), origin: [0.0; 2], scale: 1.0 })
    }
    fn layer_input(&self, _: &str, _: f64) -> Option<PluginImage> {
        None
    }
    fn params_at(&self, _: f64) -> Option<(Vec<f64>, Vec<String>)> {
        None
    }
    fn frame_rate(&self) -> f64 {
        24.0
    }
    fn time(&self) -> f64 {
        0.0
    }
    fn instance_key(&self) -> u64 {
        1
    }
}

fn read_ppm(path: &str) -> Result<Still, Box<dyn Error>> {
    let data = std::fs::read(path)?;
    let (mut fields, mut at) = (vec![], 0);
    while fields.len() < 4 {
        let start = at + data[at..].iter().position(|b| !b.is_ascii_whitespace()).ok_or("short PPM header")?;
        at = start + data[start..].iter().position(u8::is_ascii_whitespace).ok_or("short PPM header")?;
        fields.push(std::str::from_utf8(&data[start..at])?);
    }
    let [magic, w, h, max] = fields[..] else { return Err("bad PPM header".into()) };
    if magic != "P6" || max != "255" {
        return Err("expected an 8-bit P6 PPM".into());
    }
    let (width, height): (u32, u32) = (w.parse()?, h.parse()?);
    let (rgb, _) = data[at + 1..].as_chunks::<3>();
    let pixels: Vec<[f32; 4]> = rgb.iter().map(|&[r, g, b]| [f32::from(r) / 255.0, f32::from(g) / 255.0, f32::from(b) / 255.0, 1.0]).collect();
    if pixels.len() as u64 != u64::from(width) * u64::from(height) {
        return Err("PPM size does not match its header".into());
    }
    Ok(Still { width, height, pixels })
}

/// Default parameter values, flattened as plug-in API 2 wants them.
fn defaults(m: &PluginManifest, width: f64, height: f64) -> (Vec<f64>, Vec<String>) {
    let (mut flat, mut texts) = (vec![], vec![]);
    for p in &m.params {
        match &p.kind {
            PluginParamKind::Slider { default, .. } | PluginParamKind::Angle { default } => flat.push(*default),
            PluginParamKind::Checkbox { default } => flat.push(f64::from(u8::from(*default))),
            PluginParamKind::Popup { default, .. } => flat.push(f64::from(*default)),
            PluginParamKind::Point { default } => flat.extend([default[0] * width, default[1] * height]),
            PluginParamKind::Color { default } => flat.extend(default),
            PluginParamKind::Point3 { default } => flat.extend(default),
            PluginParamKind::Layer => flat.push(-1.0),
            PluginParamKind::Text { default, .. } | PluginParamKind::Hidden { default } => texts.push(default.clone()),
            PluginParamKind::Curve { default, .. } => texts.push(curve_text(default)),
        }
    }
    (flat, texts)
}

fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [helper, bundle, id, input, output] = &args[..] else {
        return Err("usage: render_frame <helper> <plug-in bundle> <effect id> in.ppm out.ppm".into());
    };
    let t = Instant::now();
    filmcraft_helper_host::scan_paths(&[PathBuf::from(helper)], false);
    let loaded = filmcraft_helper_host::load_path(bundle)?;
    println!("helper started and plug-in loaded in {:.0} ms: {loaded}", t.elapsed().as_secs_f64() * 1000.0);

    let effect = plugin(id).ok_or("that effect is not in the plug-in")?;
    let still = read_ppm(input)?;
    let (w, h) = (f64::from(still.width), f64::from(still.height));
    let (flat, texts) = defaults(effect.manifest(), w, h);
    let params = PluginParams { manifest: effect.manifest(), flat: &flat, texts: &texts };
    let mut pixels = vec![];
    for i in 0..10 {
        pixels.clone_from(&still.pixels);
        let mut frame = PluginFrame { width: still.width, height: still.height, pixels: &mut pixels, scale: 1.0, origin: [0.0; 2], layer_size: [w, h] };
        let t = Instant::now();
        effect.render_v2(&mut frame, &params, 0.0, &still)?;
        println!("render {i}: {:.1} ms", t.elapsed().as_secs_f64() * 1000.0);
    }

    let mut out = format!("P6\n{} {}\n255\n", still.width, still.height).into_bytes();
    out.extend(pixels.iter().flat_map(|p| [p[0], p[1], p[2]]).map(|v| (v.clamp(0.0, 1.0) * 255.0).round() as u8));
    std::fs::write(output, out)?;
    filmcraft_helper_host::stop_all();
    Ok(())
}
