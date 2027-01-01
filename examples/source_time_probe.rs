//! Run the same release example on both revisions. Reserve --holdout for acceptance.
//! Static D1 at the emission frame is a DSP reference, not a listening test.
use soniverse_binaural::{
    Renderer, Settings,
    adm::{AdmScene, Position, Route, polar},
};
use std::f64::consts::{PI, TAU};

const FS: usize = 48_000;
const N: usize = 7069;
const WIN: usize = 960; // 50 Hz bins, no ear-specific shifts or windows.
type Pose = [f64; 2];

fn point(start: usize, end: usize, [az, el]: Pose, cart: bool) -> Position {
    Position {
        time: start as f64 / FS as f64,
        duration: (end - start) as f64 / FS as f64,
        gain: 1.,
        xyz: polar(-az, el),
        spherical: (!cart).then_some([az, el, 1.]),
        ..Default::default()
    }
}

// Interpolate in integer frame coordinates independently of the runtime cursor.
fn fixed(a: Pose, b: Pose, t: f64, cart: bool) -> Position {
    if cart {
        let mut p = point(0, N, a, true);
        let q = point(0, N, b, true);
        for i in 0..3 {
            p.xyz[i] += (q.xyz[i] - p.xyz[i]) * t;
        }
        p
    } else {
        let az = a[0] + ((b[0] - a[0] + 180.).rem_euclid(360.) - 180.) * t;
        point(0, N, [az, a[1] + (b[1] - a[1]) * t], false)
    }
}

// The library shares its prepared D1 bank across these independent histories.
fn response(positions: Vec<Position>, at: usize, rays: bool) -> Vec<f32> {
    let scene = AdmScene {
        sample_rate: FS as u32,
        channels: 1,
        frames: N as u64,
        routes: vec![Route {
            positions,
            ..Default::default()
        }],
    };
    let mut r = Renderer::new(
        &scene,
        &Settings {
            d1_direct_rays: rays,
        },
    )
    .unwrap();
    assert_eq!(r.delay(), 192);
    let mut x = vec![0.; N];
    x[at] = 0.125;
    let mut y = vec![0.; 2 * N];
    assert_eq!(r.process_into(&x, 0., &mut y).unwrap(), y.len());
    y.extend(r.tail().unwrap());
    assert!(r.tail().unwrap().is_empty());
    assert!(y.iter().all(|v| v.is_finite() && v.abs() < 1.));
    assert!(y.len() <= 2 * (N + 4096));
    y.resize(2 * (N + 4096), 0.);
    y
}

fn bin(x: &[f32], w: f64) -> ([f64; 2], f64) {
    let (ds, dc) = w.sin_cos();
    let (mut s, mut c) = (0., 1.);
    let [mut lr, mut li, mut rr, mut ri] = [0.; 4];
    for pair in x.chunks_exact(2) {
        let (l, r) = (pair[0] as f64, pair[1] as f64);
        lr += l * c;
        li -= l * s;
        rr += r * c;
        ri -= r * s;
        (s, c) = (s * dc + c * ds, c * dc - s * ds);
    }
    (
        [lr * lr + li * li, rr * rr + ri * ri],
        li.atan2(lr) - ri.atan2(rr),
    )
}

fn db(power: f64) -> f64 {
    10. * power.max(1e-30).log10()
}

#[derive(Default)]
struct Score {
    error: f64,
    energy: f64,
    phase2: [f64; 2],
    weight: [f64; 2],
    band_db: [f64; 2],
    ear_db: [f64; 2],
    itd: f64,
    ild: f64,
}

fn compare(x: &[f32], y: &[f32], at: usize) -> Score {
    let mut m = Score::default();
    let (mut px, mut py) = ([0.; 2], [0.; 2]);
    let window = 2 * at..2 * (at + WIN);
    let mut outside = 0.;
    for (i, (&a, &b)) in x.iter().zip(y).enumerate() {
        let (a, b) = (a as f64, b as f64);
        m.error += (a - b).powi(2);
        px[i % 2] += a * a;
        py[i % 2] += b * b;
        if !window.contains(&i) {
            outside += a * a + b * b;
        }
    }
    m.energy = px[0] + px[1];
    assert!(
        m.energy > 0. && outside < 1e-8 * m.energy,
        "check DFT support"
    );
    m.ild = (db(py[0] / py[1]) - db(px[0] / px[1])).abs();
    for (band, bins) in [4..=30, 120..=240].into_iter().enumerate() {
        let (mut a, mut b) = ([0.; 2], [0.; 2]);
        let (mut previous, mut num, mut den) = (0., 0., 0.);
        for k in bins {
            let w = TAU * k as f64 / WIN as f64;
            let (p, reference) = bin(&x[window.clone()], w);
            let (q, actual) = bin(&y[window.clone()], w);
            for ear in 0..2 {
                a[ear] += p[ear];
                b[ear] += q[ear];
            }
            // Use the same weaker-ear reference weight on both revisions.
            let weight = p[0].min(p[1]);
            if weight <= m.energy * 1e-8 {
                continue;
            }
            let delta = if q[0].min(q[1]) < weight * 1e-12 {
                PI // A missing candidate ear cannot win by removing a bin.
            } else {
                (actual - reference + PI).rem_euclid(TAU) - PI
            };
            m.phase2[band] += weight * delta * delta;
            m.weight[band] += weight;
            if band == 0 {
                // Relative low-band delay in samples, fitted through the origin.
                previous += (delta - previous + PI).rem_euclid(TAU) - PI;
                num += weight * w * previous;
                den += weight * w * w;
            }
        }
        assert!(m.weight[band] > 0.);
        if band == 0 {
            m.itd = (num / den).abs();
        }
        m.band_db[band] = db((b[0] + b[1]) / (a[0] + a[1])).abs();
        m.ear_db[band] = db(b[0] / a[0]).abs().max(db(b[1] / a[1]).abs());
    }
    m
}

fn report(label: &str, rows: &[Score]) {
    let sum = |f: fn(&Score) -> f64| rows.iter().map(f).sum::<f64>();
    let max = |f: fn(&Score) -> f64| rows.iter().map(f).fold(0., f64::max);
    let median = |f: fn(&Score) -> f64| {
        let mut v: Vec<_> = rows.iter().map(f).collect();
        v.sort_unstable_by(f64::total_cmp);
        (v[v.len() / 2] + v[(v.len() - 1) / 2]) * 0.5
    };
    let (lo, hi) = (sum(|s| s.phase2[0]), sum(|s| s.phase2[1]));
    let (wl, wh) = (sum(|s| s.weight[0]), sum(|s| s.weight[1]));
    println!(
        "{label} n={} residual_db={:.8} ipd_rms_rad={:.10} low_rad={:.10} high_rad={:.10} \
         itd_med_samples={:.8} ild_med_db={:.8} max_band_db={:.8} max_ear_band_db={:.8} \
         worst_residual_db={:.8} max_itd_samples={:.8} max_ild_db={:.8}",
        rows.len(),
        db(sum(|s| s.error) / sum(|s| s.energy)),
        ((lo + hi) / (wl + wh)).sqrt(),
        (lo / wl).sqrt(),
        (hi / wh).sqrt(),
        median(|s| s.itd),
        median(|s| s.ild),
        max(|s| s.band_db[0].max(s.band_db[1])),
        max(|s| s.ear_db[0].max(s.ear_db[1])),
        db(max(|s| s.error / s.energy)),
        max(|s| s.itd),
        max(|s| s.ild)
    );
}

fn group(name: &str, times: [usize; 3], probes: &[usize], paths: &[(&str, bool, [Pose; 3])]) {
    let [a, b, c] = times;
    let mut scores = Vec::new();
    for &(path, cart, [p, q, r]) in paths {
        let first = scores.len();
        for &n in probes {
            let positions = vec![
                point(0, a, p, cart),
                point(a, b, q, cart),
                point(b, c, r, cart),
                point(c, N, r, cart),
            ];
            let target = if n < b {
                fixed(p, q, n.saturating_sub(a) as f64 / (b - a) as f64, cart)
            } else {
                fixed(q, r, (n.min(c) - b) as f64 / (c - b) as f64, cart)
            };
            let reference = response(vec![target], n, false);
            let test = response(positions, n, true);
            let score = compare(&reference, &test, n);
            report(
                &format!("point={name}/{path}/{n}"),
                std::slice::from_ref(&score),
            );
            scores.push(score);
        }
        report(&format!("path={name}/{path}"), &scores[first..]);
    }
    report(&format!("group={name}"), &scores);
}

fn main() {
    if std::env::args().any(|arg| arg == "--blind") {
        group(
            "blind",
            [468, 3553, 6610],
            &[914, 3514, 3553, 3602, 6505],
            &[
                ("b1", false, [[-16., -18.], [0., -9.], [13., -5.]]),
                ("b2", false, [[-154., 36.], [-167., 31.], [-180., 24.]]),
                ("b3", true, [[82., 30.], [72., 37.], [59., 43.]]),
            ],
        );
        return;
    }
    if std::env::args().any(|arg| arg == "--holdout") {
        group(
            "holdout",
            [401, 3097, 6431],
            &[
                487, 879, 1347, 1729, 2439, 3049, 3121, 3823, 4613, 5087, 5731, 6389,
            ],
            &[
                (
                    "descending",
                    false,
                    [[-107., 47.], [-93., 36.], [-81., 22.]],
                ),
                ("oblique", false, [[153., -8.], [135., -3.], [118., 6.]]),
                ("cartesian", true, [[27., 13.], [11., 19.], [-8., 28.]]),
            ],
        );
        return;
    }
    let times = [269, 3373, 6233];
    group(
        "normal",
        times,
        &[
            384, 641, 1151, 1599, 2257, 2753, 3221, 3467, 3968, 4483, 5085, 5571, 6157,
        ],
        &[
            ("front", false, [[-16., 0.], [0., 0.], [14., 0.]]),
            ("mirror", false, [[16., 0.], [0., 0.], [-14., 0.]]),
            ("rear", false, [[112., 0.], [129., 0.], [146., 0.]]),
            ("side", false, [[-72., 0.], [-90., 0.], [-105., 0.]]),
            ("height", false, [[36., 25.], [46., 39.], [54., 54.]]),
            ("wrap", false, [[162., 8.], [179., 8.], [-164., 8.]]),
            ("cartesian", true, [[-41., 5.], [-26., 9.], [-11., 15.]]),
        ],
    );
    group(
        "edges",
        times,
        &[
            268,
            269,
            270,
            513,
            1791,
            3372,
            3373,
            3374,
            4607,
            6232,
            6233,
            6234,
            N - 1,
        ],
        &[
            ("reverse", false, [[-43., 0.], [-12., 4.], [-39., 0.]]),
            ("fast", false, [[-63., 9.], [-6., 9.], [49., 9.]]),
        ],
    );
    group(
        "static",
        times,
        &[0, 2047, N - 1],
        &[
            ("front", false, [[0., 0.]; 3]),
            ("rear", false, [[150., 0.]; 3]),
            ("high", false, [[30., 60.]; 3]),
        ],
    );
}
