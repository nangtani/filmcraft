//! The curves of a parametric parameter (`kOfxParamTypeParametric`): one per dimension, each a list
//! of control points in the plug-in's own units, rising in x.
//!
//! A [`ParamObj`] keeps them packed as numbers (`[count, x, y, x, y, ..., count, ...]`), so they
//! compare and copy like any other value. A curve without points of its own (a count of -1, or not
//! there) is the standard's default, the identity over the parameter's range. The first point that a
//! plug-in adds to one replaces that default: plug-ins count on it, giving only the points they want.

use crate::ffi::{PP_PARAMETRIC_DIMENSION, PP_PARAMETRIC_PERIODIC, PP_PARAMETRIC_RANGE};
use crate::params::ParamObj;
use crate::props::{PVal, PropSet, as_double};

/// Control points as `[x, y]`.
pub type Points = Vec<[f64; 2]>;

/// The most curves one parameter can have.
const MAX_CURVES: i32 = 64;

/// How many curves the parameter has.
pub fn dimension(props: &PropSet) -> usize {
    props.int(PP_PARAMETRIC_DIMENSION).unwrap_or(1).clamp(1, MAX_CURVES) as usize
}

/// The range of x.
pub fn range(props: &PropSet) -> [f64; 2] {
    let r = props.all(PP_PARAMETRIC_RANGE);
    match (r.first().and_then(as_double), r.get(1).and_then(as_double)) {
        (Some(a), Some(b)) if a.is_finite() && b.is_finite() && a < b => [a, b],
        _ => [0.0, 1.0],
    }
}

/// Whether x goes round (a hue), so that a curve goes on from the end of its range at the start.
pub fn periodic(props: &PropSet) -> bool {
    props.flag(PP_PARAMETRIC_PERIODIC, false)
}

/// Where red is on a curve that goes round. OpenFX doesn't say: over 0 to 6 it is at 1, with yellow at 2 and magenta at
/// 0, as the hue curves of openfx-misc have it (and Nuke's); otherwise at the start.
pub fn red_at(props: &PropSet) -> Option<f64> {
    let range = range(props);
    periodic(props).then_some(if range == [0.0, 6.0] { 1.0 } else { range[0] })
}

/// The curve that has no points of its own.
pub fn identity(props: &PropSet) -> Points {
    let [a, b] = range(props);
    vec![[a, a], [b, b]]
}

pub fn pack(curves: &[Option<Points>]) -> Vec<PVal> {
    let numbers = curves.iter().flat_map(|c| {
        let count = c.as_ref().map_or(-1.0, |c| c.len() as f64);
        std::iter::once(count).chain(c.iter().flatten().flatten().copied())
    });
    numbers.map(PVal::Double).collect()
}

/// The curves in `vals`, which [`pack`] made.
pub fn unpack(vals: &[PVal]) -> Vec<Option<Points>> {
    let mut rest = vals.iter().map(|v| as_double(v).unwrap_or(0.0));
    let mut out = Vec::new();
    while let Some(n) = rest.next() {
        out.push((n >= 0.0).then(|| (0..n as usize).map_while(|_| Some([rest.next()?, rest.next()?])).collect()));
    }
    out
}

/// The curves of `p`, `None` for those without points of their own.
pub fn own(p: &ParamObj) -> Vec<Option<Points>> {
    let mut curves = unpack(&p.values());
    curves.resize(dimension(&p.props), None);
    curves
}

/// The curves of `p`.
pub fn of(p: &ParamObj) -> Vec<Points> {
    own(p).into_iter().map(|c| c.unwrap_or_else(|| identity(&p.props))).collect()
}

/// The range of y a graph of the curve `points` shows. OpenFX has no property for it, so it goes by
/// the plug-in's default: from 0 (or lower) to its highest value (at least 1), and a flat line has
/// at least as much room above it as below.
pub fn shown_values(points: &[[f64; 2]]) -> [f64; 2] {
    let lo = points.iter().map(|p| p[1]).fold(f64::INFINITY, f64::min);
    let hi = points.iter().map(|p| p[1]).fold(f64::NEG_INFINITY, f64::max);
    if !(lo.is_finite() && hi.is_finite()) {
        [0.0, 1.0]
    } else if lo == hi && lo == 0.0 {
        [-1.0, 1.0]
    } else if lo == hi {
        if lo > 0.0 { [0.0, (2.0 * lo).max(1.0)] } else { [2.0 * lo, 0.0] }
    } else {
        [lo.min(0.0), hi.max(1.0)]
    }
}

/// As [`value_at`], for an x that goes round over `range`.
pub fn value_around(points: &[[f64; 2]], range: [f64; 2], x: f64) -> f64 {
    let period = range[1] - range[0];
    if points.is_empty() || !x.is_finite() {
        return value_at(points, x);
    }
    let mut padded: Points = [-period, 0.0, period].iter().flat_map(|shift| points.iter().map(move |p| [p[0] + shift, p[1]])).collect();
    // the last point can be the first one again
    padded.sort_by(|a, b| a[0].total_cmp(&b[0]));
    padded.dedup_by(|a, b| a[0] - b[0] < period * 1e-9);
    value_at(&padded, range[0] + (x - range[0]).rem_euclid(period))
}

/// The curve through `points` at `x`: the monotone cubic (Fritsch–Carlson) that FilmCraft's curve
/// graph draws, flat past the end points. No points are the identity.
pub fn value_at(points: &[[f64; 2]], x: f64) -> f64 {
    let (Some(first), Some(last)) = (points.first(), points.last()) else { return x };
    if x.is_nan() || x <= first[0] {
        return first[1];
    }
    if x >= last[0] {
        return last[1];
    }
    // first[0] < x < last[0], so there are points on both sides
    let i = points.partition_point(|p| p[0] <= x) - 1;
    let slope = |k: usize| (points[k + 1][1] - points[k][1]) / (points[k + 1][0] - points[k][0]).max(1e-9);
    let segments = points.len() - 1;
    let d = slope(i);
    if d == 0.0 {
        return points[i][1];
    }
    // the tangents at both ends of the segment, limited so that it doesn't overshoot
    let tangent = |k: usize| {
        if k == 0 {
            slope(0)
        } else if k == segments {
            slope(segments - 1)
        } else {
            let (a, b) = (slope(k - 1), slope(k));
            if a * b <= 0.0 { 0.0 } else { (a + b) / 2.0 }
        }
    };
    // Limiting one segment can lower the tangent the next one starts with, so go through them in order.
    let mut t: Vec<f64> = (0..=segments).map(tangent).collect();
    for k in 0..segments {
        let d = slope(k);
        if d == 0.0 {
            (t[k], t[k + 1]) = (0.0, 0.0);
            continue;
        }
        let (a, b) = (t[k] / d, t[k + 1] / d);
        let h = a.hypot(b);
        if h > 3.0 {
            (t[k], t[k + 1]) = (3.0 / h * a * d, 3.0 / h * b * d);
        }
    }
    let width = points[i + 1][0] - points[i][0];
    let u = (x - points[i][0]) / width;
    let (u2, u3) = (u * u, u * u * u);
    (2.0 * u3 - 3.0 * u2 + 1.0) * points[i][1] + (u3 - 2.0 * u2 + u) * width * t[i] + (3.0 * u2 - 2.0 * u3) * points[i + 1][1] + (u3 - u2) * width * t[i + 1]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn curves_pack_and_unpack() {
        let curves = vec![Some(vec![[0.0, 1.0], [6.0, 2.0]]), Some(vec![]), None, Some(vec![[0.5, 0.25]])];
        assert_eq!(unpack(&pack(&curves)), curves);
        // cut short: no panic
        assert_eq!(unpack(&pack(&curves)[..4]), [Some(vec![[0.0, 1.0]])]);
        assert!(unpack(&[]).is_empty());
    }

    #[test]
    fn a_curve_goes_through_its_points_and_never_overshoots() {
        let c = [[0.0, 0.0], [0.4, 0.9], [0.5, 0.9], [2.0, 1.0]];
        for p in c {
            assert!((value_at(&c, p[0]) - p[1]).abs() < 1e-12);
        }
        let mut last = 0.0;
        for i in 0..=1000 {
            let y = value_at(&c, 2.0 * f64::from(i) / 1000.0);
            assert!((last - 1e-12..=1.0).contains(&y));
            last = y;
        }
        // flat past its ends
        assert_eq!((value_at(&c, -1.0), value_at(&c, 9.0)), (0.0, 1.0));
        // a straight line stays one; no points are the identity
        assert!((value_at(&[[0.0, 0.0], [1.0, 1.0]], 0.3) - 0.3).abs() < 1e-12);
        assert_eq!(value_at(&[], 0.3), 0.3);
        assert_eq!(value_at(&[[0.5, 0.7]], 0.3), 0.7);
    }

    #[test]
    fn a_hue_curve_goes_round() {
        let c = [[0.0, 1.0], [5.0, 0.0]];
        let at = |x| value_around(&c, [0.0, 6.0], x);
        assert!((at(0.0) - 1.0).abs() < 1e-12 && at(5.0).abs() < 1e-12);
        assert!((at(5.5) - 0.5).abs() < 1e-12, "between the last point and the first");
        assert!((at(6.0) - at(0.0)).abs() < 1e-12 && (at(-0.5) - at(5.5)).abs() < 1e-12);
        // with a point at both ends of the range
        assert!((value_around(&[[0.0, 1.0], [6.0, 1.0]], [0.0, 6.0], 3.0) - 1.0).abs() < 1e-12);
    }

    #[test]
    fn a_graph_shows_the_room_around_the_default() {
        assert_eq!(shown_values(&[[0.0, 0.0], [1.0, 1.0]]), [0.0, 1.0]);
        // a gain of 1 everywhere: in the middle
        assert_eq!(shown_values(&[[0.0, 1.0], [6.0, 1.0]]), [0.0, 2.0]);
        assert_eq!(shown_values(&[[0.0, 0.1], [6.0, 0.1]]), [0.0, 1.0]);
        assert_eq!(shown_values(&[[0.0, 0.0], [1.0, 0.0]]), [-1.0, 1.0]);
        assert_eq!(shown_values(&[[0.0, -2.0], [1.0, 0.5]]), [-2.0, 1.0]);
        assert_eq!(shown_values(&[]), [0.0, 1.0]);
    }
}
