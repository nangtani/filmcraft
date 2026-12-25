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
