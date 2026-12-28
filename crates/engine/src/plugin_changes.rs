//! Plug-in effects hear that the user changed one of their parameters, and may set others: a preset
//! menu fills in the settings of the preset.
//!
//! The plug-in runs in the background, as it does for a button ([`crate::plugin_buttons`]), and what it
//! set joins the undo step of the change ([`poll`]). A parameter that was changed again meanwhile keeps
//! its newer value. An animated parameter gets a keyframe where the change was made.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use filmcraft_project::{ClipId, EffectInstance, ItemId, Param, ParamValue};
use filmcraft_time::Tick;
use serde_json::{Value, json};

use crate::plugin_buttons::{Outcome, run_button};
use crate::{EngineError, Session, panels};

/// The label of the undo step of `effects.setParam`, which this joins.
const LABEL: &str = "Change Effect Parameter";
const SOURCE: &str = "effects.setParam";

/// A parameter about to change that the plug-in wants to hear about ([`before`]).
pub(crate) struct Heard {
    clip: ClipId,
    effect: usize,
    param: String,
    old: Option<Param>,
}

/// A change a plug-in is being told of.
pub struct PendingChange {
    seq: ItemId,
    clip: ClipId,
    effect: usize,
    param: String,
    /// `Session::document_epoch` when it was made: ids mean something else in another project.
    epoch: u64,
    /// The effect right after the change.
    told: EffectInstance,
    /// Where an animated parameter gets its keyframe.
    at: Tick,
    /// The merge key of the change's undo step.
    step: String,
    /// Stops the rendering of the frames the plug-in asks for.
    stop: Arc<AtomicBool>,
    outcome: Arc<Mutex<Option<Outcome>>>,
}

fn effect_of(s: &Session, seq: ItemId, clip: ClipId, effect: usize) -> Option<&EffectInstance> {
    s.project.sequence(seq)?.find_item(clip)?.1.effects.get(effect)
}

#[cfg(not(target_arch = "wasm32"))]
fn hears(effect: &str, param: &str) -> bool {
    filmcraft_render::plugin_fx::hears(effect, param)
}

/// The browser build has no plug-ins.
#[cfg(target_arch = "wasm32")]
fn hears(_: &str, _: &str) -> bool {
    false
}

/// To call before `param` of the effect changes: `Some` when its plug-in wants to hear about it.
pub(crate) fn before(s: &Session, clip: ClipId, effect: usize, param: &str) -> Option<Heard> {
    let e = effect_of(s, s.state.active_sequence?, clip, effect)?;
    hears(&e.effect, param).then(|| Heard { clip, effect, param: param.into(), old: e.param(param).cloned() })
}

/// Tell the plug-in that the parameter changed at timeline `at` (default: the playhead). With `wait`
/// this returns what it set; else [`poll`] saves that later. `None` when there is nothing to tell.
pub(crate) fn tell(s: &mut Session, heard: Heard, at: Option<Tick>, wait: bool) -> Option<Value> {
    let Heard { clip, effect, param, old } = heard;
    let seq = s.state.active_sequence?;
    let (_, item) = s.project.sequence(seq)?.find_item(clip)?;
    let told = item.effects.get(effect)?.clone();
    if told.param(&param) == old.as_ref() || crate::stabilizer::media_offline(s, item.item) {
        return None;
    }
    let shown = |t: Tick| t.clamp(item.start, (item.end() - Tick(1)).max(item.start));
    let (t, at) = (shown(at.unwrap_or_else(|| s.playhead())), item.effect_time_at(at.unwrap_or_else(|| shown(s.playhead()))));

    // a newer change of the same parameter replaces the one still being told
    s.plugin_changes.retain(|p| {
        let same = (p.seq, p.clip, p.effect, p.param.as_str()) == (seq, clip, effect, param.as_str());
        if same {
            p.stop.store(true, Ordering::Relaxed);
        }
        !same
    });
    let step = s.history.merge_key.get_or_insert_with(|| format!("pluginChange:{}:{effect}:{param}", clip.0)).clone();
    let (outcome, stop): (Arc<Mutex<Option<Outcome>>>, Arc<AtomicBool>) = Default::default();
    let run = {
        let (project, provider) = (s.project.clone(), s.media.provider(s.project.clone(), s.services.clone()));
        let (outcome, stop, param) = (outcome.clone(), stop.clone(), param.clone());
        move || {
            let work = || run_button(&project, seq, clip, effect, &param, t, &provider);
            let done = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| filmcraft_media::cancel::with_cancel(&stop, work)));
            *outcome.lock().unwrap_or_else(PoisonError::into_inner) = Some(done.unwrap_or_else(|_| Err("it failed".into())));
        }
    };
    let pending = PendingChange { seq, clip, effect, param, epoch: s.document_epoch, told, at, step, stop, outcome };
    if wait {
        run();
        return Some(finish(s, pending));
    }
    match std::thread::Builder::new().name("filmcraft-plugin-change".into()).spawn(run) {
        Ok(_) => s.plugin_changes.push(pending),
        Err(e) => s.log.push(panels::Level::Warning, SOURCE, format!("could not tell the plug-in of the change: {e}")),
    }
    None
}

/// Save what the plug-ins that are done set.
pub fn poll(s: &mut Session) {
    // in the order the changes were made
    while let Some(i) = s.plugin_changes.iter().position(|p| p.outcome.lock().unwrap_or_else(PoisonError::into_inner).is_some()) {
        let p = s.plugin_changes.remove(i);
        finish(s, p);
    }
}

/// Where the effect of `p` is now, if the parameter still has the value the plug-in was told.
fn resolve(s: &Session, p: &PendingChange) -> Option<usize> {
    if p.epoch != s.document_epoch {
        return None;
    }
    let effects = &s.project.sequence(p.seq)?.find_item(p.clip)?.1.effects;
    let same = |e: &EffectInstance| e.effect == p.told.effect && e.param(&p.param) == p.told.param(&p.param);
    if effects.get(p.effect).is_some_and(same) {
        return Some(p.effect);
    }
    // effects before it may have come or gone
    let mut found = effects.iter().enumerate().filter(|(_, e)| same(e)).map(|(i, _)| i);
    let first = found.next()?;
    found.next().is_none().then_some(first)
}

fn finish(s: &mut Session, p: PendingChange) -> Value {
    let name = filmcraft_project::effect::effect_label(&p.told).to_string();
    let outcome = p.outcome.lock().unwrap_or_else(PoisonError::into_inner).take();
    let Some(effect) = resolve(s, &p) else { return json!({"changed": []}) };
    let saved = outcome.unwrap_or_else(|| Err("it failed".into())).and_then(|(changed, message)| Ok((save(s, &p, effect, changed)?, message)));
    match saved {
        Ok((changed, message)) => {
            if let Some(m) = &message {
                s.toast(format!("{name}: {m}"));
            }
            json!({"changed": changed, "message": message})
        }
        Err(e) => {
            // the change itself is made, so this is no error of the command
            s.log.push(panels::Level::Warning, SOURCE, format!("{name}: {e}"));
            json!({"changed": [], "error": e})
        }
    }
}

/// Set the parameters `changed` that are still as the plug-in saw them. Returns their ids.
fn save(s: &mut Session, p: &PendingChange, effect: usize, mut changed: Vec<(String, ParamValue)>) -> std::result::Result<Vec<String>, String> {
    let now = effect_of(s, p.seq, p.clip, effect).ok_or("the effect is gone")?;
    changed.retain(|(id, _)| now.params.get(id) == p.told.params.get(id));
    if changed.is_empty() {
        return Ok(Vec::new());
    }
    s.edit_merged(LABEL, &p.step, |project, _| {
        let e = project.sequence_mut(p.seq).and_then(|q| q.find_item_mut(p.clip)).and_then(|(_, it)| it.effects.get_mut(effect));
        let e = e.ok_or_else(|| EngineError::Other("the effect is gone".into()))?;
        for (id, value) in &changed {
            match e.params.get_mut(id) {
                Some(param) => param.set_at(p.at, value.clone()),
                // the plug-in's own data, or a parameter newer than the project
                None => {
                    e.params.insert(id.clone(), Param::new(value.clone()));
                }
            }
        }
        Ok(())
    })
    .map_err(|e| e.to_string())?;
    Ok(changed.into_iter().map(|(id, _)| id).collect())
}
