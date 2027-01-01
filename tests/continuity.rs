//! Independent references for source-time routing and filter state boundaries.
use soniverse_binaural::{
    Renderer, Settings,
    adm::{AdmScene, Position, Route, polar},
};

const FS: f64 = 48_000.0;
const N: usize = 8192;

fn point(start: usize, end: usize, az: f64, el: f64) -> Position {
    Position {
        time: start as f64 / FS,
        duration: (end - start) as f64 / FS,
        gain: 1.,
        xyz: polar(-az, el),
        spherical: Some([az, el, 1.]),
        jump: true,
        ..Default::default()
    }
}

fn route(positions: Vec<Position>) -> Route {
    Route {
        positions,
        ..Default::default()
    }
}

fn run(routes: Vec<Route>, input: &[f32], rays: bool, block: usize) -> Vec<f32> {
    let scene = AdmScene {
        routes,
        sample_rate: 48000,
        channels: 1,
        frames: input.len() as u64,
    };
    let cfg = Settings {
        d1_direct_rays: rays,
    };
    let mut renderer = Renderer::new(&scene, &cfg).unwrap();
    let mut pcm = vec![0.; input.len() * 2];
    for (i, chunk) in input.chunks(block).enumerate() {
        let n = renderer
            .process_into(chunk, (i * block) as f64 / FS, &mut pcm[i * block * 2..])
            .unwrap();
        assert_eq!(n, chunk.len() * 2);
    }
    pcm.extend(renderer.tail().unwrap());
    assert!(renderer.tail().unwrap().is_empty());
    assert!(pcm.iter().all(|x| x.is_finite()));
    pcm
}

fn pulse(frame: usize) -> Vec<f32> {
    let mut samples = vec![0.; N];
    samples[frame] = 0.5;
    samples
}

fn peak_delta(a: &[f32], b: &[f32]) -> f32 {
    assert_eq!(a.len(), b.len());
    a.iter()
        .zip(b)
        .map(|(x, y)| (x - y).abs())
        .fold(0., f32::max)
}

fn ears(x: &[f32]) -> [usize; 2] {
    std::array::from_fn(|c| {
        x.chunks_exact(2)
            .enumerate()
            .max_by(|(_, a), (_, b)| a[c].abs().total_cmp(&b[c].abs()))
            .unwrap()
            .0
    })
}

#[test]
fn an_object_visiting_the_other_ear_for_24_frames_is_not_skipped() {
    let events = route(vec![
        point(0, 160, 90., 0.),
        point(160, 184, -90., 0.),
        point(184, N, 90., 0.),
    ]);
    for at in [168, 159, 160, 183, 184] {
        let az = if (160..184).contains(&at) { -90. } else { 90. };
        let x = pulse(at);
        let expected = run(vec![route(vec![point(0, N, az, 0.)])], &x, false, 512);
        for rays in [false, true] {
            for block in [1, 127, 128, 511, 1024] {
                let out = run(vec![events.clone()], &x, rays, block);
                let delta = peak_delta(&out, &expected);
                assert!(
                    delta < 1e-6,
                    "frame {at} rays={rays} block={block} max={delta} peaks={:?} expect={:?}",
                    ears(&out),
                    ears(&expected)
                );
            }
        }
    }
}

#[test]
fn jump_does_not_relocate_the_previous_impulse() {
    let x = pulse(127);
    let moving = route(vec![point(0, 128, 90., 0.), point(128, N, -90., 0.)]);
    let out = run(vec![moving], &x, true, 256);
    let old = run(vec![route(vec![point(0, N, 90., 0.)])], &x, true, 512);
    let delta = peak_delta(&out, &old);
    assert!(
        delta < 1e-6,
        "max={delta} peaks={:?} expect={:?}",
        ears(&out),
        ears(&old)
    );
}

#[test]
fn discontinuous_automation_matches_independent_gated_sources() {
    let x: Vec<_> = (0..N)
        .map(|i| ((i * 197 % 257) as f32 - 128.) / 1024.)
        .collect();
    let mut source = vec![];
    for (i, phase) in [0, 1, 63, 127, 128, 129, 259, 303, 1960, 2400, 6113, N - 1]
        .into_iter()
        .enumerate()
    {
        source.push(point(
            phase,
            N,
            if i % 2 == 0 { 45. } else { -140. },
            (i % 3) as f64 * 15.,
        ));
    }
    let expected = run(
        source
            .iter()
            .enumerate()
            .map(|(i, p)| {
                let mut p = p.clone();
                if let Some(q) = source.get(i + 1) {
                    p.duration = q.time - p.time;
                }
                route(vec![p])
            })
            .collect(),
        &x,
        false,
        512,
    );
    for rays in [false, true] {
        for block in [127, 256, 512, 1024] {
            let out = run(vec![route(source.clone())], &x, rays, block);
            let delta = peak_delta(&out, &expected);
            assert!(delta < 2e-6, "max={delta}, rays={rays}, block={block}");
        }
    }
}

#[test]
fn diffuse_restart_does_not_replay_frozen_history() {
    let mut p = vec![
        point(0, 512, 0., 0.),
        point(512, 4864, 0., 0.),
        point(4864, N, 0., 0.),
    ];
    for wet in [1., 1e-6] {
        p[0].diffuse = wet;
        p[2].diffuse = 1.;
        // Feed the entire closing window, independent of the bank's onset offset.
        let mut x = vec![0.; N];
        x[..512].fill(0.1);
        let out = run(vec![route(p.clone())], &x, true, 512);
        let peak = out[4864 * 2..].iter().map(|x| x.abs()).fold(0., f32::max);
        assert!(peak < 1e-7, "late peak {peak}");
    }
}

#[test]
fn numbered_bed_channels_are_not_reinterpreted_by_layout() {
    let x = pulse(32);
    for (label, az, el) in [
        ("M+090", 90., 0.),
        ("M-090", -90., 0.),
        ("M+110", 110., 0.),
        ("M-110", -110., 0.),
        ("U+045", 45., 45.),
        ("U-045", -45., 45.),
        ("U+135", 135., 45.),
        ("U-135", -135., 45.),
    ] {
        let mut source = point(0, N, 0., 0.);
        source.spherical = None;
        let bed = Route {
            bed: true,
            label: label.to_string(),
            ..route(vec![source])
        };
        let reference = run(vec![route(vec![point(0, N, az, el)])], &x, false, 512);
        for rear in [false, true] {
            let mut routes = vec![bed.clone()];
            if rear {
                let mut silent = point(0, N, 150., 0.);
                silent.gain = 0.;
                routes.push(Route {
                    bed: true,
                    label: "Lrs".into(),
                    ..route(vec![silent])
                });
            }
            let out = run(routes, &x, true, 511);
            let delta = peak_delta(&out, &reference);
            assert!(delta < 1e-5, "{label} rear={rear} max={delta}");
        }
    }
}

#[test]
fn lfe_is_coherent_and_has_one_calibrated_lowpass() {
    let src = Route {
        bed: true,
        lfe: true,
        label: "LFE".into(),
        ..route(vec![point(0, N, 0., 0.)])
    };
    let out = run(vec![src], &pulse(0), true, 127);
    assert!(out.chunks_exact(2).all(|lr| lr[0] == lr[1]));
    let response = |hz: f64| {
        let (mut re, mut im) = (0., 0.);
        for (i, lr) in out.chunks_exact(2).enumerate() {
            let (s, c) = (std::f64::consts::TAU * hz * i as f64 / FS).sin_cos();
            re += lr[0] as f64 * c * 2.;
            im += lr[0] as f64 * s * 2.;
        }
        20. * re.hypot(im).log10()
    };
    for (hz, db) in [(0., 7.3), (50., 6.553), (120., 1.418)] {
        let measured = response(hz);
        assert!((measured - db).abs() < 0.02, "{hz} Hz: {measured}");
    }
    assert!(response(1000.) < -82.);
}

#[test]
fn explicit_interpolation_is_not_a_cut() {
    let mut a = vec![point(0, 170, 45., -10.), point(170, 2400, -60., 20.)];
    a[1].jump = false;
    let mut b = a.clone();
    b[1].jump = true;
    b[1].interpolation = Some(b[1].duration);
    let x: Vec<_> = (0..N).map(|i| (i as f32 * 0.16).cos() * 0.05).collect();
    for rays in [false, true] {
        assert_eq!(
            run(vec![route(a.clone())], &x, rays, 256),
            run(vec![route(b.clone())], &x, rays, 127)
        );
    }
}

#[test]
fn long_score_reuses_the_same_event_slots() {
    let spans: Vec<_> = (0..12)
        .map(|i| {
            point(
                i * 650,
                (i + 1) * 650,
                if i % 2 == 0 { 80. } else { -80. },
                0.,
            )
        })
        .collect();
    let x: Vec<_> = (0..N).map(|i| (i as f32 * 0.16).cos() * 0.05).collect();
    let expected = run(
        spans.iter().cloned().map(|p| route(vec![p])).collect(),
        &x,
        false,
        512,
    );
    let out = run(vec![route(spans)], &x, true, 511);
    assert!(peak_delta(&out, &expected) < 2e-6);
}

#[test]
fn recycled_filter_keeps_the_first_sample_of_a_new_hop_interior_event() {
    for (end, restart) in [(1, 4225), (160, 4384), (160, 4390), (160, 4479)] {
        let track = route(vec![
            point(0, end, 90., 0.),
            point(end, restart, -90., 0.),
            point(restart, N, 90., 0.),
        ]);
        let x = pulse(restart);
        let expected = run(vec![route(vec![point(0, N, 90., 0.)])], &x, false, 512);
        for n in [1, 127, 511] {
            let out = run(vec![track.clone()], &x, true, n);
            let delta = peak_delta(&out, &expected);
            assert!(
                delta < 1e-6,
                "end={end} restart={restart} block={n} max={delta}"
            );
        }
    }
}

#[test]
fn hard_cut_during_a_ramp_to_the_same_endpoint_is_still_a_cut() {
    let start = point(0, 128, 45., 0.);
    let mut ramp = point(128, 2176, -90., 0.);
    ramp.jump = false;
    let x = pulse(257);
    let reference = run(vec![route(vec![point(0, N, -90., 0.)])], &x, false, 128);
    let actual = run(
        vec![route(vec![start, ramp, point(256, N, -90., 0.)])],
        &x,
        true,
        127,
    );
    assert!(peak_delta(&reference, &actual) < 1e-6);
}

#[test]
fn source_time_short_turn_uses_the_authored_front_instead_of_two_sides() {
    let mut points = vec![
        point(0, 128, 90., 0.),
        point(128, 144, -90., 0.),
        point(144, N, -90., 0.),
    ];
    for p in &mut points[1..] {
        p.jump = false;
    }
    let x = pulse(136);
    let expected = run(vec![route(vec![point(0, N, 0., 0.)])], &x, false, 128);
    let actual = run(vec![route(points)], &x, true, 511);
    let err = peak_delta(&actual, &expected);
    assert!(err < 2e-6, "center error {err}");
}

#[test]
fn source_time_distance_only_preserves_the_stationary_response() {
    for cart in [false, true] {
        let mut start = point(0, 128, 90., 0.);
        let mut end = point(128, N, 90., 0.);
        end.jump = false;
        end.xyz = end.xyz.map(|x| x * 0.5);
        end.spherical = Some([90., 0., 0.5]);
        if cart {
            start.spherical = None;
            end.spherical = None;
        }
        let points = vec![start, end];
        let x = pulse(130);
        let expected = run(vec![route(points.clone())], &x, false, 128);
        let actual = run(vec![route(points)], &x, true, 127);
        assert!(
            actual == expected,
            "radial path changed samples, cart={cart}"
        );
    }
}

#[test]
fn source_time_interpolation_stops_at_the_authored_last_sample() {
    let mut a = vec![point(0, 128, 0., 0.), point(128, 192, 0.75, 0.)];
    a[1].jump = false;
    let mut b = a.clone();
    b[1].jump = true;
    b[1].interpolation = Some(b[1].duration);
    let x = pulse(191);
    let ordinary = run(vec![route(a)], &x, true, 512);
    let explicit = run(vec![route(b)], &x, true, 256);
    assert!(
        ordinary == explicit,
        "final step error {}",
        peak_delta(&ordinary, &explicit)
    );
}

#[test]
fn source_time_steady_tone_and_noise_follow_fixed_source_superposition() {
    // Continuous broadband + 937.5 Hz, every emission gets a separately rendered impulse.
    let start = 197;
    let count = 192;
    let mut points = vec![
        point(0, start, -42., 6.),
        point(start, start + 1792, -30., 18.),
    ];
    points[1].jump = false;
    points[0].gain = 0.45;
    points[1].gain = 0.9;
    let mut input = vec![0.; N];
    let mut reference = vec![0.; N * 2];
    let mut seed = 134u32;
    for f in 0..count {
        let n = start + f;
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        let x = 0.01
            * ((n as f32 * std::f32::consts::TAU * 937.5 / 48000.).cos()
                + (seed as i32) as f32 / 2147483648.);
        input[n] = x;
        let w = f as f64 / 1792.;
        let pose = point(0, 1024, -42. + 12. * w, 6. + 12. * w);
        let mut impulse = vec![0.; 1024];
        impulse[0] = x * (0.45 + 0.45 * w) as f32;
        let y = run(vec![route(vec![pose])], &impulse, false, 128);
        for (sum, sample) in reference[2 * n..].iter_mut().zip(y) {
            *sum += sample;
        }
    }
    let actual = run(vec![route(points)], &input, true, 127);
    assert!(actual.len() > reference.len() && actual[reference.len()..].iter().all(|v| *v == 0.));
    let err = actual
        .iter()
        .zip(&reference)
        .map(|(a, b)| (a - b).powi(2))
        .sum::<f32>();
    let signal = reference.iter().map(|a| a * a).sum::<f32>();
    let residual = 10. * (err / signal).log10();
    println!("tone/noise relative error {residual:.3} dB");
    assert!(residual < -25.);
}

#[test]
fn fractional_event_never_reaches_a_sample_before_its_time() {
    let mut p = vec![
        point(0, 64, 0., 0.),
        point(64, 65, 90., 0.),
        point(65, N, 90., 0.),
    ];
    p[0].duration = 64.5 / FS;
    p[1].time = 64.5 / FS;
    p[2].time = 65.5 / FS;
    p[2].duration -= 0.5 / FS;
    p[1].jump = false;
    p[2].jump = false;
    for (frame, az) in [(64, 0.), (65, 45.), (66, 90.)] {
        let x = pulse(frame);
        let y = run(vec![route(p.clone())], &x, true, 128);
        let r = run(vec![route(vec![point(0, N, az, 0.)])], &x, false, 512);
        let d = peak_delta(&y, &r);
        assert!(d < 2e-6, "fractional frame {frame} error {d}");
    }
}

#[test]
fn cartesian_turn_close_to_listener_uses_instantaneous_bearing() {
    let mut p = vec![point(0, 128, 0., 0.), point(128, 256, -90., 0.)];
    p[0].spherical = None;
    p[1].spherical = None;
    p[1].xyz = [0.0001, 0., 0.];
    p[1].jump = false;
    let x = pulse(255);
    let az = -(127.0_f64 * 0.0001).atan().to_degrees();
    let y = run(vec![route(p)], &x, true, 127);
    let r = run(vec![route(vec![point(0, N, az, 0.)])], &x, false, 512);
    let d = peak_delta(&y, &r);
    assert!(d < 2e-6, "near-center error {d}");
}
