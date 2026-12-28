//! A plug-in's file parameter in Effect Controls: the menu that fills it in from the project.
//!
//! With `FILMCRAFT_UI_SHOTS=<dir>` the test also renders the UI with wgpu and writes PNGs there.

use std::sync::Arc;

use filmcraft_project::effect::{PluginEffect, find_effect, register_plugin_effects};
use filmcraft_project::{EffectDef, ItemId, ItemKind, MediaRef, ParamDef, ParamKind, ParamValue};
use serde_json::json;

use crate::support::{Drive, Launch, bars_and_subclip, builder, driver, save_shot, with_shots};

driver!(Driver);

const EFFECT: &str = "plugin:org.example.file-param";
const FIELD: &str = "effectControls.plugin:org.example.file-param.scene";

#[test]
fn a_plugins_file_is_chosen_from_the_project() {
    let text = |id, label| ParamDef { id, label, kind: ParamKind::Text, default: ParamValue::Text(String::new()), animatable: false, group: None };
    let params = vec![text("scene", "Scene Picture"), text("note", "Note")];
    let def = EffectDef { id: EFFECT, name: "File Param", params, ..find_effect("invert").unwrap().clone() };
    register_plugin_effects(vec![PluginEffect { def, points: vec![], sizes: vec![], transition_frames: None, buttons: vec![], files: vec!["scene"] }]);

    let (mut session, bars, _) = bars_and_subclip((640, 360), (0, 50), false);
    let project = Arc::make_mut(&mut session.project);
    let template = project.item(bars).unwrap().clone();
    // two rooms with the same name, and one item whose file has no picture
    for (id, name, path, picture) in
        [(9001, "room.exr", "C:\\day\\room.exr", true), (9002, "room.exr", "C:\\night\\room.exr", true), (9003, "Voice", "C:\\day\\voice.wav", false)]
    {
        let mut item = template.clone();
        (item.id, item.name) = (ItemId(id), name.to_owned());
        let ItemKind::Media(media) = &mut item.kind else { panic!("bars are media") };
        media.media = MediaRef::File { path: path.to_owned() };
        if !picture {
            media.info.video = None;
        }
        project.items.insert(item.id, item);
    }
    session.execute("timeline.place", json!({"item": bars.0, "time": 0})).unwrap();

    let mut d = Driver::open(session, with_shots(builder()));
    let clip = d.exec("sequence.inspect", json!({}))["video"][0]["items"][0]["clip"].as_u64().unwrap();
    d.exec("timeline.select", json!({"clips": [clip]}));
    d.exec("effects.apply", json!({"clips": [clip], "effect": EFFECT}));
    d.ok("ui.panel.show", json!({"panel": "EffectControls"}));
    d.ok("ui.set", json!({"focused": "EffectControls"}));
    d.ok("ui.menu.invoke", json!({"id": "window.maximizeFrame"}));
    d.frames(4);
    let scene = |d: &Driver| {
        let session = &d.harness.state().session;
        let item = session.active_sequence().unwrap().find_item(filmcraft_project::ClipId(clip)).unwrap().1.clone();
        match &item.effect(EFFECT).unwrap().param("scene").unwrap().value {
            ParamValue::Text(path) => path.clone(),
            other => panic!("{other:?}"),
        }
    };
    let menu = format!("{FIELD}.project");
    assert!(d.element_rect(FIELD).is_some(), "the path can still be typed");
    assert!(d.element_rect("effectControls.plugin:org.example.file-param.note.project").is_none(), "plain text has no menu");

    d.ok("ui.click", json!({"id": menu}));
    d.frames(3);
    save_shot(&mut d, 4, "plugin-file-menu.png");
    let shown = d.ok("ui.elements", json!({"prefix": format!("{menu}.file.")}));
    let ids: Vec<&str> = shown.as_array().unwrap().iter().filter_map(|e| e["id"].as_str()).collect();
    assert!(!ids.iter().any(|id| id.contains("voice")), "only items with a picture: {ids:?}");
    d.ok("ui.click", json!({"id": format!("{menu}.file.C:\\night\\room.exr")}));
    d.frames(3);
    save_shot(&mut d, 4, "plugin-file-chosen.png");
    assert_eq!(scene(&d), "C:\\night\\room.exr");
    d.exec("edit.undo", json!({}));
    assert_eq!(scene(&d), "", "choosing is one undo step");
}
