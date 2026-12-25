//! 3D from a flat 2D video (`depth3d.rs`), on the CPU: a depth model's raw
//! output made steady and crisp ([`Tidy`]), then where in the picture each
//! eye reads every point from ([`shifts`]).

/// The size of the shifts.
pub(crate) const WIDTH: usize = 1024;
pub(crate) const HEIGHT: usize = 576;

/// The most the farthest things may be apart, metres: a little less than a
/// viewer's eyes are, which must never turn outwards.
const FAR_APART: f32 = 0.06;
/// At a strength of 1, how far the nearest things stand out, as the angle the
/// eyes turn in to them from the screen, degrees.
const NEAR_DEGREES: f32 = 1.6;
/// The most they may, a share of the picture's width.
const NEAR_MOST: f32 = 0.035;

/// How far apart the eyes' pictures of the nearest and of the farthest things
/// are, as shares of the picture's width: crossed, in front of the screen,
/// and not, behind it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Apart {
    pub near: f32,
    pub far: f32,
}

impl Apart {
    /// For a picture `width` metres wide seen from `distance` metres. The
    /// farther the screen, the more its near things must be apart to look as
    /// deep, which the eyes' own distance says nothing of.
    pub fn new(strength: f32, width: f32, distance: f32) -> Apart {
        let width = width.max(0.1);
        let near = distance * (NEAR_DEGREES * strength).to_radians().tan();
        Apart {
            near: (near / width).min(NEAR_MOST),
            far: (0.1 * strength).min(FAR_APART) / width,
        }
    }

    /// Whether shifts made for `self` do for `other`.
    pub fn close_to(self, other: Apart) -> bool {
        let (a, b) = (self.near + self.far, other.near + other.far);
        (a - b).abs() <= 0.06 * b
    }
}

/// Steadies the model's output from frame to frame.
#[derive(Default)]
pub(crate) struct Tidy {
    /// The farthest and nearest raw values, followed slowly.
    range: Option<(f32, f32)>,
    /// The last depth and brightness, and their time.
    last: Option<(Vec<f32>, Vec<f32>, f64)>,
}

/// How fast the range follows, and how fast a still pixel's depth does,
/// seconds.
const RANGE_SECS: f32 = 0.6;
const STILL_SECS: f32 = 0.10;
/// A pixel whose brightness changed this much shows something else.
const MOVED: f32 = 0.05;
/// A mean change of brightness this large is a cut to another scene.
const CUT: f32 = 0.12;
/// A gap this long, seconds, is a skip.
const SKIP: f64 = 0.5;

impl Tidy {
    /// The depth, 0 (far) to 1 (near), of the frame at `pts` from the
    /// model's `raw` output for `rgba`, both `size` big; and whether it starts
    /// a scene.
    pub fn frame(
        &mut self,
        raw: &[f32],
        rgba: &[u8],
        size: (usize, usize),
        pts: f64,
    ) -> (Vec<f32>, bool) {
        let luma: Vec<f32> = rgba
            .as_chunks::<4>()
            .0
            .iter()
            .map(|p| {
                (0.299 * f32::from(p[0]) + 0.587 * f32::from(p[1]) + 0.114 * f32::from(p[2]))
                    / 255.0
            })
            .collect();
        let luma = blur3(&luma, size);
        let last = self.last.take().filter(|(_, was, at)| {
            let change = luma
                .iter()
                .zip(was)
                .map(|(a, b)| (a - b).abs())
                .sum::<f32>()
                / luma.len().max(1) as f32;
            (pts - at).abs() < SKIP && change < CUT
        });
        let dt = last
            .as_ref()
            .map_or(0.0, |(_, _, at)| ((pts - at).abs() as f32).max(0.01));
        let (mut lo, mut hi) = ends(raw);
        if last.is_some()
            && let Some((was_lo, was_hi)) = self.range
        {
            let k = 1.0 - (-dt / RANGE_SECS).exp();
            lo = was_lo + (lo - was_lo) * k;
            hi = was_hi + (hi - was_hi) * k;
        }
        self.range = Some((lo, hi));
        // A scene all about as far away isn't stretched to the full depth.
        let span = (hi - lo).max(0.4 * hi).max(1e-6);
        let mut depth: Vec<f32> = raw
            .iter()
            .map(|v| ((v - lo) / span).clamp(0.0, 1.0))
            .collect();
        if let Some((was, was_luma, _)) = &last {
            let still = 1.0 - (-dt / STILL_SECS).exp();
            for (((d, was), now), before) in depth.iter_mut().zip(was).zip(&luma).zip(was_luma) {
                let moved = ((now - before).abs() / MOVED).min(1.0);
                let k = still + (1.0 - still) * moved * moved;
                *d = was + (*d - was) * k;
            }
        }
        let starts = last.is_none();
        self.last = Some((depth.clone(), luma, pts));
        (depth, starts)
    }
}

/// The values 2% from either end of `raw`.
fn ends(raw: &[f32]) -> (f32, f32) {
    let mut some: Vec<f32> = raw
        .iter()
        .copied()
        .step_by(7)
        .filter(|v| v.is_finite())
        .collect();
    if some.is_empty() {
        return (0.0, 1.0);
    }
    let n = some.len();
    let (a, b) = (n * 2 / 100, n - 1 - n * 2 / 100);
    let lo = *some.select_nth_unstable_by(a, f32::total_cmp).1;
    let hi = *some.select_nth_unstable_by(b, f32::total_cmp).1;
    (lo, hi)
}

fn blur3(v: &[f32], (w, h): (usize, usize)) -> Vec<f32> {
    let mut across = vec![0.0; v.len()];
    for (out, row) in across.chunks_exact_mut(w).zip(v.chunks_exact(w)) {
        for (x, o) in out.iter_mut().enumerate() {
            *o = (row[x.saturating_sub(1)] + row[x] + row[(x + 1).min(w - 1)]) / 3.0;
        }
    }
    let mut out = vec![0.0; v.len()];
    for (y, row) in out.chunks_exact_mut(w).enumerate() {
        let (a, b, c) = (y.saturating_sub(1) * w, y * w, (y + 1).min(h - 1) * w);
        for (x, o) in row.iter_mut().enumerate() {
            *o = (across[a + x] + across[b + x] + across[c + x]) / 3.0;
        }
    }
    out
}

/// The value `pick` takes, the least or the greatest, of `v` within `r`
/// either way of each point.
fn around(
    v: &[f32],
    (w, h): (usize, usize),
    r: usize,
    pick: impl Fn(f32, f32) -> f32 + Copy,
) -> Vec<f32> {
    let mut across = v.to_vec();
    for (out, row) in across.chunks_exact_mut(w).zip(v.chunks_exact(w)) {
        for k in 1..=r {
            for (o, &v) in out.iter_mut().zip(&row[k..]) {
                *o = pick(*o, v);
            }
            for (o, &v) in out[k..].iter_mut().zip(row) {
                *o = pick(*o, v);
            }
        }
    }
    let mut out = across.clone();
    for (y, row) in out.chunks_exact_mut(w).enumerate() {
        for other in y.saturating_sub(r)..(y + r + 1).min(h) {
            for (o, &v) in row.iter_mut().zip(&across[other * w..(other + 1) * w]) {
                *o = pick(*o, v);
            }
        }
    }
    out
}

/// Threads the depth is worked on with.
const THREADS: usize = 3;

/// Runs `each` on bands of `out`'s rows, `width` long, on [`THREADS`]
/// threads, with each band's first row.
fn in_bands<T: Send>(out: &mut [T], width: usize, each: impl Fn(usize, &mut [T]) + Sync) {
    let rows = (out.len() / width).div_ceil(THREADS).max(1);
    std::thread::scope(|s| {
        let mut bands = out.chunks_mut(rows * width).enumerate();
        let first = bands.next();
        for (part, band) in bands {
            let each = &each;
            s.spawn(move || each(part * rows, band));
        }
        if let Some((_, band)) = first {
            each(0, band);
        }
    });
}

/// The `guide` picture, [`WIDTH`] x [`HEIGHT`], as the model takes it: each
/// pixel the mean of those it covers.
pub(crate) fn shrink(guide: &[u8], to: (usize, usize)) -> Vec<u8> {
    let mut out = vec![255u8; to.0 * to.1 * 4];
    let span = |i: usize, n: usize, of: usize| {
        let a = i * of / n;
        (a, ((i + 1) * of / n).max(a + 1))
    };
    let xs: Vec<_> = (0..to.0).map(|x| span(x, to.0, WIDTH)).collect();
    let guide = guide.as_chunks::<4>().0;
    in_bands(&mut out, to.0 * 4, |first, band| {
        for (n, row) in band.chunks_exact_mut(to.0 * 4).enumerate() {
            let (y0, y1) = span(first + n, to.1, HEIGHT);
            let row = row.as_chunks_mut::<4>().0;
            if to.0 * 2 == WIDTH && y1 - y0 == 2 {
                let pairs = |y: usize| guide[y * WIDTH..][..WIDTH].as_chunks::<2>().0;
                for ((px, a), b) in row.iter_mut().zip(pairs(y0)).zip(pairs(y0 + 1)) {
                    for i in 0..3 {
                        let sum = u16::from(a[0][i])
                            + u16::from(a[1][i])
                            + u16::from(b[0][i])
                            + u16::from(b[1][i]);
                        px[i] = ((sum + 2) / 4) as u8;
                    }
                }
                continue;
            }
            for (px, &(x0, x1)) in row.iter_mut().zip(&xs) {
                let mut sum = [0u32; 3];
                for y in y0..y1 {
                    for c in &guide[y * WIDTH + x0..y * WIDTH + x1] {
                        for (s, &v) in sum.iter_mut().zip(c) {
                            *s += u32::from(v);
                        }
                    }
                }
                let n = ((y1 - y0) * (x1 - x0)) as u32;
                for (p, s) in px.iter_mut().zip(sum) {
                    *p = ((s + n / 2) / n) as u8;
                }
            }
        }
    });
    out
}

/// Depths this far apart within a few pixels are an edge.
const EDGE: f32 = 0.05;

/// `depth` (`size` big) enlarged to [`WIDTH`] x [`HEIGHT`] with crisp edges.
///
/// The model draws an edge as a slope a few pixels wide, which would stretch
/// what is on it like rubber, and not quite where it is in the picture. Each
/// is made a step, every pixel on it taking the nearer or the farther side's
/// depth by whose colours it is closer to: `small` is the picture as the model
/// saw it, `guide` the larger one.
pub(crate) fn enlarge(depth: &[f32], small: &[u8], size: (usize, usize), guide: &[u8]) -> Vec<f32> {
    let (w, h) = size;
    let lo = around(depth, size, 2, |a, b| if b < a { b } else { a });
    let hi = around(depth, size, 2, |a, b| if b > a { b } else { a });
    let small = small.as_chunks::<4>().0;
    let guide = guide.as_chunks::<4>().0;
    let columns: Vec<_> = (0..WIDTH).map(|x| between(x, WIDTH, w)).collect();
    let mut out = vec![0.0f32; WIDTH * HEIGHT];
    in_bands(&mut out, WIDTH, |first, band| {
        for (n, row) in band.as_chunks_mut::<WIDTH>().0.iter_mut().enumerate() {
            let y = first + n;
            enlarged_row(depth, size, y, &columns, row);
            let cy = y * h / HEIGHT;
            for (x, d) in row.iter_mut().enumerate() {
                let cx = x * w / WIDTH;
                let (lo, hi) = (lo[cy * w + cx], hi[cy * w + cx]);
                let span = hi - lo;
                if span < EDGE {
                    continue;
                }
                let t = ((*d - lo) / span).clamp(0.05, 0.95);
                let own = guide[y * WIDTH + x];
                let near = nearer(own, depth, small, size, (cx, cy), lo, span);
                let t = t * near / (t * near + (1.0 - t) * (1.0 - near));
                let step = lo + span * ((t - 0.45) * 3.0 + 0.5).clamp(0.0, 1.0);
                // Fully a step only once it is clearly an edge.
                *d += (step - *d) * ((span - EDGE) / EDGE).min(1.0);
            }
        }
    });
    out
}

/// How likely a pixel coloured `own` is of the nearer side of the edge round
/// `at`, from 0 to 1, by the colours either side has there.
fn nearer(
    own: [u8; 4],
    depth: &[f32],
    small: &[[u8; 4]],
    (w, h): (usize, usize),
    (cx, cy): (usize, usize),
    lo: f32,
    span: f32,
) -> f32 {
    const REACH: usize = 3;
    /// Colours this far apart, of 255, start to count as different.
    const ALIKE: f32 = 14.0;
    let (mut near, mut nears, mut far, mut fars) = (0.0f32, 0.0f32, 0.0f32, 0.0f32);
    for y in cy.saturating_sub(REACH)..(cy + REACH + 1).min(h) {
        for x in cx.saturating_sub(REACH)..(cx + REACH + 1).min(w) {
            let t = (depth[y * w + x] - lo) / span;
            if (0.3..=0.7).contains(&t) {
                continue;
            }
            let c = small[y * w + x];
            let off: i32 = (0..3)
                .map(|i| {
                    let d = i32::from(own[i]) - i32::from(c[i]);
                    d * d
                })
                .sum();
            let like = 1.0 / (1.0 + off as f32 / (ALIKE * ALIKE));
            let away = (x.abs_diff(cx).pow(2) + y.abs_diff(cy).pow(2)) as f32;
            let weight = 1.0 / (1.0 + away * 0.25);
            if t > 0.5 {
                near += like * like * weight;
                nears += weight;
            } else {
                far += like * like * weight;
                fars += weight;
            }
        }
    }
    if nears == 0.0 || fars == 0.0 {
        return 0.5;
    }
    let (near, far) = (near / nears + 1e-3, far / fars + 1e-3);
    near / (near + far)
}

/// The two of `of` points that point `i` of `n` over the same length is
/// between, and how far it is towards the second.
fn between(i: usize, n: usize, of: usize) -> (usize, usize, f32) {
    let p = ((i as f32 + 0.5) * of as f32 / n as f32 - 0.5).clamp(0.0, (of - 1) as f32);
    let a = p as usize;
    (a, (a + 1).min(of - 1), p - a as f32)
}

/// `row` of `depth` (`size` big) enlarged to [`WIDTH`] x [`HEIGHT`], its
/// points `columns` from [`between`].
fn enlarged_row(
    depth: &[f32],
    (w, h): (usize, usize),
    row: usize,
    columns: &[(usize, usize, f32)],
    out: &mut [f32],
) {
    let (y0, y1, fy) = between(row, HEIGHT, h);
    let line: Vec<f32> = depth[y0 * w..][..w]
        .iter()
        .zip(&depth[y1 * w..][..w])
        .map(|(a, b)| a + (b - a) * fy)
        .collect();
    for (o, &(x0, x1, fx)) in out.iter_mut().zip(columns) {
        *o = line[x0] + (line[x1] - line[x0]) * fx;
    }
}

/// For each point of each eye's picture, how far along the row to read the
/// flat picture, as a share of its width: left eye then right, packed as two
/// 16-bit floats. `depth` is from [`enlarge`].
pub(crate) fn shifts(depth: &[f32], apart: Apart) -> Vec<u32> {
    let all = apart.near + apart.far;
    let on_screen = apart.far / all.max(1e-9);
    let mut out = vec![0u32; WIDTH * HEIGHT];
    in_bands(&mut out, WIDTH, |first, band| {
        let mut eyes = [vec![0.0; WIDTH], vec![0.0; WIDTH]];
        let mut nearest = vec![0.0; WIDTH];
        for (n, row) in band.as_chunks_mut::<WIDTH>().0.iter_mut().enumerate() {
            let line = &depth[(first + n) * WIDTH..][..WIDTH];
            let scale = all * WIDTH as f32 * 0.5;
            for (eye, sign) in eyes.iter_mut().zip([1.0, -1.0]) {
                seen_row(line, on_screen, sign * scale, eye, &mut nearest);
            }
            for ((o, l), r) in row.iter_mut().zip(&eyes[0]).zip(&eyes[1]) {
                let share = |v: f32| u32::from(half(v / WIDTH as f32));
                *o = share(*l) | share(*r) << 16;
            }
        }
    });
    out
}

/// Two neighbours further apart than this in an eye's picture, points, have
/// something hidden between them come into view.
const TORN: f32 = 1.6;

/// Where one eye reads each point of a row whose depths are `depth`, which
/// it sees `scale` points along per unit of depth off the screen's: the
/// nearest of what lands there. What comes into view beside something near
/// is made up from the far side's picture, mirrored.
fn seen_row(depth: &[f32], on_screen: f32, scale: f32, reads: &mut [f32], nearest: &mut [f32]) {
    let n = depth.len();
    let place = |i: usize| i as f32 + scale * (depth[i] - on_screen);
    nearest.fill(-1.0);
    let mut put = |u: usize, from: f32, d: f32| {
        if d > nearest[u] {
            nearest[u] = d;
            reads[u] = from.clamp(0.0, (n - 1) as f32) - u as f32;
        }
    };
    let points = |a: f32, b: f32| {
        let first = a.ceil().max(0.0) as usize;
        let past = (b.floor() + 1.0).clamp(0.0, n as f32) as usize;
        first..past
    };
    let start = place(0);
    for u in points(0.0, start) {
        put(u, start - u as f32, 0.0);
    }
    let mut i = 0;
    while i + 1 < n {
        let (a, mut b) = (place(i), place(i + 1));
        let mut j = i + 1;
        if b - a > TORN {
            // One tear, though the edge takes a few points.
            let nearer = depth[j] > depth[i];
            while j + 1 < n && place(j + 1) - b > TORN && (depth[j + 1] > depth[j]) == nearer {
                j += 1;
                b = place(j);
            }
            for u in points(a, b) {
                let u_at = u as f32;
                if nearer {
                    put(u, i as f32 - (u_at - a), depth[i]);
                } else {
                    put(u, j as f32 + (b - u_at), depth[j]);
                }
            }
        } else if b > a {
            for u in points(a, b) {
                let t = (u as f32 - a) / (b - a);
                put(u, i as f32 + t, depth[i] + (depth[i + 1] - depth[i]) * t);
            }
        }
        i = j;
    }
    let end = place(n - 1);
    for u in points(end, (n - 1) as f32) {
        put(u, (n - 1) as f32 - (u as f32 - end), 0.0);
    }
    let mut last = 0.0;
    for (r, d) in reads.iter_mut().zip(nearest.iter()) {
        if *d < 0.0 {
            *r = last;
        }
        last = *r;
    }
}

/// `v` as a 16-bit float; what is too small for one is 0.
fn half(v: f32) -> u16 {
    let bits = v.to_bits();
    let sign = (bits >> 16 & 0x8000) as u16;
    let exponent = (bits >> 23 & 0xff) as i32 - 127 + 15;
    if exponent <= 0 {
        return sign;
    }
    if exponent >= 31 {
        return sign | 0x7bff;
    }
    let rounded = ((exponent as u32) << 10 | (bits >> 13 & 0x3ff)) + (bits >> 12 & 1);
    sign | rounded.min(0x7bff) as u16
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unhalf(v: u16) -> f32 {
        let sign = if v & 0x8000 != 0 { -1.0 } else { 1.0 };
        let e = i32::from(v >> 10 & 31);
        if e == 0 {
            return 0.0;
        }
        sign * (1.0 + f32::from(v & 0x3ff) / 1024.0) * 2f32.powi(e - 15)
    }

    #[test]
    fn halves_keep_a_shift_to_a_small_part_of_a_pixel() {
        for v in [0.0, 0.01, -0.01, 0.0211, -0.0003, 0.5] {
            assert!((unhalf(half(v)) - v).abs() < 1.0 / 60_000.0, "{v}");
        }
    }

    #[test]
    fn a_far_screen_gets_as_much_depth_as_a_near_one_and_eyes_never_turn_out() {
        let near = Apart::new(0.6, 6.0, 4.0);
        let cinema = Apart::new(0.6, 15.0, 10.0);
        assert!(
            (near.near - cinema.near).abs() < 1e-4,
            "{near:?} {cinema:?}"
        );
        for (width, distance) in [(6.0, 4.0), (15.0, 12.0), (2.0, 1.0)] {
            let all = Apart::new(2.0, width, distance);
            assert!(all.far * width <= 0.0601 && all.near <= NEAR_MOST);
        }
    }

    #[test]
    fn a_picture_all_on_the_screen_stays_as_it_is() {
        let shifts = shifts(
            &vec![0.25; WIDTH * HEIGHT],
            Apart {
                near: 0.03,
                far: 0.01,
            },
        );
        assert!(shifts.iter().all(|&s| s & 0x7fff_7fff == 0));
    }

    #[test]
    fn what_is_near_moves_towards_the_other_eye() {
        // The left eye sees a near thing further right, so each point of its
        // picture reads from further left.
        let mut reads = vec![0.0; 100];
        let mut nearest = vec![0.0; 100];
        seen_row(&vec![1.0; 100], 0.5, 6.0, &mut reads, &mut nearest);
        assert!(reads[10..90].iter().all(|r| (r + 3.0).abs() < 1e-4));
        seen_row(&vec![0.0; 100], 0.5, 6.0, &mut reads, &mut nearest);
        assert!(reads[10..90].iter().all(|r| (r - 3.0).abs() < 1e-4));
    }

    #[test]
    fn a_near_thing_hides_what_is_behind_and_the_far_side_fills_its_shadow() {
        let mut depth = vec![0.0; 100];
        depth[40..60].fill(1.0);
        let mut reads = vec![0.0; 100];
        let mut nearest = vec![0.0; 100];
        seen_row(&depth, 0.5, 10.0, &mut reads, &mut nearest);
        // The thing itself is 5 points right, whole.
        assert!(reads[45..65].iter().all(|r| (r + 5.0).abs() < 1e-4));
        // Left of it, what it uncovered comes from the far side, not from it.
        for (u, r) in reads.iter().enumerate().take(45).skip(35) {
            assert!(u as f32 + r <= 39.5, "{u}: {r}");
        }
    }

    #[test]
    fn an_edge_is_a_step_where_the_colours_change() {
        // The model's edge is a slope from 18 to 22 across; the picture's is
        // at 21.
        let size = (64, 36);
        let depth: Vec<f32> = (0..64 * 36)
            .map(|i| ((i % 64) as f32 - 18.0).clamp(0.0, 4.0) / 4.0)
            .collect();
        let edge = 21 * WIDTH / 64;
        let guide: Vec<u8> = (0..WIDTH * HEIGHT)
            .flat_map(|i| [if i % WIDTH < edge { 60 } else { 160 }; 4])
            .collect();
        let small = shrink(&guide, size);
        let big = enlarge(&depth, &small, size, &guide);
        let row = &big[200 * WIDTH..201 * WIDTH];
        assert!(
            row[..edge - 8].iter().all(|d| *d < 0.2),
            "{:?}",
            &row[edge - 60..edge]
        );
        assert!(
            row[edge + 8..].iter().all(|d| *d > 0.8),
            "{:?}",
            &row[edge..edge + 60]
        );
    }

    #[test]
    fn a_cut_starts_afresh_and_a_still_picture_holds_steady() {
        let size = (32, 18);
        let ramp: Vec<f32> = (0..32 * 18).map(|i| (i % 32) as f32 / 31.0).collect();
        let back: Vec<f32> = ramp.iter().map(|v| 1.0 - v).collect();
        let grey = vec![100u8; 32 * 18 * 4];
        let bright = vec![220u8; 32 * 18 * 4];
        let mut tidy = Tidy::default();
        let (first, starts) = tidy.frame(&ramp, &grey, size, 0.0);
        assert!(starts);
        let (same, starts) = tidy.frame(&back, &grey, size, 0.04);
        assert!(!starts);
        assert!((same[0] - first[0]).abs() < 0.5, "a still picture eases");
        let (cut, starts) = tidy.frame(&back, &bright, size, 0.08);
        assert!(starts);
        assert!(cut[0] > 0.95, "a cut takes the new depth at once");
    }
}
