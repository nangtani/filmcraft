//! The buttons of plug-in effects (`effects.pressButton`).
//!
//! Pressing one runs the plug-in's own code on the clip's picture at the playhead (an analysis, say)
//! in a background job, and saves the parameters it set as one undo step when it is done
//! ([`poll`]). An animated parameter gets a keyframe where the button was pressed. The values belong
//! to the settings they were worked out from: when those changed meanwhile, nothing is saved.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use filmcraft_project::effect::{PluginButton, plugin_buttons};
use filmcraft_project::{ClipId, EffectInstance, ItemId, Param, ParamValue};
use filmcraft_time::Tick;
use serde_json::{Value, json};

use crate::commands::{CommandSpec, bad, bool_p, clip_p, has_seq, str_p};
use crate::{EngineError, Result, Session};

const COMMAND: &str = "effects.pressButton";

/// The parameters a press set, and what the plug-in tells the user.
pub(crate) type Outcome = std::result::Result<(Vec<(String, ParamValue)>, Option<String>), String>;

/// A button being pressed.
pub struct PendingPress {
    pub job: u64,
    seq: ItemId,
    clip: ClipId,
    effect: usize,
    button: &'static PluginButton,
    /// `Session::document_epoch` when the job started: ids mean something else in another project.
    epoch: u64,
    /// The effect as it was when the button was pressed.
    pressed: Value,
    /// Where an animated parameter gets its keyframe.
    at: Tick,
    /// Stops the rendering of the frames the plug-in asks for.
    stop: Arc<AtomicBool>,
    outcome: Arc<Mutex<Option<Outcome>>>,
}

pub(crate) fn commands() -> Vec<CommandSpec> {
    vec![CommandSpec {
        id: COMMAND,
        label: "Press Effect Button",
        menu: &[],
        shortcut: None,
        params: r#"{"clip":id,"effect":index|id,"button":str (a plug-in effect's button, see effects.list),"wait":bool=false}"#,
        enabled: has_seq,
        run: press,
        journal: true,
        named: crate::commands::NamedKeys::NONE,
    }]
}

/// The effect's settings, to compare. Whether it is switched on makes no difference to a button.
fn settings(e: &EffectInstance) -> Value {
    serde_json::to_value(EffectInstance { enabled: true, ..e.clone() }).unwrap_or_default()
}

/// Where the effect of `p` is now: effects before it may have come or gone. `None` when it is gone or
/// its settings changed.
fn resolve(s: &Session, p: &PendingPress) -> Option<usize> {
    if p.epoch != s.document_epoch {
        return None;
    }
    let (_, it) = s.project.sequence(p.seq)?.find_item(p.clip)?;
    let same = |e: &EffectInstance| settings(e) == p.pressed;
    if it.effects.get(p.effect).is_some_and(same) {
        return Some(p.effect);
    }
    let mut found = it.effects.iter().enumerate().filter(|(_, e)| same(e)).map(|(i, _)| i);
    let first = found.next()?;
    found.next().is_none().then_some(first)
}

/// The button of the clip's effect that is being pressed.
pub fn running(s: &Session, clip: ClipId, effect: usize) -> Option<&'static str> {
    s.button_jobs.iter().find(|p| p.clip == clip && resolve(s, p) == Some(effect)).map(|p| p.button.id)
}

fn press(s: &mut Session, p: &Value) -> Result<Value> {
    let clip = clip_p(p, "clip").ok_or_else(|| bad(COMMAND, "need `clip`"))?;
    let button = str_p(p, "button").ok_or_else(|| bad(COMMAND, "need `button`"))?;
    let seq = s.state.active_sequence.ok_or(EngineError::NoSequence)?;
    let (_, item) = s.active_sequence().ok_or(EngineError::NoSequence)?.find_item(clip).ok_or_else(|| bad(COMMAND, "no such clip"))?;
    let effect = match p.get("effect") {
        Some(Value::Number(n)) => n.as_u64().map(|n| n as usize),
        Some(Value::String(id)) => item.effects.iter().position(|e| &e.effect == id),
        _ => None,
    };
    let (effect, e) = effect.and_then(|i| Some((i, item.effects.get(i)?))).ok_or_else(|| bad(COMMAND, "no such effect on that clip"))?;
    let button = plugin_buttons(&e.effect)
        .iter()
        .find(|b| b.id == button)
        .ok_or_else(|| bad(COMMAND, format!("the effect {} has no button `{button}`", filmcraft_project::effect::effect_label(e))))?;
    if crate::stabilizer::media_offline(s, item.item) {
        return Err(bad(COMMAND, "the clip's media is offline: relink it first"));
    }
    if running(s, clip, effect).is_some() {
        return Err(bad(COMMAND, "a button of this effect is still running"));
    }
    // like a parameter edit, a press with the playhead elsewhere is about the clip's nearest frame
    let t = s.playhead().clamp(item.start, (item.end() - Tick(1)).max(item.start));
    let (pressed, at, name) = (settings(e), item.effect_time_at(t), item.name.clone());

    let id = s.next_job_id();
    let label = format!("{} ({name})", button.label);
    let job = crate::Job { id, kind: crate::JobKind::Other, label, progress: Default::default(), result: Default::default() };
    job.progress.total.store(1, Ordering::Relaxed);
    let outcome: Arc<Mutex<Option<Outcome>>> = Arc::default();
    let stop: Arc<AtomicBool> = Arc::default();
    let run = {
        let (project, provider) = (s.project.clone(), s.media.provider(s.project.clone(), s.services.clone()));
        let (progress, outcome, stop) = (job.progress.clone(), outcome.clone(), stop.clone());
        move || {
            let done = filmcraft_media::cancel::with_cancel(&stop, || run_button(&project, seq, clip, effect, button.id, t, &provider));
            *outcome.lock().unwrap_or_else(PoisonError::into_inner) = Some(done);
            // [`poll`] says how it went, once it has saved the values
            progress.finished.store(true, Ordering::Release);
        }
    };
    let run = crate::export_tools::guard_job(job.progress.clone(), job.result.clone(), run);
    s.jobs.push(job);
    s.button_jobs.push(PendingPress { job: id, seq, clip, effect, button, epoch: s.document_epoch, pressed, at, stop, outcome });
    if bool_p(p, "wait").unwrap_or(false) {
        run();
        return finish(s, id).unwrap_or_else(|| Err(EngineError::Other("the button's job is gone".into())));
    }
    if let Err(e) = crate::export_tools::spawn_job(s, id, "filmcraft-plugin-button", run) {
        s.jobs.retain(|j| j.id != id);
        s.button_jobs.retain(|p| p.job != id);
        return Err(e);
    }
    Ok(json!({"job": id, "clip": clip.0, "effect": effect, "poll": "jobs.list", "cancel": "jobs.cancel"}))
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn run_button(
    project: &filmcraft_project::Project,
    seq: ItemId,
    clip: ClipId,
    effect: usize,
    button: &str,
    t: Tick,
    sources: &dyn filmcraft_render::SourceProvider,
) -> Outcome {
    filmcraft_render::plugin_fx::press(project, seq, clip, effect, button, t, sources).map(|p| (p.changed, p.message))
}

/// The browser build has no plug-ins, so no buttons either.
#[cfg(target_arch = "wasm32")]
pub(crate) fn run_button(
    _: &filmcraft_project::Project,
    _: ItemId,
    _: ClipId,
    _: usize,
    _: &str,
    _: Tick,
    _: &dyn filmcraft_render::SourceProvider,
) -> Outcome {
    Err("plug-ins are not available in the browser build".into())
}

/// `jobs.cancel` also stops a button's job; the plug-in itself can't be interrupted, so its result is
/// dropped when it is done.
pub fn cancel_job(s: &Session, id: u64) {
    if let Some(p) = s.button_jobs.iter().find(|p| p.job == id) {
        p.stop.store(true, Ordering::Relaxed);
    }
}

/// Save the values of the buttons that are done, and say what went wrong with the others.
pub fn poll(s: &mut Session) {
    let done = |s: &Session, id| s.jobs.iter().find(|j| j.id == id).is_none_or(|j| j.progress.finished.load(Ordering::Acquire));
    let finished: Vec<u64> = s.button_jobs.iter().map(|p| p.job).filter(|id| done(s, *id)).collect();
    for id in finished {
        let label = s.button_jobs.iter().find(|p| p.job == id).map_or("", |p| p.button.label);
        // a job of a project that was closed ends as quietly as a cancelled one
        let quiet = s.button_jobs.iter().any(|p| p.job == id && p.epoch != s.document_epoch);
        let cancelled = quiet || s.jobs.iter().find(|j| j.id == id).is_none_or(|j| j.progress.cancel.load(Ordering::Relaxed));
        if let Some(Err(e)) = finish(s, id)
            && !cancelled
        {
            s.error_toast(COMMAND, format!("{label}: {e}"));
        }
    }
}

/// Settle the finished job `id`: save what the plug-in set and publish the job's result.
fn finish(s: &mut Session, id: u64) -> Option<Result<Value>> {
    let pos = s.button_jobs.iter().position(|p| p.job == id)?;
    // found before it leaves the list
    let effect = resolve(s, &s.button_jobs[pos]);
    let p = s.button_jobs.remove(pos);
    let progress = s.jobs.iter().find(|j| j.id == id).map(|j| j.progress.clone());
    let cancelled = progress.as_ref().is_some_and(|p| p.cancel.load(Ordering::Relaxed));
    let outcome = p.outcome.lock().unwrap_or_else(PoisonError::into_inner).take();
    let saved = match outcome {
        _ if cancelled => Err("stopped".to_string()),
        // the thread died: its guard has said why
        None => Err(progress.as_ref().and_then(|p| p.error.lock().unwrap_or_else(PoisonError::into_inner).clone()).unwrap_or_else(|| "it failed".into())),
        Some(Err(e)) => Err(e),
        Some(Ok((changed, message))) => match effect {
            None => Err("the effect was changed or removed while it ran, so its result was not used".into()),
            Some(effect) => save(s, &p, effect, &changed).map(|()| {
                if let Some(m) = &message {
                    s.toast(format!("{}: {m}", p.button.label));
                } else if changed.is_empty() {
                    s.toast(format!("{} changed no settings", p.button.label));
                }
                let ids: Vec<&str> = changed.iter().map(|(id, _)| id.as_str()).collect();
                json!({"job": id, "clip": p.clip.0, "effect": effect, "changed": ids, "message": message})
            }),
        },
    };
    if let Some(job) = s.jobs.iter().find(|j| j.id == id) {
        let text = saved.as_ref().map_or_else(Clone::clone, |_| "Done".to_string());
        *job.progress.status.lock().unwrap_or_else(PoisonError::into_inner) = text;
        if saved.is_ok() {
            job.progress.done.store(1, Ordering::Relaxed);
        }
        *job.result.lock().unwrap_or_else(PoisonError::into_inner) = Some(match &saved {
            Ok(_) => Ok(filmcraft_export::Report::default()),
            Err(e) => Err(e.clone()),
        });
    }
    Some(saved.map_err(EngineError::Other))
}

/// Set the parameters `changed` on the effect, as one undo step.
fn save(s: &mut Session, p: &PendingPress, effect: usize, changed: &[(String, ParamValue)]) -> std::result::Result<(), String> {
    if changed.is_empty() {
        return Ok(());
    }
    s.edit(p.button.label, |project, _| {
        let e = project.sequence_mut(p.seq).and_then(|q| q.find_item_mut(p.clip)).and_then(|(_, it)| it.effects.get_mut(effect));
        let e = e.ok_or_else(|| bad(COMMAND, "the effect is gone"))?;
        for (id, value) in changed {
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
    .map_err(|e| e.to_string())
}
