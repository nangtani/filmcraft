//! Effects that are not compiled in: definitions registered while the app runs.
//!
//! A plug-in's effect gets an [`EffectDef`] like a built-in one, so the Effects panel, Effect
//! Controls, keyframes, presets and the commands need nothing special. Its id starts with
//! [`PLUGIN_PREFIX`]; a project that uses one keeps the instance and its values when the plug-in
//! is not installed, and [`missing_plugin`] tells that case apart from an unknown built-in.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{PoisonError, RwLock};

use super::{EffectDef, EffectInstance, effect_defs, find_effect};
use crate::keyframe::ParamValue;

/// Every plug-in effect id starts with this (`plugin:org.example.glow`).
pub const PLUGIN_PREFIX: &str = "plugin:";

/// Hidden per-instance text on plug-in effects: the effect's display name when it was applied, shown
/// while the plug-in is not installed. Not a declared parameter, so no command sets or resets it.
pub const PLUGIN_NAME: &str = "plugin_name";

/// A definition to register, with the defaults of its point parameters as fractions of the frame
/// (their [`ParamValue::Vec2`] default is "auto", see [`super::auto_point`]).
pub struct PluginEffect {
    pub def: EffectDef,
    pub points: Vec<(&'static str, (f64, f64))>,
    /// Number parameters whose default follows the picture's size: this much of its width plus this much of its
    /// height. The definition's own default is for where the size isn't known.
    pub sizes: Vec<(&'static str, (f64, f64))>,
    /// How many frames a new transition lasts when the plug-in asks for a length of its own.
    pub transition_frames: Option<u32>,
    pub buttons: Vec<PluginButton>,
    /// The text parameters that hold the path of a file.
    pub files: Vec<&'static str>,
}

/// A button among a plug-in effect's parameters. It has no value of its own: pressing it
/// (`effects.pressButton`) lets the plug-in change the parameters.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PluginButton {
    pub id: &'static str,
    pub label: &'static str,
    /// As [`super::ParamDef::group`].
    pub group: Option<&'static str>,
    /// How many of the definition's parameters come before it.
    pub at: usize,
}

struct Registered {
    def: &'static EffectDef,
    points: HashMap<&'static str, (f64, f64)>,
    sizes: Vec<(&'static str, (f64, f64))>,
    transition_frames: Option<u32>,
    buttons: &'static [PluginButton],
    files: Vec<&'static str>,
}

static PLUGINS: RwLock<Vec<Registered>> = RwLock::new(Vec::new());
static REVISION: AtomicU64 = AtomicU64::new(0);

/// Register plug-in effects; ids already taken, and ids without [`PLUGIN_PREFIX`], are skipped.
/// Returns how many were added. Definitions last until the app closes.
pub fn register_plugin_effects(effects: Vec<PluginEffect>) -> usize {
    let mut all = PLUGINS.write().unwrap_or_else(PoisonError::into_inner);
    let before = all.len();
    for PluginEffect { def, points, sizes, transition_frames, buttons, files } in effects {
        if def.id.starts_with(PLUGIN_PREFIX) && !all.iter().any(|r| r.def.id == def.id) {
            all.push(Registered {
                def: Box::leak(Box::new(def)),
                points: points.into_iter().collect(),
                sizes,
                transition_frames,
                buttons: Box::leak(buttons.into_boxed_slice()),
                files,
            });
        }
    }
    let added = all.len() - before;
    drop(all);
    if added > 0 {
        REVISION.fetch_add(1, Ordering::Release);
    }
    added
}

/// Moves when plug-in effects are registered: pictures rendered before may have left them out.
pub fn plugin_effects_revision() -> u64 {
    REVISION.load(Ordering::Acquire)
}

/// The length in frames the plug-in transition `id` asks to start with, if it asks for one.
pub fn preferred_transition_frames(id: &str) -> Option<u32> {
    PLUGINS.read().unwrap_or_else(PoisonError::into_inner).iter().find(|r| r.def.id == id)?.transition_frames
}

/// The buttons of the plug-in effect `id`, in the order the plug-in lists them.
pub fn plugin_buttons(id: &str) -> &'static [PluginButton] {
    if !id.starts_with(PLUGIN_PREFIX) {
        return &[];
    }
    PLUGINS.read().unwrap_or_else(PoisonError::into_inner).iter().find(|r| r.def.id == id).map_or(&[], |r| r.buttons)
}

/// Whether the text parameter `param` of the plug-in effect `id` holds the path of a file.
pub fn is_file_param(id: &str, param: &str) -> bool {
    id.starts_with(PLUGIN_PREFIX)
        && PLUGINS.read().unwrap_or_else(PoisonError::into_inner).iter().find(|r| r.def.id == id).is_some_and(|r| r.files.contains(&param))
}

/// The registered plug-in effects, in registration order.
pub fn plugin_effect_defs() -> Vec<&'static EffectDef> {
    PLUGINS.read().unwrap_or_else(PoisonError::into_inner).iter().map(|r| r.def).collect()
}

/// The built-in effects, then the registered plug-in effects.
pub fn all_effect_defs() -> impl Iterator<Item = &'static EffectDef> {
    effect_defs().iter().chain(plugin_effect_defs())
}

pub(super) fn find(id: &str) -> Option<&'static EffectDef> {
    if !id.starts_with(PLUGIN_PREFIX) {
        return None;
    }
    PLUGINS.read().unwrap_or_else(PoisonError::into_inner).iter().find(|r| r.def.id == id).map(|r| r.def)
}

pub(super) fn auto_point(effect: &str, param: &str) -> Option<(f64, f64)> {
    if !effect.starts_with(PLUGIN_PREFIX) {
        return None;
    }
    PLUGINS.read().unwrap_or_else(PoisonError::into_inner).iter().find(|r| r.def.id == effect)?.points.get(param).copied()
}

/// The number parameters of the plug-in effect `id` whose default follows the picture's size, with that default for a
/// picture of `size`.
pub fn sized_defaults(id: &str, size: (u32, u32)) -> Vec<(&'static str, f64)> {
    if !id.starts_with(PLUGIN_PREFIX) {
        return Vec::new();
    }
    let all = PLUGINS.read().unwrap_or_else(PoisonError::into_inner);
    let Some(r) = all.iter().find(|r| r.def.id == id) else { return Vec::new() };
    let sized = |&(param, (across, down)): &(&'static str, (f64, f64))| {
        let v = across * f64::from(size.0) + down * f64::from(size.1);
        match r.def.param(param)?.kind {
            crate::ParamKind::Float { min, max, .. } => Some((param, v.max(min).min(max))),
            _ => None,
        }
    };
    r.sizes.iter().filter_map(sized).collect()
}

/// What to call `e` in the interface: its definition's name, the name a missing plug-in had, or its id.
pub fn effect_label(e: &EffectInstance) -> &str {
    e.def().map(|d| d.name).or_else(|| missing_plugin(e)).unwrap_or(&e.effect)
}

/// The name of the plug-in effect `e` when that plug-in is not installed (or not loaded yet).
pub fn missing_plugin(e: &EffectInstance) -> Option<&str> {
    let id = e.effect.strip_prefix(PLUGIN_PREFIX)?;
    if find_effect(&e.effect).is_some() {
        return None;
    }
    Some(match e.params.get(PLUGIN_NAME).map(|p| &p.value) {
        Some(ParamValue::Text(name)) if !name.trim().is_empty() => name,
        _ => id,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::effect::{EffectKind, ParamDef, ParamKind, find_effect_by_name};
    use filmcraft_geom::Vec2;

    fn effect(id: &'static str, name: &'static str) -> PluginEffect {
        let at =
            ParamDef { id: "at", label: "At", kind: ParamKind::Point, default: ParamValue::Vec2(Vec2::new(f64::NAN, f64::NAN)), animatable: true, group: None };
        let kind = ParamKind::Float { min: 0.0, max: 90.0, soft_min: 0.0, soft_max: 90.0, unit: "", decimals: 2 };
        let size = |id| ParamDef { id, label: id, kind: kind.clone(), default: ParamValue::Float(7.0), animatable: true, group: None };
        let def = EffectDef {
            id,
            name,
            kind: EffectKind::Video,
            category: &["Video Effects", "Test"],
            params: vec![at, size("across"), size("up"), size("plain")],
            intrinsic: false,
            accelerated: false,
            float32: true,
            yuv: false,
        };
        PluginEffect {
            def,
            points: vec![("at", (0.25, 0.75))],
            sizes: vec![("across", (0.25, 0.0)), ("up", (0.0, 0.5))],
            transition_frames: None,
            buttons: vec![],
            files: vec![],
        }
    }

    #[test]
    fn registered_effects_are_found_and_keep_their_point_defaults() {
        let before = plugin_effects_revision();
        assert_eq!(register_plugin_effects(vec![effect("plugin:test.found", "Test Found"), effect("no_prefix", "No")]), 1);
        assert_eq!(register_plugin_effects(vec![effect("plugin:test.found", "Again")]), 0, "an id is registered once");
        assert!(plugin_effects_revision() > before);
        assert!(find_effect("no_prefix").is_none());
        assert_eq!(find_effect_by_name("test found").map(|d| d.id), Some("plugin:test.found"));
        assert!(all_effect_defs().any(|d| d.id == "plugin:test.found"));
        let mut e = find_effect("plugin:test.found").unwrap().instance();
        crate::resolve_auto_points(&mut e, (400, 200), (400, 200));
        assert_eq!(e.params["at"].value, ParamValue::Vec2(Vec2::new(100.0, 150.0)));
        assert!(missing_plugin(&e).is_none());

        // a size follows the picture, within its limits, until it is set
        let sizes = |e: &EffectInstance| ["across", "up", "plain"].map(|p| e.params[p].value.as_f64().unwrap());
        assert_eq!(sizes(&e), [90.0, 90.0, 7.0]);
        let mut small = find_effect("plugin:test.found").unwrap().instance();
        small.params.get_mut("up").unwrap().value = ParamValue::Float(3.0);
        crate::resolve_auto_points(&mut small, (200, 100), (200, 100));
        assert_eq!(sizes(&small), [50.0, 3.0, 7.0]);
    }

    #[test]
    fn an_instance_survives_without_its_plugin() {
        let mut e = effect("plugin:test.gone", "Test Gone").def.instance();
        crate::resolve_auto_points(&mut e, (100, 100), (100, 100));
        let back: EffectInstance = serde_json::from_str(&serde_json::to_string(&e).unwrap()).unwrap();
        assert_eq!(back, e);
        assert_eq!(missing_plugin(&back), Some("Test Gone"));
    }
}
