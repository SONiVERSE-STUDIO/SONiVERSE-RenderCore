use soniverse_binaural::{
    Renderer, Settings,
    adm::{AdmScene, Position, Route, polar},
};

fn fixture(az: f64, moving: bool, label: &str) -> AdmScene {
    let pos = |time, duration, angle: f64, elevation: f64| Position {
        time,
        duration,
        gain: 1.,
        xyz: polar(-angle, elevation),
        spherical: if label.is_empty() {
            Some([angle, elevation, 1.])
        } else {
            None
        },
        ..Default::default()
    };
    let positions = if moving {
        vec![pos(0., 0.01, az, 0.), pos(0.01, 0.49, -120., 50.)]
    } else {
        vec![pos(0., 0.5, az, 0.)]
    };
    AdmScene {
        sample_rate: 48000,
        channels: 1,
        frames: 23999,

        routes: vec![Route {
            label: label.into(),
            bed: !label.is_empty(),
            lfe: label == "LFE",
            positions,
            ..Default::default()
        }],
    }
}

fn run(scene: &AdmScene, rays: bool, block: usize) -> Vec<f32> {
    let cfg = Settings {
        d1_direct_rays: rays,
    };
    let mut r = Renderer::new(scene, &cfg).unwrap();
    let mut pcm: Vec<f32> = (0..scene.frames)
        .map(|i| ((i as f32) * 0.059).sin() * 0.02)
        .collect();
    *pcm.last_mut().unwrap() = 0.3;
    let mut out = vec![0.; pcm.len() * 2];
    for (i, x) in pcm.chunks(block).enumerate() {
        let n = r
            .process_into(x, (i * block) as f64 / 48000., &mut out[i * block * 2..])
            .unwrap();
        assert_eq!(n, x.len() * 2);
    }
    out.extend(r.tail().unwrap());
    assert!(r.tail().unwrap().is_empty());
    assert!(out.iter().all(|v| v.is_finite()));
    assert!(out[pcm.len() * 2..].iter().any(|v| v.abs() > 1e-6));
    out
}

#[test]
fn trajectory_and_partitions() {
    let s = fixture(85., true, "");
    let rays = run(&s, true, 512);
    for n in [127, 256, 1024] {
        assert!(rays == run(&s, true, n));
    }
    assert!(rays != run(&s, false, 512));
}

#[test]
fn bed_and_lfe() {
    for label in ["LFE", "L", "R"] {
        let s = fixture(0., false, label);
        let v = run(&s, true, 512);
        assert!(v == run(&s, false, 512));
        if label == "LFE" {
            assert!(v.chunks_exact(2).all(|x| x[0] == x[1]));
        }
    }
}

#[test]
fn rejects_wrong_rate_and_missing_input() {
    let mut s = fixture(0., false, "");
    s.sample_rate = 44100;
    assert!(Renderer::new(&s, &Settings::default()).is_err());
    s.sample_rate = 48000;
    s.routes[0].channel = 1;
    assert!(Renderer::new(&s, &Settings::default()).is_err());
}

#[test]
fn mirrored_arrivals() {
    let peak = |az, ear| {
        let s = fixture(az, false, "");
        let mut r = Renderer::new(&s, &Settings::default()).unwrap();
        let mut x = [0.; 1024];
        x[0] = 1.;
        let mut y = [0.; 2048];
        r.process_into(&x, 0., &mut y).unwrap();
        y.iter()
            .skip(ear)
            .step_by(2)
            .enumerate()
            .max_by(|a, b| a.1.abs().total_cmp(&b.1.abs()))
            .unwrap()
            .0
    };
    assert!(peak(90., 0) < peak(90., 1));
    assert!(peak(-90., 0) > peak(-90., 1));
}
