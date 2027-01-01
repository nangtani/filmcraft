//! Plug-in effects that are not installed: the project keeps them, and an export says so.

use crate::Session;
use filmcraft_helper_host::plugin::{EffectPlugin, PluginFrame, PluginHost, PluginManifest, PluginParams, Pressed};
use filmcraft_project::effect::{PLUGIN_NAME, PluginEffect, find_effect, register_plugin_effects};
use filmcraft_project::{EffectDef, Param, ParamValue, TrackKind};
use serde_json::json;

#[test]
fn a_plugin_transition_starts_at_the_length_it_asks_for() {
    const SHORT: &str = "plugin:org.example.short";
    const SILENT: &str = "plugin:org.example.silent";
    let plugin = |id, transition_frames| {
        let def = EffectDef { id, name: id, params: Vec::new(), ..find_effect("cross_dissolve").unwrap().clone() };
        PluginEffect { def, points: Vec::new(), sizes: Vec::new(), transition_frames, buttons: Vec::new(), files: Vec::new() }
    };
    register_plugin_effects(vec![plugin(SHORT, Some(5)), plugin(SILENT, None)]);
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    let clip = s.active_sequence().unwrap().video_tracks[0].items[2].id.0;
    let rate = s.sequence_rate();
    let usual = s.prefs.timeline.video_transition_duration(rate);
    let length = |p| crate::commands::preview_transition(&s, &p, TrackKind::Video).unwrap().1.duration;
    assert_eq!(length(json!({"effect": SHORT, "clip": clip, "edge": "in"})), rate.tick_of(5));
    assert_eq!(length(json!({"effect": SILENT, "clip": clip, "edge": "in"})), usual);
    assert_eq!(length(json!({"effect": SHORT, "clip": clip, "edge": "in", "frames": 12})), rate.tick_of(12), "an explicit length wins");
}

/// A size given as a part of the picture is in the clip's own pixels when the effect is applied and when it is reset.
#[test]
fn a_plugin_size_follows_the_clips_picture() {
    use filmcraft_project::{ParamDef, ParamKind};
    const EFFECT: &str = "plugin:org.example.size";
    let kind = ParamKind::Float { min: 0.0, max: 1e6, soft_min: 0.0, soft_max: 100.0, unit: "", decimals: 1 };
    let size = ParamDef { id: "size", label: "Size", kind, default: ParamValue::Float(480.0), animatable: true, group: None };
    let def = EffectDef { id: EFFECT, name: "Size", category: &["OFX"], params: vec![size], ..find_effect("invert").unwrap().clone() };
    let sizes = vec![("size", (0.25, 0.5))];
    register_plugin_effects(vec![PluginEffect { def, points: vec![], sizes, transition_frames: None, buttons: vec![], files: vec![] }]);
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    let (clip, media) = s.active_sequence().unwrap().video_tracks[0].items.first().map(|i| (i.id, i.item)).unwrap();
    let (w, h) = s.project.source_size(media).unwrap();
    let want = ParamValue::Float(f64::from(w) * 0.25 + f64::from(h) * 0.5);
    assert_ne!(want, ParamValue::Float(480.0));
    let value = |s: &Session| s.active_sequence().unwrap().find_item(clip).unwrap().1.effect(EFFECT).unwrap().param("size").unwrap().value.clone();
    s.execute("effects.apply", json!({"clips": [clip.0], "effect": EFFECT})).unwrap();
    assert_eq!(value(&s), want, "applied");
    s.execute("effects.setParam", json!({"clip": clip.0, "effect": EFFECT, "param": "size", "value": 12.0})).unwrap();
    assert_eq!(value(&s), ParamValue::Float(12.0));
    s.execute("effects.resetParam", json!({"clip": clip.0, "effect": EFFECT, "param": "size"})).unwrap();
    assert_eq!(value(&s), want, "reset");
}

/// Between two keyframes a plug-in's curve has a shape of its own: a new keyframe, the stopwatch and a preset
/// take that one. A built-in curve holds, as before.
#[test]
fn a_plugin_curve_keeps_its_shape_between_keyframes() {
    use filmcraft_project::{ParamDef, ParamKind};
    const EFFECT: &str = "plugin:org.example.curve";
    let kind = ParamKind::Curve { hue: false };
    let curve = ParamDef { id: "curve", label: "Curve", kind, default: ParamValue::Curve(vec![[0.0, 0.0], [1.0, 1.0]]), animatable: true, group: None };
    let def = EffectDef { id: EFFECT, name: "Curve", category: &["OFX"], params: vec![curve], ..find_effect("invert").unwrap().clone() };
    register_plugin_effects(vec![PluginEffect { def, points: vec![], sizes: vec![], transition_frames: None, buttons: vec![], files: vec![] }]);
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    let clip = s.active_sequence().unwrap().video_tracks[0].items[0].id;
    let start = s.active_sequence().unwrap().find_item(clip).unwrap().1.start;
    let rate = s.sequence_rate();
    for (effect, param, middle) in [(EFFECT, "curve", [[0.0, 0.5], [1.0, 0.5]]), ("lumetri", "curve_luma", [[0.0, 0.0], [1.0, 1.0]])] {
        s.execute("effects.apply", json!({"clips": [clip.0], "effect": effect})).unwrap();
        let run = |s: &mut Session, command: &str, frame, value: serde_json::Value| {
            s.set_playhead(start + rate.tick_of(frame));
            s.execute(command, json!({"clip": clip.0, "effect": effect, "param": param, "value": value})).unwrap();
        };
        let instance = |s: &Session| s.active_sequence().unwrap().find_item(clip).unwrap().1.effect(effect).unwrap().clone();
        let middle = ParamValue::Curve(middle.to_vec());
        run(&mut s, "effects.toggleAnimation", 0, json!(null));
        run(&mut s, "effects.setParam", 10, json!([[0.0, 1.0], [1.0, 0.0]]));
        assert_eq!(instance(&s).param(param).unwrap().keyframes.len(), 2, "{effect}");

        s.set_playhead(start + rate.tick_of(5));
        s.execute("effects.addKeyframe", json!({"clip": clip.0, "effect": effect, "param": param})).unwrap();
        assert_eq!(instance(&s).param(param).unwrap().keyframes[1].value, middle, "{effect}: a new keyframe");
        s.execute("edit.undo", json!({})).unwrap();

        let item = s.active_sequence().unwrap().find_item(clip).unwrap().1.clone();
        let i = item.effects.iter().position(|e| e.effect == effect).unwrap();
        let preset = crate::presets::capture(&item, &[i], "Curve", "", None, item.effect_time_at(start + rate.tick_of(5)), (1920, 1080));
        assert_eq!(preset.effects[0].param(param).unwrap(), &Param::new(middle.clone()), "{effect}: a preset without keyframes");

        run(&mut s, "effects.toggleAnimation", 5, json!(null));
        assert_eq!(instance(&s).param(param).unwrap(), &Param::new(middle), "{effect}: the stopwatch");
    }
}

/// Its button `measure` sets `amount` to 0.75 and stores a text of its own, once `GATE` is open.
struct Measure(PluginManifest);

static GATE: std::sync::Mutex<()> = std::sync::Mutex::new(());

impl EffectPlugin for Measure {
    fn manifest(&self) -> &PluginManifest {
        &self.0
    }
    fn render(&self, _: &mut PluginFrame, _: &PluginParams, _: f64) -> Result<(), String> {
        Ok(())
    }
    fn press(&self, _: &str, _: &mut PluginFrame, params: &PluginParams, _: f64, _: &dyn PluginHost) -> Result<Pressed, String> {
        let _open = GATE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if params.flat[1] != 0.0 {
            return Err("nothing to measure".into());
        }
        Ok(Pressed { flat: vec![0.75, 0.0], texts: vec!["measured".into()], message: Some("all good".into()) })
    }
}

#[test]
fn a_plugin_button_saves_what_it_set_as_one_undo_step() {
    use filmcraft_helper_host::plugin::{PluginButton, PluginParam, PluginParamKind, register_plugin};
    let slider = |id: &str| PluginParam {
        id: id.into(),
        name: id.into(),
        group: String::new(),
        kind: PluginParamKind::Slider { default: 0.0, min: 0.0, max: 1.0, slider_min: None, slider_max: None, decimals: 2, integer: false, share: None },
    };
    let state = PluginParam { id: "state".into(), name: "state".into(), group: String::new(), kind: PluginParamKind::Hidden { default: String::new() } };
    let manifest = PluginManifest {
        api: 2,
        id: "org.example.measure".into(),
        name: "Measure".into(),
        category: "Test".into(),
        version: String::new(),
        author: String::new(),
        description: String::new(),
        params: vec![slider("amount"), slider("fail"), state],
        transition: None,
        buttons: vec![PluginButton { id: "measure".into(), name: "Measure It".into(), group: String::new(), at: 1 }],
        notify: vec![],
        other_frames: false,
    };
    register_plugin(std::sync::Arc::new(Measure(manifest))).unwrap();
    filmcraft_render::plugin_fx::scan_paths(&[]);
    const ID: &str = "plugin:org.example.measure";
    let listed = Session::default().execute("effects.list", json!({})).unwrap();
    let listed = listed.as_array().unwrap().iter().find(|e| e["id"] == ID).unwrap().clone();
    assert_eq!(listed["buttons"], json!([{"id": "measure", "label": "Measure It", "group": null}]));

    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    let clip = s.active_sequence().unwrap().video_tracks[0].items[0].id;
    s.execute("effects.apply", json!({"clips": [clip.0], "effect": ID})).unwrap();
    let effect = |s: &Session| s.active_sequence().unwrap().find_item(clip).unwrap().1.effects.iter().find(|e| e.effect == ID).unwrap().clone();
    let press = |s: &mut Session, wait: bool| s.execute("effects.pressButton", json!({"clip": clip.0, "effect": ID, "button": "measure", "wait": wait}));
    let steps = |s: &Session| s.history.undo.len();
    let fresh = effect(&s);

    let n = steps(&s);
    let out = press(&mut s, true).unwrap();
    assert_eq!((&out["changed"], &out["message"]), (&json!(["amount", "state"]), &json!("all good")));
    let measured = effect(&s);
    assert_eq!(measured.params["amount"].value, ParamValue::Float(0.75));
    assert_eq!(measured.params["state"].value, ParamValue::Text("measured".into()));
    assert_eq!(steps(&s), n + 1);
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(effect(&s), fresh);
    s.execute("edit.redo", json!({})).unwrap();
    assert_eq!(effect(&s), measured);
    // pressing again finds nothing new to save
    press(&mut s, true).unwrap();
    assert_eq!(steps(&s), n + 1);
    // a reset also drops what the plug-in stored
    let index = s.active_sequence().unwrap().find_item(clip).unwrap().1.effects.iter().position(|e| e.effect == ID).unwrap();
    s.execute("effects.reset", json!({"clip": clip.0, "index": index})).unwrap();
    assert!(!effect(&s).params.contains_key("state"));

    // an animated parameter gets a keyframe at the playhead
    s.execute("effects.setParam", json!({"clip": clip.0, "effect": ID, "param": "amount", "value": 0.0, "keyframe": true, "time": 0})).unwrap();
    s.execute("playhead.set", json!({"seconds": 1.0})).unwrap();
    press(&mut s, true).unwrap();
    assert_eq!(effect(&s).params["amount"].keyframes.iter().map(|k| k.value.clone()).collect::<Vec<_>>(), [ParamValue::Float(0.0), ParamValue::Float(0.75)]);

    let end = |s: &mut Session, job: u64| {
        let start = std::time::Instant::now();
        while s.button_jobs.iter().any(|p| p.job == job) {
            assert!(start.elapsed().as_secs() < 60, "the button never finished");
            std::thread::sleep(std::time::Duration::from_millis(5));
            s.poll_persistence();
        }
        s.jobs.iter().find(|j| j.id == job).unwrap().result.lock().unwrap().clone().unwrap().map(|_| ())
    };
    let set = |s: &mut Session, param: &str, v: f64| s.execute("effects.setParam", json!({"clip": clip.0, "effect": ID, "param": param, "value": v})).unwrap();
    s.execute("effects.reset", json!({"clip": clip.0, "index": index})).unwrap();

    // in the background: one press at a time, and a change meanwhile drops the result
    let closed = GATE.lock().unwrap();
    let job = press(&mut s, false).unwrap()["job"].as_u64().unwrap();
    assert_eq!(crate::plugin_buttons::running(&s, clip, index), Some("measure"));
    assert!(press(&mut s, false).unwrap_err().to_string().contains("still running"));
    set(&mut s, "amount", 0.5);
    assert_eq!(crate::plugin_buttons::running(&s, clip, index), None);
    let before = effect(&s);
    drop(closed);
    assert!(end(&mut s, job).unwrap_err().contains("changed or removed"));
    assert_eq!(effect(&s), before);

    // cancelled: nothing is saved
    let closed = GATE.lock().unwrap();
    let job = press(&mut s, false).unwrap()["job"].as_u64().unwrap();
    s.execute("jobs.cancel", json!({"job": job})).unwrap();
    drop(closed);
    assert_eq!(end(&mut s, job), Err("stopped".into()));
    assert_eq!(effect(&s), before);

    // left alone it saves; when the plug-in fails, its reason is passed on
    let job = press(&mut s, false).unwrap()["job"].as_u64().unwrap();
    assert_eq!(end(&mut s, job), Ok(()));
    assert_ne!(effect(&s), before);
    set(&mut s, "fail", 1.0);
    assert!(press(&mut s, true).unwrap_err().to_string().contains("nothing to measure"));
    assert!(s.execute("effects.pressButton", json!({"clip": clip.0, "effect": ID, "button": "nope"})).is_err());
}

/// Its menu `preset` sets `amount` and `detail` once `GATE` is open; the last choice fails.
struct Presets(PluginManifest);

impl EffectPlugin for Presets {
    fn manifest(&self) -> &PluginManifest {
        &self.0
    }
    fn render(&self, _: &mut PluginFrame, _: &PluginParams, _: f64) -> Result<(), String> {
        Ok(())
    }
    fn press(&self, id: &str, _: &mut PluginFrame, params: &PluginParams, _: f64, _: &dyn PluginHost) -> Result<Pressed, String> {
        let _open = GATE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        assert_eq!(id, "preset");
        let n = params.flat[0];
        if n == 3.0 { Err("no such preset".into()) } else { Ok(Pressed { flat: vec![n, n / 4.0, n / 2.0], ..Default::default() }) }
    }
}

#[test]
fn a_plugin_preset_menu_fills_in_the_other_settings_in_the_same_undo_step() {
    use filmcraft_helper_host::plugin::{PluginParam, PluginParamKind, register_plugin};
    let param = |id: &str, kind| PluginParam { id: id.into(), name: id.into(), group: String::new(), kind };
    let slider = || PluginParamKind::Slider { default: 0.0, min: 0.0, max: 1.0, slider_min: None, slider_max: None, decimals: 2, integer: false, share: None };
    let options = ["None", "Low", "High", "Broken"].map(String::from).to_vec();
    let manifest = PluginManifest {
        api: 2,
        id: "org.example.presets".into(),
        name: "Presets".into(),
        category: "Test".into(),
        version: String::new(),
        author: String::new(),
        description: String::new(),
        params: vec![param("preset", PluginParamKind::Popup { options, default: 0 }), param("amount", slider()), param("detail", slider())],
        transition: None,
        buttons: vec![],
        notify: vec!["preset".into()],
        other_frames: false,
    };
    register_plugin(std::sync::Arc::new(Presets(manifest))).unwrap();
    filmcraft_render::plugin_fx::scan_paths(&[]);
    const ID: &str = "plugin:org.example.presets";
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    let clip = s.active_sequence().unwrap().video_tracks[0].items[0].id;
    s.execute("effects.apply", json!({"clips": [clip.0], "effect": ID})).unwrap();
    let effect = |s: &Session| s.active_sequence().unwrap().find_item(clip).unwrap().1.effects.iter().find(|e| e.effect == ID).unwrap().clone();
    let values = |s: &Session| ["amount", "detail"].map(|id| effect(s).params[id].value.clone());
    let floats = |a, b| [ParamValue::Float(a), ParamValue::Float(b)];
    let set = |s: &mut Session, param: &str, value: serde_json::Value, wait: bool| {
        s.execute("effects.setParam", json!({"clip": clip.0, "effect": ID, "param": param, "value": value, "wait": wait})).unwrap()
    };
    let settle = |s: &mut Session| {
        let start = std::time::Instant::now();
        while !s.plugin_changes.is_empty() {
            assert!(start.elapsed().as_secs() < 60, "the plug-in never answered");
            std::thread::sleep(std::time::Duration::from_millis(5));
            s.poll_persistence();
        }
    };

    // one undo step for the menu and what it set, whether waited for or not
    let (fresh, steps) = (effect(&s), s.history.undo.len());
    for wait in [true, false] {
        let out = set(&mut s, "preset", json!("High"), wait);
        assert_eq!(out.get("plugin").map(|p| &p["changed"]), wait.then_some(&json!(["amount", "detail"])));
        settle(&mut s);
        assert_eq!((values(&s), s.history.undo.len()), (floats(0.5, 1.0), steps + 1));
        s.execute("edit.undo", json!({})).unwrap();
        assert_eq!(effect(&s), fresh);
        s.poll_persistence();
        assert_eq!(effect(&s), fresh, "undoing the menu does not run it again");
    }
    // other parameters are not reported, and neither is the value it has already
    assert!(set(&mut s, "amount", json!(0.1), true).get("plugin").is_none());
    assert!(set(&mut s, "preset", json!("None"), true).get("plugin").is_none());

    // what the user changes meanwhile stays, and only the last of two choices counts
    let closed = GATE.lock().unwrap();
    set(&mut s, "preset", json!("High"), false);
    set(&mut s, "preset", json!("Low"), false);
    set(&mut s, "detail", json!(0.9), false);
    drop(closed);
    settle(&mut s);
    assert_eq!(values(&s), floats(0.25, 0.9));

    // undone before the plug-in answers: nothing is set
    let before = effect(&s);
    let closed = GATE.lock().unwrap();
    set(&mut s, "preset", json!("High"), false);
    s.execute("edit.undo", json!({})).unwrap();
    drop(closed);
    settle(&mut s);
    assert_eq!(effect(&s), before);

    // the menu changes even when the plug-in fails
    assert_eq!(set(&mut s, "preset", json!("Broken"), true)["plugin"]["error"], "no such preset");
    assert_eq!((effect(&s).params["preset"].value.clone(), values(&s)), (ParamValue::Choice(3), floats(0.25, 0.9)));
}

#[test]
fn a_missing_plugin_survives_saving_and_is_reported_by_an_export() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    let seq = s.state.active_sequence.unwrap();
    let clip = s.active_sequence().unwrap().video_tracks[0].items[0].id;
    let mut gone = filmcraft_project::find_effect("invert").unwrap().instance();
    gone.effect = "plugin:org.example.glow".into();
    gone.params.insert(PLUGIN_NAME.into(), Param::new(ParamValue::Text("Example Glow".into())));
    gone.params.insert("radius".into(), Param::new(ParamValue::Float(12.5)));
    let mut bridge = gone.clone();
    bridge.effect = "plugin:org.example.bridge".into();
    bridge.params.insert(PLUGIN_NAME.into(), Param::new(ParamValue::Text("Example Bridge".into())));
    let q = std::sync::Arc::make_mut(&mut s.project).sequence_mut(seq).unwrap();
    q.find_item_mut(clip).unwrap().1.effects.push(gone.clone());
    q.video_tracks[0].transitions = vec![filmcraft_project::Transition {
        id: filmcraft_project::TransitionId(9000),
        effect: bridge.clone(),
        start: Default::default(),
        duration: filmcraft_time::Tick(filmcraft_time::TICKS_PER_SECOND),
        from: None,
        to: Some(clip),
        align: Default::default(),
        reverse: false,
    }];

    let saved = dir.path().join("p.fcproj");
    let path = s.execute("file.saveAs", json!({"path": saved})).unwrap()["path"].as_str().map_or(saved.clone(), Into::into);
    let mut s = Session::default();
    s.execute("file.open", json!({"path": path})).unwrap();
    let kept = s.active_sequence().unwrap().find_item(clip).unwrap().1.effects.last().unwrap().clone();
    assert_eq!(kept, gone);
    assert_eq!(s.active_sequence().unwrap().video_tracks[0].transitions[0].effect, bridge);

    let out = s
        .execute("file.exportMedia", json!({"path": dir.path().join("o.png"), "format": "png", "range": "custom", "startSeconds": 0, "endSeconds": 0.1, "width": 64, "height": 36, "wait": true}))
        .unwrap();
    assert_eq!(
        out["result"]["warnings"],
        json!([
            "the transition Example Bridge was a plain cut: its plug-in is not installed",
            "the effect Example Glow was left out: its plug-in is not installed"
        ]),
        "{out}"
    );
}

#[test]
fn a_switched_off_transition_plays_as_a_cut_and_stays_off_when_saved() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    let seq = s.state.active_sequence.unwrap();
    let x = s.active_sequence().unwrap().video_tracks[0].transitions.iter().find(|x| x.from.is_some() && x.to.is_some()).unwrap().clone();
    let picture = |s: &Session, t| {
        let opts = filmcraft_render::RenderOptions { scale: 0.1, ..Default::default() };
        let provider = s.media.provider(s.project.clone(), s.services.clone());
        filmcraft_render::render_sequence_rgba8(&s.project, seq, t, opts, &provider).2
    };
    let quarter = x.start + x.duration.mul_ratio(1, 4);
    let on = picture(&s, quarter);
    let mut cut = Session { project: s.project.clone(), ..Default::default() };
    std::sync::Arc::make_mut(&mut cut.project).sequence_mut(seq).unwrap().video_tracks[0].transitions.retain(|t| t.id != x.id);
    let plain = picture(&cut, quarter);
    assert_ne!(on, plain, "the transition shows here");

    s.execute("sequence.setTransition", json!({"transition": x.id.0, "enabled": false})).unwrap();
    assert_eq!(picture(&s, quarter), plain);
    let path = dir.path().join("off.fcproj");
    let path = s.execute("file.saveAs", json!({"path": path})).unwrap()["path"].as_str().map_or(path.clone(), Into::into);
    let mut again = Session::default();
    again.execute("file.open", json!({"path": path})).unwrap();
    let kept = again.active_sequence().unwrap().video_tracks[0].transitions.iter().find(|t| t.id == x.id).unwrap().clone();
    assert!(!kept.effect.enabled);
    assert_eq!((kept.start, kept.duration, &kept.effect.params), (x.start, x.duration, &x.effect.params), "it keeps its place and settings");

    s.execute("sequence.setTransition", json!({"transition": x.id.0, "enabled": true})).unwrap();
    assert_eq!(picture(&s, quarter), on);
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(picture(&s, quarter), plain, "switching is undoable");
}
