//! The shape of a curve through control points, and blending two of them.

/// The monotone cubic (Fritsch–Carlson) through control points. It never overshoots them and is flat
/// beyond the outermost; no points are the diagonal.
pub struct CurveShape {
    points: Vec<[f32; 2]>,
    slopes: Vec<f32>,
}

impl CurveShape {
    pub fn new(points: &[[f32; 2]]) -> Self {
        let mut pts = points.to_vec();
        pts.sort_by(|a, b| a[0].total_cmp(&b[0]));
        pts.dedup_by(|a, b| (a[0] - b[0]).abs() < 1e-6);
        let m = pts.len();
        if m < 2 {
            return Self { points: pts, slopes: Vec::new() };
        }
        let d: Vec<f32> = (0..m - 1).map(|i| (pts[i + 1][1] - pts[i][1]) / (pts[i + 1][0] - pts[i][0]).max(1e-6)).collect();
        let mut t = vec![0f32; m];
        t[0] = d[0];
        t[m - 1] = d[m - 2];
        for i in 1..m - 1 {
            t[i] = if d[i - 1] * d[i] <= 0.0 { 0.0 } else { (d[i - 1] + d[i]) / 2.0 };
        }
        for i in 0..m - 1 {
            if d[i].abs() < 1e-9 {
                t[i] = 0.0;
                t[i + 1] = 0.0;
                continue;
            }
            let a = t[i] / d[i];
            let b = t[i + 1] / d[i];
            let h = a * a + b * b;
            if h > 9.0 {
                let k = 3.0 / h.sqrt();
                t[i] = k * a * d[i];
                t[i + 1] = k * b * d[i];
            }
        }
        Self { points: pts, slopes: t }
    }

    /// A hue curve: it goes round, so that 1 is 0 again. No points are the neutral 0.5.
    pub fn round(points: &[[f32; 2]]) -> Self {
        if points.is_empty() {
            return Self::new(&[[0.0, 0.5]]);
        }
        Self::new(&[-1.0, 0.0, 1.0].iter().flat_map(|off| points.iter().map(move |p| [p[0] + off, p[1]])).collect::<Vec<_>>())
    }

    pub fn at(&self, x: f32) -> f32 {
        let (pts, t) = (&self.points, &self.slopes);
        match pts.as_slice() {
            [] => return x,
            [only] => return only[1],
            [first, .., last] => {
                if x <= first[0] {
                    return first[1];
                }
                if x >= last[0] {
                    return last[1];
                }
            }
        }
        let i = pts.partition_point(|p| p[0] <= x) - 1;
        let hh = pts[i + 1][0] - pts[i][0];
        let u = (x - pts[i][0]) / hh;
        let (h00, h10, h01, h11) = (2.0 * u * u * u - 3.0 * u * u + 1.0, u * u * u - 2.0 * u * u + u, -2.0 * u * u * u + 3.0 * u * u, u * u * u - u * u);
        h00 * pts[i][1] + h10 * hh * t[i] + h01 * pts[i + 1][1] + h11 * hh * t[i + 1]
    }
}

/// How far a blend may be from the two curves at its ends, and from halfway between them (1 is the graph's height).
const TOLERANCE: f32 = 0.004;
/// Points a blend may add to those of its two curves.
const EXTRA: usize = 32;

/// The curve that is `amount` (0 to 1) of the way from `a` to `b`, which need not have the same number of
/// points: at each place along the graph, its height is that far between theirs. It has a point where either
/// has one, and as many more as it takes to keep their shapes. The places are the same for every `amount`,
/// so an animated curve moves without jumps.
pub fn blend(a: &[[f32; 2]], b: &[[f32; 2]], amount: f32, hue: bool) -> Vec<[f32; 2]> {
    if a == b || amount <= 0.0 {
        return a.to_vec();
    }
    if amount >= 1.0 {
        return b.to_vec();
    }
    let shape = |points: &[[f32; 2]]| if hue { CurveShape::round(points) } else { CurveShape::new(points) };
    let ends = [shape(a), shape(b)];
    // without points a tone curve is the diagonal, whose ends are then points of the blend
    let diagonal: &[f32] = if !hue && (a.is_empty() || b.is_empty()) { &[0.0, 1.0] } else { &[] };
    let mut places: Vec<f32> = a.iter().chain(b).map(|p| if hue { p[0].rem_euclid(1.0) } else { p[0] }).chain(diagonal.iter().copied()).collect();
    places.sort_by(f32::total_cmp);
    places.dedup_by(|x, y| *x - *y < 1e-5);
    let between = |x: f32, amount: f32| ends[0].at(x) + (ends[1].at(x) - ends[0].at(x)) * amount;
    for _ in 0..EXTRA {
        // through these places, how far are the two curves and the one halfway from what they should be?
        let now = [0.0, 0.5, 1.0].map(|amount| (amount, shape(&places.iter().map(|&x| [x, between(x, amount)]).collect::<Vec<_>>())));
        let off = |x: f32| now.iter().map(|(amount, shape)| (shape.at(x) - between(x, *amount)).abs()).fold(0.0, f32::max);
        let (x, worst) = (0..=256u16).map(|i| f32::from(i) / 256.0).map(|x| (x, off(x))).fold((0.0, 0.0), |m, n| if n.1 > m.1 { n } else { m });
        if worst <= TOLERANCE {
            break;
        }
        let at = places.partition_point(|p| *p < x);
        places.insert(at, x);
    }
    places.into_iter().map(|x| [x, between(x, amount)]).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn furthest(a: &CurveShape, b: impl Fn(f32) -> f32) -> f32 {
        (0..=1000u16).map(|i| f32::from(i) / 1000.0).map(|x| (a.at(x) - b(x)).abs()).fold(0.0, f32::max)
    }

    #[test]
    fn a_blend_is_between_both_shapes_whatever_their_points() {
        let tone = [[0.0, 0.0], [0.3, 0.7], [0.6, 0.65], [1.0, 1.0]];
        let hue = [[0.1, 0.9], [0.4, 0.2], [0.95, 0.5]];
        let cases: [(&[[f32; 2]], &[[f32; 2]], bool); 6] = [
            (&tone, &[[0.0, 1.0], [1.0, 0.0]], false),
            (&tone, &[], false),
            (&[], &[[0.5, 0.2]], false),
            (&hue, &[[0.0, 0.5], [0.5, 1.0]], true),
            (&hue, &[], true),
            (&[[0.0, 0.0], [0.5, 0.0], [0.6, 1.0]], &tone, false),
        ];
        for (a, b, hue) in cases {
            let shape = |p: &[[f32; 2]]| if hue { CurveShape::round(p) } else { CurveShape::new(p) };
            let (from, to) = (shape(a), shape(b));
            assert_eq!((blend(a, b, 0.0, hue), blend(a, b, 1.0, hue)), (a.to_vec(), b.to_vec()));
            for amount in [0.001, 0.25, 0.5, 0.999] {
                let points = blend(a, b, amount, hue);
                let off = furthest(&shape(&points), |x| from.at(x) + (to.at(x) - from.at(x)) * amount);
                assert!(off < 0.01, "{a:?} to {b:?} at {amount}: off by {off}");
                assert!(!(amount < 0.01 || amount > 0.99) || off < 0.006, "{a:?} to {b:?} at {amount}: a jump of {off}");
                assert!(points.is_sorted_by(|p, q| p[0] < q[0]), "{points:?}");
            }
        }
    }

    #[test]
    fn curves_with_points_in_the_same_places_keep_just_those() {
        let (a, b) = ([[0.0, 0.0], [0.5, 0.25], [1.0, 1.0]], [[0.0, 0.0], [0.5, 0.75], [1.0, 1.0]]);
        assert_eq!(blend(&a, &b, 0.5, false), [[0.0, 0.0], [0.5, 0.5], [1.0, 1.0]]);
        assert_eq!(blend(&a, &a, 0.5, false), a);
    }

    #[test]
    fn a_hue_blend_goes_round() {
        let points = blend(&[[0.05, 1.0]], &[[0.95, 0.0], [0.5, 0.5]], 0.5, true);
        let shape = CurveShape::round(&points);
        assert!((shape.at(0.0) - shape.at(1.0)).abs() < 1e-4);
    }
}
