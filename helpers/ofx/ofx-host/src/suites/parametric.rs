//! `OfxParametricParameterSuiteV1`: the control points of curves, and their values.
//!
//! A plug-in sets the default points on the descriptor. Curves have no keyframes in FilmCraft, so
//! every function ignores the time it is given.

use std::ffi::c_int;
use std::sync::atomic::Ordering;

use crate::curves::{self, Points};
use crate::ffi::*;
use crate::instance::EffectObj;
use crate::params::{PKind, ParamObj};

/// The most control points a curve can have.
const MAX_POINTS: usize = 4096;

fn param<'a>(h: Handle) -> Result<&'a ParamObj, OfxStatus> {
    // SAFETY: handle from the plug-in.
    unsafe { ParamObj::from_handle(h) }.filter(|p| p.kind == PKind::Parametric).ok_or(K_STAT_ERR_BAD_HANDLE)
}

fn index(i: c_int, len: usize) -> Result<usize, OfxStatus> {
    usize::try_from(i).ok().filter(|i| *i < len).ok_or(K_STAT_ERR_BAD_INDEX)
}

/// The points of one curve.
fn curve(h: Handle, i: c_int) -> Result<Points, OfxStatus> {
    let mut all = curves::of(param(h)?);
    let i = index(i, all.len())?;
    Ok(all.swap_remove(i))
}

fn status(r: Result<(), OfxStatus>) -> OfxStatus {
    r.err().unwrap_or(K_STAT_OK)
}

/// # Safety
/// `out` is null or a valid out-pointer.
unsafe fn put<T>(out: *mut T, v: T) -> Result<(), OfxStatus> {
    if out.is_null() {
        return Err(K_STAT_ERR_BAD_HANDLE);
    }
    unsafe { *out = v };
    Ok(())
}

/// Change the points of one curve; it gets `None` when it has none of its own. Changed by a button, they go back to the project.
fn edit(h: Handle, i: c_int, change: impl FnOnce(&ParamObj, Option<Points>) -> Result<Points, OfxStatus>) -> Result<(), OfxStatus> {
    let p = param(h)?;
    let mut all = curves::own(p);
    let i = index(i, all.len())?;
    let mut points = change(p, all[i].take())?;
    points.sort_by(|a, b| a[0].total_cmp(&b[0]));
    all[i] = Some(points);
    p.set_values(curves::pack(&all));
    // SAFETY: the owner outlives its parameters.
    if unsafe { p.owner.as_ref() }.is_some_and(EffectObj::is_pressing) {
        p.edited.store(true, Ordering::Release);
    }
    Ok(())
}

fn finite(key: f64, value: f64) -> Result<[f64; 2], OfxStatus> {
    if key.is_finite() && value.is_finite() { Ok([key, value]) } else { Err(K_STAT_ERR_VALUE) }
}

extern "C" fn get_value(h: Handle, i: c_int, _time: f64, position: f64, out: *mut f64) -> OfxStatus {
    guard(|| {
        status(curve(h, i).and_then(|c| {
            let props = &param(h)?.props;
            let v = if curves::periodic(props) { curves::value_around(&c, curves::range(props), position) } else { curves::value_at(&c, position) };
            // SAFETY: out-pointers come from the plug-in, here and below.
            unsafe { put(out, v) }
        }))
    })
}

extern "C" fn get_n_control_points(h: Handle, i: c_int, _time: f64, out: *mut c_int) -> OfxStatus {
    guard(|| status(curve(h, i).and_then(|c| unsafe { put(out, c.len() as c_int) })))
}

extern "C" fn get_nth_control_point(h: Handle, i: c_int, _time: f64, nth: c_int, key: *mut f64, value: *mut f64) -> OfxStatus {
    guard(|| {
        status(curve(h, i).and_then(|c| {
            let [x, y] = c[index(nth, c.len())?];
            unsafe { put(key, x).and_then(|()| put(value, y)) }
        }))
    })
}

extern "C" fn set_nth_control_point(h: Handle, i: c_int, _time: f64, nth: c_int, key: f64, value: f64, _add_key: u8) -> OfxStatus {
    guard(|| {
        status(edit(h, i, |p, c| {
            let mut c = c.unwrap_or_else(|| curves::identity(&p.props));
            let nth = index(nth, c.len())?;
            c[nth] = finite(key, value)?;
            Ok(c)
        }))
    })
}

extern "C" fn add_control_point(h: Handle, i: c_int, _time: f64, key: f64, value: f64, _add_key: u8) -> OfxStatus {
    guard(|| {
        status(edit(h, i, |p, c| {
            let new = finite(key, value)?;
            let [a, b] = curves::range(&p.props);
            let mut c = c.unwrap_or_default();
            // one that is (nearly) there already is moved
            match c.iter().position(|p| (p[0] - key).abs() <= (b - a) * 1e-6) {
                Some(at) => c[at] = new,
                None if c.len() >= MAX_POINTS => return Err(K_STAT_ERR_MEMORY),
                None => c.push(new),
            }
            Ok(c)
        }))
    })
}

extern "C" fn delete_control_point(h: Handle, i: c_int, nth: c_int) -> OfxStatus {
    guard(|| {
        status(edit(h, i, |p, c| {
            let mut c = c.unwrap_or_else(|| curves::identity(&p.props));
            c.remove(index(nth, c.len())?);
            Ok(c)
        }))
    })
}

extern "C" fn delete_all_control_points(h: Handle, i: c_int) -> OfxStatus {
    guard(|| status(edit(h, i, |_, _| Ok(Vec::new()))))
}

/// The parametric parameter suite table.
pub static SUITE: OfxParametricParameterSuiteV1 = OfxParametricParameterSuiteV1 {
    get_value,
    get_n_control_points,
    get_nth_control_point,
    set_nth_control_point,
    add_control_point,
    delete_control_point,
    delete_all_control_points,
};
