use super::*;
use std::sync::atomic::{AtomicU32, Ordering};

/// The plug-in list is shared: tests that add to it take turns.
static LIST: Mutex<()> = Mutex::new(());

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
    let _list = LIST.lock().unwrap_or_else(PoisonError::into_inner);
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
        transition: None,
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

/// Checks what a transition is told, and draws the outgoing clip's first frame plus the incoming
/// clip's frame at the end in green, with the progress in blue. Fails when `amount` is 0.
struct FakeBridge(PluginManifest);

impl EffectPlugin for FakeBridge {
    fn manifest(&self) -> &PluginManifest {
        &self.0
    }
    fn render(&self, _: &mut PluginFrame, _: &PluginParams, _: f64) -> Result<(), String> {
        Err("needs a host".into())
    }
    fn render_v2(&self, frame: &mut PluginFrame, params: &PluginParams, time: f64, host: &dyn PluginHost) -> Result<(), String> {
        if params.f("amount") == 0.0 {
            return Err("amount is zero".into());
        }
        let span = host.transition().ok_or("not told where the transition lies")?;
        let progress = params.f("Transition");
        if (progress - time / span.duration).abs() > 1e-9 || host.params_at(0.0).ok_or("no parameters")?.0[2] != 0.0 {
            return Err(format!("progress {progress} at {time}"));
        }
        let from = host.input_at(0.0).ok_or("no outgoing picture")?;
        let to = host.layer_input("SourceTo", span.duration).ok_or("no incoming picture")?;
        for ((d, a), b) in frame.pixels.iter_mut().zip(&from.pixels).zip(&to.pixels) {
            *d = [a[0], b[0], progress as f32, 1.0];
        }
        Ok(())
    }
}

#[test]
fn a_plugin_transition_reads_both_clips_at_any_time_and_fails_to_a_cut() {
    let _list = LIST.lock().unwrap_or_else(PoisonError::into_inner);
    use filmcraft_project::{TransitionId, find_effect};
    let slot = |id: &str, kind| PluginParam { id: id.into(), name: id.into(), group: String::new(), kind };
    let mut progress = slider("Transition", 0.0);
    progress.name = "Transition".into();
    let manifest = PluginManifest {
        api: 2,
        id: "org.test.bridge".into(),
        name: "Test Bridge".into(),
        category: "Test".into(),
        version: String::new(),
        author: String::new(),
        description: String::new(),
        params: vec![slot("SourceTo", PluginParamKind::Layer), slider("amount", 1.0), progress],
        transition: Some(TransitionParams { to: "SourceTo".into(), progress: "Transition".into(), frames: None }),
    };
    filmcraft_helper_host::plugin::register_plugin(Arc::new(FakeBridge(manifest))).unwrap();
    register();
    let def = find_effect("plugin:org.test.bridge").unwrap();
    assert_eq!((def.kind, def.category), (EffectKind::VideoTransition, &["Video Transitions", "Test"][..]));
    assert_eq!(def.params.iter().map(|p| (p.id, p.animatable)).collect::<Vec<_>>(), [("amount", false)], "the host's own parameters are not shown");
    assert_eq!(filmcraft_project::vtransition::find_transition("test bridge", EffectKind::VideoTransition).map(|d| d.id), Some(def.id));

    // two clips that fade, cut at frame 24 with six frames of transition
    let (project, seq, map) = crate::tests::two_ramps();
    let r = filmcraft_time::FrameRate::FPS_24;
    let mut p = project;
    let ids: Vec<_> = p.sequence(seq).unwrap().video_tracks[0].items.iter().map(|i| i.id).collect();
    let tr = Transition {
        id: TransitionId(999),
        effect: def.instance(),
        start: r.tick_of(21),
        duration: r.tick_of(6),
        from: Some(ids[0]),
        to: Some(ids[1]),
        align: Default::default(),
        reverse: false,
    };
    let opts = crate::RenderOptions { scale: 0.25, ..Default::default() };
    let plain = |p: &Project, f: i64| crate::render_sequence(p, seq, r.tick_of(f), opts, &map).get(3, 3);
    let same = |a: [f32; 4], b: [f32; 4]| a.iter().zip(b).all(|(a, b)| (a - b).abs() < 2e-3);
    let without: Vec<_> = (0..48).map(|f| plain(&p, f)).collect();
    assert!((without[21][0] - without[27][0]).abs() > 0.05, "the two frames differ: {without:?}");
    p.sequence_mut(seq).unwrap().video_tracks[0].transitions.push(tr);

    for reverse in [false, true] {
        p.sequence_mut(seq).unwrap().video_tracks[0].transitions[0].reverse = reverse;
        for f in [20, 21, 27] {
            assert!(same(plain(&p, f), without[f as usize]), "frame {f} is untouched");
        }
        for f in 22..27 {
            let (first, last) = if reverse { (27, 21) } else { (21, 27) };
            let progress = if reverse { (27 - f) as f32 / 6.0 } else { (f - 21) as f32 / 6.0 };
            let want = [srgb_to_linear(without[first][0]), srgb_to_linear(without[last][0]), srgb_to_linear(progress), 1.0];
            assert!(same(plain(&p, f), want), "frame {f}, reverse {reverse}: {:?} is not {want:?}", plain(&p, f));
        }
    }
    assert_eq!(failures(def.id), None);

    // it fails: a plain cut
    p.sequence_mut(seq).unwrap().video_tracks[0].transitions[0].effect.params.get_mut("amount").unwrap().value = ParamValue::Float(0.0);
    for f in 21..28 {
        assert!(same(plain(&p, f), without[f as usize]), "frame {f}");
    }
    assert_eq!(failing(def.id).as_deref(), Some("amount is zero"));
    // it is not installed: the same
    p.sequence_mut(seq).unwrap().video_tracks[0].transitions[0].effect.effect = "plugin:org.test.gone".into();
    for f in 21..28 {
        assert!(same(plain(&p, f), without[f as usize]), "frame {f}");
    }
}
