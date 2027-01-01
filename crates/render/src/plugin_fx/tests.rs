use super::*;
use std::sync::atomic::{AtomicU32, Ordering};

/// The plug-in list is shared: tests that add to it take turns.
static LIST: Mutex<()> = Mutex::new(());

fn slider(id: &str, default: f64) -> PluginParam {
    let kind = PluginParamKind::Slider { default, min: 0.0, max: 1.0, slider_min: None, slider_max: None, decimals: 2, integer: false, share: None };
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
        buttons: vec![],
        notify: vec![],
        other_frames: false,
    };
    filmcraft_helper_host::plugin::register_plugin(Arc::new(Fake(manifest))).unwrap();
    assert!(register() >= 1);
    let def = filmcraft_project::find_effect("plugin:org.test.scale").unwrap();
    assert_eq!(def.category, ["OFX"]);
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
    let flag = Arc::new(std::sync::atomic::AtomicBool::new(true));
    filmcraft_media::cancel::with_cancel(&flag, || crate::effects::apply(&mut img, &e, &context(0.5)));
    assert_eq!(failures(&e.effect), None, "a frame nobody wants any more is no failure of the plug-in");
    crate::effects::apply(&mut img, &e, &context(0.5));
    assert_eq!(img, before);
    assert_eq!(failures(&e.effect), Some((1, "amount is zero".into())));
    assert_eq!(failing(&e.effect).as_deref(), Some("amount is zero"));
    e.params.get_mut("amount").unwrap().value = ParamValue::Float(1.0);
    crate::effects::apply(&mut img, &e, &context(0.5));
    assert_eq!(failing(&e.effect), None, "it works again");
}

/// A size the instance doesn't have follows the layer; one it has is sent as it is.
#[test]
fn a_size_given_as_a_part_of_the_picture_reaches_the_plugin_in_pixels() {
    let size = |id: &str, share| {
        let kind = PluginParamKind::Slider {
            default: 7.0,
            min: 0.0,
            max: 5000.0,
            slider_min: None,
            slider_max: None,
            decimals: 2,
            integer: false,
            share: Some(share),
        };
        PluginParam { id: id.into(), name: id.into(), group: String::new(), kind }
    };
    let m = PluginManifest {
        api: 2,
        id: "org.test.sizes".into(),
        name: "Test Sizes".into(),
        category: "Test".into(),
        version: String::new(),
        author: String::new(),
        description: String::new(),
        params: vec![size("across", Share::Width(0.25)), size("up", Share::Height(0.5)), size("set", Share::Height(0.5))],
        transition: None,
        buttons: vec![],
        notify: vec![],
        other_frames: false,
    };
    let made = definition("plugin:org.test.sizes", &m);
    assert_eq!(made.sizes, [("across", (0.25, 0.0)), ("up", (0.0, 0.5)), ("set", (0.0, 0.5))]);
    let mut e = filmcraft_project::find_effect("invert").unwrap().instance();
    e.params.insert("set".into(), filmcraft_project::Param::new(ParamValue::Float(3.0)));
    assert_eq!(flatten(&m, &e, Tick::ZERO, Grid { pad: 5, scale: 0.5, layer: [320.0, 180.0] }).0, [80.0, 90.0, 3.0]);
}

#[test]
fn a_curve_reaches_the_plugin_in_its_own_units() {
    let default = vec![[0.1, 1.0], [6.0, 1.0]];
    let kind = |red| PluginParamKind::Curve { default: default.clone(), range: [0.0, 6.0], values: [-1.0, 1.0], red };
    let param = |red| PluginParam { id: "curve".into(), name: "Curve".into(), group: String::new(), kind: kind(red) };
    let def = param_defs(&param(None), &mut Vec::new()).remove(0);
    assert_eq!((def.kind, def.animatable), (ParamKind::Curve { hue: false }, true));
    let sent_at = |red, curve: filmcraft_project::Param, t: i64| {
        let m = PluginManifest {
            api: 2,
            id: "org.test.curve".into(),
            name: "Test Curve".into(),
            category: "Test".into(),
            version: String::new(),
            author: String::new(),
            description: String::new(),
            params: vec![param(red)],
            transition: None,
            buttons: vec![],
            notify: vec![],
            other_frames: false,
        };
        let mut e = filmcraft_project::find_effect("invert").unwrap().instance();
        e.params.insert("curve".into(), curve);
        let (flat, texts) = flatten(&m, &e, Tick(t), Grid { pad: 0, scale: 1.0, layer: [1.0, 1.0] });
        assert!(flat.is_empty());
        curve_points(&texts[0]).unwrap()
    };
    let sent = |red, v: ParamValue| sent_at(red, filmcraft_project::Param::new(v), 0);
    // 0.1 is not a number an f32 can hold, yet the default comes back as it was
    assert_eq!(sent(None, def.default.clone()), default);
    assert_eq!(sent(None, ParamValue::Curve(vec![[0.0, 0.25], [0.5, 1.0]])), [[0.0, -0.5], [3.0, 1.0]]);
    // without points: as the graph draws it
    assert_eq!(sent(None, ParamValue::Curve(vec![])), [[0.0, -1.0], [6.0, 1.0]]);
    assert_eq!(sent(Some(1.0), ParamValue::Curve(vec![])), [[1.0, 0.0]]);
    // a hue curve starts at red, wherever the plug-in has that
    let hue = [[1.0, 0.0], [2.5, 1.0], [5.5, -1.0]];
    let kept = to_graph(&hue, [0.0, 6.0], [-1.0, 1.0], Some(1.0));
    assert_eq!(kept, [[0.0, 0.5], [0.25, 1.0], [0.75, 0.0]]);
    assert_eq!(sent(Some(1.0), ParamValue::Curve(kept)), hue);
    assert_eq!(to_graph(&[[0.0, 1.0]], [0.0, 6.0], [-1.0, 1.0], Some(3.0)), [[0.5, 1.0]]);
    // between keyframes it is between their curves; a held one stays
    let mut keyed = filmcraft_project::Param::new(ParamValue::Curve(vec![[0.0, 0.0], [1.0, 0.5]]));
    keyed.toggle_animation(Tick(0));
    keyed.set_at(Tick(100), ParamValue::Curve(vec![[0.0, 1.0], [1.0, 0.5]]));
    assert_eq!(sent_at(None, keyed.clone(), 0), [[0.0, -1.0], [6.0, 0.0]]);
    assert_eq!(sent_at(None, keyed.clone(), 25), [[0.0, -0.5], [6.0, 0.0]]);
    keyed.keyframes[0].interp = filmcraft_project::Interpolation::Hold;
    assert_eq!(sent_at(None, keyed, 25), [[0.0, -1.0], [6.0, 0.0]]);
}

/// Its button `go` sets one parameter of each kind from the picture; `fail` fails.
struct FakeButton(PluginManifest);

impl EffectPlugin for FakeButton {
    fn manifest(&self) -> &PluginManifest {
        &self.0
    }
    fn render(&self, _: &mut PluginFrame, _: &PluginParams, _: f64) -> Result<(), String> {
        Ok(())
    }
    fn press(
        &self,
        id: &str,
        frame: &mut PluginFrame,
        params: &PluginParams,
        time: f64,
        host: &dyn PluginHost,
    ) -> Result<filmcraft_helper_host::plugin::Pressed, String> {
        if id == "mode" {
            // told of a changed menu: the picture may be small, the sizes it gives are the full ones
            assert!(frame.width == 160 && frame.scale == 0.5, "{} at {}", frame.width, frame.scale);
            assert_eq!(frame.layer_size, [320.0, 180.0]);
            assert_eq!(host.input_at(time).ok_or("no frame")?.width, frame.width);
            let mut flat = params.flat.to_vec();
            flat[4..6].copy_from_slice(&[80.0 * frame.scale, 45.0 * frame.scale]);
            return Ok(filmcraft_helper_host::plugin::Pressed { flat, texts: params.texts.to_vec(), message: None });
        }
        if id != "go" {
            return Err("no luck".into());
        }
        let earlier = host.input_at(time - 1.0 / host.frame_rate()).ok_or("no earlier frame")?;
        assert_eq!((earlier.width, earlier.height), (frame.width, frame.height));
        let mut flat = params.flat.to_vec();
        // amount, count, on, mode, at, spot, untouched, tint, layer
        flat[0] = f64::from(frame.pixels[0][0]);
        flat[1] = 3.0;
        flat[2] = 0.0;
        flat[3] = 1.0;
        flat[4..6].copy_from_slice(&[4.0 * frame.scale, 2.0 * frame.scale]);
        flat[8] = 9.0;
        flat[10..14].copy_from_slice(&[0.25, 0.5, 0.75, 1.0]);
        assert_eq!(params.text("curve"), "[[0.0,1.0],[5.0,1.0]]");
        let texts = vec![params.texts[0].clone(), "data".into(), curve_text(&[[0.0, 1.0], [3.0, 2.0]])];
        Ok(filmcraft_helper_host::plugin::Pressed { flat, texts, message: Some("done".into()) })
    }
}

#[test]
fn a_button_gets_the_effects_input_and_only_what_it_set_comes_back() {
    let _list = LIST.lock().unwrap_or_else(PoisonError::into_inner);
    let param = |id: &str, kind| PluginParam { id: id.into(), name: id.into(), group: String::new(), kind };
    let mut count = slider("count", 1.0);
    count.kind = PluginParamKind::Slider { default: 1.0, min: 0.0, max: 10.0, slider_min: None, slider_max: None, decimals: 0, integer: true, share: None };
    let button = |id: &str, at| filmcraft_helper_host::plugin::PluginButton { id: id.into(), name: id.to_uppercase(), group: String::new(), at };
    let manifest = PluginManifest {
        api: 2,
        id: "org.test.button".into(),
        name: "Test Button".into(),
        category: "Test".into(),
        version: String::new(),
        author: String::new(),
        description: String::new(),
        params: vec![
            slider("amount", 0.5),
            count,
            param("on", PluginParamKind::Checkbox { default: true }),
            param("mode", PluginParamKind::Popup { options: vec!["a".into(), "b".into()], default: 0 }),
            param("at", PluginParamKind::Point { default: [0.5, 0.5] }),
            param("spot", PluginParamKind::Point3 { default: [1.0, 2.0, 3.0] }),
            slider("untouched", 1.0 / 3.0),
            param("tint", PluginParamKind::Color { default: [1.0; 4] }),
            param("layer", PluginParamKind::Layer),
            param("words", PluginParamKind::Text { default: "as it was".into(), file: false }),
            param("state", PluginParamKind::Hidden { default: String::new() }),
            param("curve", PluginParamKind::Curve { default: vec![[0.0, 1.0], [5.0, 1.0]], range: [0.0, 6.0], values: [0.0, 2.0], red: Some(1.5) }),
        ],
        transition: None,
        // after the 3D point (two rows here), and after everything, two of which have no row
        buttons: vec![button("go", 6), button("fail", 12)],
        notify: vec![],
        other_frames: false,
    };
    filmcraft_helper_host::plugin::register_plugin(Arc::new(FakeButton(manifest))).unwrap();
    register();
    let id = "plugin:org.test.button";
    let def = filmcraft_project::find_effect(id).unwrap();
    let buttons = filmcraft_project::effect::plugin_buttons(id);
    assert_eq!(buttons.iter().map(|b| (b.id, b.label, b.at)).collect::<Vec<_>>(), [("go", "GO", 7), ("fail", "FAIL", 11)]);
    assert_eq!((def.params[6].id, def.params.len()), ("spot__z", 11));

    let (mut p, seq, map) = crate::tests::two_ramps();
    let t = filmcraft_time::FrameRate::FPS_24.tick_of(10);
    let clip = p.sequence(seq).unwrap().video_tracks[0].items[0].id;
    let go = |p: &Project, i: usize, button: &str| press(p, seq, clip, i, button, t, &map);
    let place = |p: &mut Project, effects: Vec<EffectInstance>| p.sequence_mut(seq).unwrap().video_tracks[0].items[0].effects = effects;
    place(&mut p, vec![def.instance()]);
    let plain = go(&p, 0, "go").unwrap();
    assert_eq!(plain.message.as_deref(), Some("done"));
    let ids: Vec<&str> = plain.changed.iter().map(|(id, _)| id.as_str()).collect();
    assert_eq!(ids, ["amount", "count", "on", "mode", "at", "spot__z", "tint", "state", "curve"]);
    let got = |r: &Pressed, id: &str| r.changed.iter().find(|(i, _)| i == id).unwrap().1.clone();
    assert_eq!(got(&plain, "count"), ParamValue::Float(3.0));
    assert_eq!(got(&plain, "on"), ParamValue::Bool(false));
    assert_eq!(got(&plain, "mode"), ParamValue::Choice(1));
    assert_eq!(got(&plain, "at"), ParamValue::Vec2(Vec2::new(4.0, 2.0)));
    assert_eq!(got(&plain, "spot__z"), ParamValue::Float(9.0));
    assert_eq!(got(&plain, "tint"), ParamValue::Color([0.25, 0.5, 0.75, 1.0]));
    assert_eq!(got(&plain, "state"), ParamValue::Text("data".into()));
    // the plug-in gets and sets the curve in its own units
    assert_eq!(got(&plain, "curve"), ParamValue::Curve(vec![[0.25, 1.0], [0.75, 0.5]]));

    // an effect before it is part of its input, one after it is not
    let invert = filmcraft_project::find_effect("invert").unwrap().instance();
    place(&mut p, vec![invert.clone(), def.instance()]);
    assert_ne!(got(&go(&p, 1, "go").unwrap(), "amount"), got(&plain, "amount"));
    place(&mut p, vec![def.instance(), invert]);
    assert_eq!(got(&go(&p, 0, "go").unwrap(), "amount"), got(&plain, "amount"));

    let told = go(&p, 0, "mode").unwrap();
    assert_eq!(told.changed, [("at".to_string(), ParamValue::Vec2(Vec2::new(80.0, 45.0)))], "in the clip's own pixels");
    assert_eq!(go(&p, 0, "fail"), Err("no luck".into()));
    assert_eq!(failures(id), None, "a button that fails is not a failed render");
}

#[test]
fn a_small_picture_has_whole_pixels() {
    for (size, by) in [((3840, 2160), 16), ((1920, 1080), 8), ((1280, 720), 8), ((1998, 1080), 2), ((1921, 1080), 1), ((320, 180), 2), ((160, 90), 1)] {
        assert_eq!(crate::small_by(size), by, "{size:?}");
    }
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
        buttons: vec![],
        notify: vec![],
        other_frames: false,
    };
    filmcraft_helper_host::plugin::register_plugin(Arc::new(FakeBridge(manifest))).unwrap();
    register();
    let def = find_effect("plugin:org.test.bridge").unwrap();
    assert_eq!((def.kind, def.category), (EffectKind::VideoTransition, &["OFX"][..]));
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

#[test]
fn our_own_plugins_have_a_folder_of_their_own() {
    for id in ["com.nangtani.glidecut", "com.nangtani.glidecut.transition", "local.greenkey.greenscreenkey"] {
        assert_eq!(folder(id), ["nangtani"], "{id}");
    }
    for id in ["net.sf.openfx.grainplugin", "wtf.vala_ntscrs", "localhost.fx"] {
        assert_eq!(folder(id), ["OFX"], "{id}");
    }
}

/// An answer may ask again, more often than a pool has threads.
#[test]
fn answers_inside_answers_do_not_run_out_of_threads() {
    fn ask(more: usize) -> usize {
        elsewhere(|| (0..100usize).into_par_iter().map(|_| 1).sum::<usize>() + if more > 0 { ask(more - 1) } else { 0 }).unwrap()
    }
    let (done, wait) = std::sync::mpsc::channel();
    std::thread::spawn(move || done.send(ask(20)));
    assert_eq!(wait.recv_timeout(std::time::Duration::from_secs(60)), Ok(2100));
}

/// Shows its layer as it was at the last even frame of a 24 fps sequence, and says so or not. Its button
/// sets `got` when it gets that frame.
struct FakeHold(PluginManifest);

impl EffectPlugin for FakeHold {
    fn manifest(&self) -> &PluginManifest {
        &self.0
    }
    fn render(&self, _: &mut PluginFrame, _: &PluginParams, _: f64) -> Result<(), String> {
        Err("it needs the host".into())
    }
    fn render_v2(&self, frame: &mut PluginFrame, _: &PluginParams, time: f64, host: &dyn PluginHost) -> Result<(), String> {
        let held = (time * 12.0 + 1e-6).floor() / 12.0;
        if let Some(img) = host.input_at(held) {
            assert_eq!((img.width, img.height), (frame.width, frame.height));
            frame.pixels.copy_from_slice(&img.pixels);
        }
        Ok(())
    }
    fn press(
        &self,
        _: &str,
        _: &mut PluginFrame,
        params: &PluginParams,
        time: f64,
        host: &dyn PluginHost,
    ) -> Result<filmcraft_helper_host::plugin::Pressed, String> {
        let got = host.input_at(time - 1.0 / 24.0).is_some();
        Ok(filmcraft_helper_host::plugin::Pressed { flat: vec![f64::from(u8::from(got))], texts: params.texts.to_vec(), message: None })
    }
}

/// The id of the plug-in effect above.
pub(crate) fn hold(other_frames: bool) -> &'static str {
    let _list = LIST.lock().unwrap_or_else(PoisonError::into_inner);
    let (id, full) = if other_frames { ("org.test.hold", "plugin:org.test.hold") } else { ("org.test.nohold", "plugin:org.test.nohold") };
    let manifest = PluginManifest {
        api: 2,
        id: id.into(),
        name: id.into(),
        category: "Test".into(),
        version: String::new(),
        author: String::new(),
        description: String::new(),
        params: vec![slider("got", 0.0)],
        transition: None,
        buttons: vec![filmcraft_helper_host::plugin::PluginButton { id: "go".into(), name: "GO".into(), group: String::new(), at: 0 }],
        notify: vec![],
        other_frames,
    };
    if !registry().read().unwrap_or_else(PoisonError::into_inner).contains_key(full) {
        filmcraft_helper_host::plugin::register_plugin(Arc::new(FakeHold(manifest))).unwrap();
        register();
    }
    full
}
