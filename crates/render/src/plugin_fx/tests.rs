use super::*;
use std::sync::atomic::{AtomicU32, Ordering};

fn slider(id: &str, default: f64) -> PluginParam {
    let kind = PluginParamKind::Slider { default, min: 0.0, max: 1.0, slider_min: None, slider_max: None, decimals: 2, integer: false };
    PluginParam { id: id.into(), name: id.into(), group: String::new(), kind }
}

/// Adds two pixels of padding, checks its point, then scales every colour by `amount`; fails when
/// `amount` is 0.
struct Fake(PluginManifest);

static PADDED: AtomicU32 = AtomicU32::new(0);

impl EffectPlugin for Fake {
    fn manifest(&self) -> &PluginManifest {
        &self.0
    }
    fn render(&self, frame: &mut PluginFrame, params: &PluginParams, _: f64) -> Result<(), String> {
        PADDED.store(frame.width, Ordering::Relaxed);
        let amount = params.f("amount") as f32;
        if amount == 0.0 {
            frame.pixels.fill([9.0; 4]);
            return Err("amount is zero".into());
        }
        if params.point("at") != [frame.origin[0] + frame.layer_size[0] * 0.25 * frame.scale, frame.origin[1] + frame.layer_size[1] * 0.5 * frame.scale] {
            return Err(format!("the point is at {:?}", params.point("at")));
        }
        for p in frame.pixels.iter_mut() {
            for c in &mut p[..3] {
                *c *= amount;
            }
        }
        Ok(())
    }
    fn padding(&self, _: &PluginParams, _: f64, _: f64, _: [f64; 2], _: u64) -> u32 {
        2
    }
}

fn context(px_scale: f32) -> FxCtx<'static> {
    FxCtx {
        t: Tick::ZERO,
        px_scale,
        mask_scale: px_scale,
        seconds: 0.0,
        timecode: "",
        clip_name: "",
        project: None,
        env: None,
        frame_rate: 24.0,
        working: Default::default(),
    }
}

#[test]
fn a_plugin_effect_renders_in_display_colour_and_a_failure_leaves_the_layer() {
    let at = PluginParam { id: "at".into(), name: "At".into(), group: String::new(), kind: PluginParamKind::Point { default: [0.25, 0.5] } };
    let manifest = PluginManifest {
        api: 2,
        id: "org.test.scale".into(),
        name: "Test Scale".into(),
        category: "Test".into(),
        version: String::new(),
        author: String::new(),
        description: String::new(),
        params: vec![slider("amount", 0.5), at],
    };
    filmcraft_helper_host::plugin::register_plugin(Arc::new(Fake(manifest))).unwrap();
    assert!(register() >= 1);
    let def = filmcraft_project::find_effect("plugin:org.test.scale").unwrap();
    assert_eq!(def.category, ["Video Effects", "Test"]);
    let mut e = def.instance();

    let linear = srgb_to_linear(0.8);
    let mut img = Image::filled(8, 4, [linear * 0.5, linear * 0.5, linear * 0.5, 0.5]);
    crate::effects::apply(&mut img, &e, &context(0.5));
    assert_eq!(failures(&e.effect), None);
    assert_eq!(PADDED.load(Ordering::Relaxed), 12);
    let want = srgb_to_linear(0.4) * 0.5;
    assert!(img.px.as_chunks::<4>().0.iter().all(|p| (p[0] - want).abs() < 1e-5 && p[3] == 0.5), "{:?} is not {want}", &img.px[..4]);

    e.params.get_mut("amount").unwrap().value = ParamValue::Float(0.0);
    let before = img.clone();
    crate::effects::apply(&mut img, &e, &context(0.5));
    assert_eq!(img, before);
    assert_eq!(failures(&e.effect), Some((1, "amount is zero".into())));
    assert_eq!(failing(&e.effect).as_deref(), Some("amount is zero"));
    e.params.get_mut("amount").unwrap().value = ParamValue::Float(1.0);
    crate::effects::apply(&mut img, &e, &context(0.5));
    assert_eq!(failing(&e.effect), None, "it works again");
}

#[test]
fn colours_above_white_and_below_black_survive() {
    let img = Image { w: 2, h: 1, px: vec![4.0, -0.25, 0.5, 1.0, 0.2, 0.0, 0.1, 0.25] };
    let (w, _, px) = encode(&img, 1);
    let mut back = Image::new(2, 1);
    decode(&mut back, 1, w, &px);
    assert!(back.px.iter().zip(&img.px).all(|(a, b)| (a - b).abs() < 1e-5), "{:?}", back.px);
}

/// Every thread of the shared pool renders a frame that asks for another frame, whose own work is
/// split over the pool and takes the same turn. This hung when the answer ran on the shared pool.
#[test]
fn answers_do_not_wait_for_the_pool_that_is_waiting_for_them() {
    let turn: Mutex<Option<u64>> = Mutex::new(None);
    let free = std::sync::Condvar::new();
    let sum: usize = (0..64usize)
        .into_par_iter()
        .map(|_| {
            let me = turn_id();
            let mut owner = turn.lock().unwrap();
            while owner.is_some() {
                owner = free.wait(owner).unwrap();
            }
            *owner = Some(me);
            drop(owner);
            let n = elsewhere(|| {
                assert_eq!(turn_id(), me, "the answer acts as the thread that asked");
                (0..1000usize).into_par_iter().map(|i| i % 2).sum::<usize>()
            });
            *turn.lock().unwrap() = None;
            free.notify_one();
            n.unwrap()
        })
        .sum();
    assert_eq!(sum, 64 * 500);
}
