//! Plug-in effects that are not installed: the project keeps them, and an export says so.

use crate::Session;
use filmcraft_project::effect::{PLUGIN_NAME, PluginEffect, find_effect, register_plugin_effects};
use filmcraft_project::{EffectDef, Param, ParamValue, TrackKind};
use serde_json::json;

#[test]
fn a_plugin_transition_starts_at_the_length_it_asks_for() {
    const SHORT: &str = "plugin:org.example.short";
    const SILENT: &str = "plugin:org.example.silent";
    let plugin = |id, transition_frames| {
        let def = EffectDef { id, name: id, params: Vec::new(), ..find_effect("cross_dissolve").unwrap().clone() };
        PluginEffect { def, points: Vec::new(), transition_frames }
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
