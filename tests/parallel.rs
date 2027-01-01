//! Compare simultaneous streaming and offline instances to one serial render.
//! On small hosts new_parallel can legitimately fall back to serial execution.
use soniverse_binaural::{
    Renderer, Settings,
    adm::{AdmScene, Position, Route, polar},
};

const FS: usize = 48_000;
const CHANNELS: usize = 70;
const FRAMES: usize = 1793;

fn scene() -> AdmScene {
    let mut routes = Vec::new();
    for channel in 0..CHANNELS {
        let lfe = matches!(channel, 1 | 32 | 65);
        let az = (channel * 137 % 320) as f64 - 160.;
        let point = |start: usize, end: usize, angle: f64, jump: bool| Position {
            time: start as f64 / FS as f64,
            duration: (end - start) as f64 / FS as f64,
            gain: 1.,
            xyz: polar(-angle, 15.),
            spherical: Some([angle, 15., 1.]),
            diffuse: if channel % 13 == 0 { 0.3 } else { 0. },
            jump,
            ..Default::default()
        };
        let positions = if lfe {
            vec![point(0, FRAMES, 0., false)]
        } else if channel % 14 == 12 {
            vec![
                point(0, 127, 90., true),
                point(127, 129, -90., true),
                point(129, FRAMES - 1, 80., true),
                point(FRAMES - 1, FRAMES, -45., true),
            ]
        } else {
            vec![point(0, 193, az, false), point(193, FRAMES, az + 14., false)]
        };
        routes.push(Route {
            channel,
            bed: lfe,
            lfe,
            positions,
            ..Default::default()
        });
    }
    AdmScene {
        sample_rate: FS as u32,
        channels: CHANNELS,
        frames: FRAMES as u64,
        routes,
    }
}

fn render(mut renderer: Renderer, input: &[f32], blocks: &[usize]) -> Vec<f32> {
    let mut pcm = vec![0.; FRAMES * 2];
    let mut start = 0;
    for &size in blocks.iter().cycle() {
        let end = (start + size).min(FRAMES);
        let n = renderer
            .process_into(
                &input[start * CHANNELS..end * CHANNELS],
                start as f64 / FS as f64,
                &mut pcm[start * 2..end * 2],
            )
            .unwrap();
        assert_eq!(n, (end - start) * 2);
        start = end;
        if start == FRAMES {
            break;
        }
    }
    let tail = renderer.tail().unwrap();
    assert!(pcm.iter().any(|&x| x != 0.));
    assert!(tail.iter().any(|&x| x != 0.));
    assert!(renderer.tail().unwrap().is_empty());
    pcm.extend(tail);
    assert!(pcm.iter().all(|x| x.is_finite()));
    pcm
}

#[test]
fn concurrent_stream_and_export_match_serial_bits_including_tail() {
    let scene = scene();
    let input: Vec<_> = (0..CHANNELS * FRAMES)
        .map(|i| ((i * 73 % 251) as f32 - 125.) / 16384.)
        .collect();
    for rays in [false, true] {
        let settings = Settings {
            d1_direct_rays: rays,
        };
        let serial = Renderer::new(&scene, &settings).unwrap();
        let delay = serial.delay();
        let expected = render(serial, &input, &[FRAMES]);
        let stream = Renderer::new_parallel(&scene, &settings).unwrap();
        let export = Renderer::new_parallel(&scene, &settings).unwrap();
        assert_eq!(stream.delay(), delay);
        assert_eq!(export.delay(), delay);
        let (live, file) = std::thread::scope(|scope| {
            let live = scope.spawn(|| render(stream, &input, &[1, 63, 127, 129, 512]));
            let file = render(export, &input, &[1024]);
            (live.join().unwrap(), file)
        });
        for (name, output) in [("stream", live), ("export", file)] {
            assert_eq!(output.len(), expected.len());
            for (i, (a, b)) in output.iter().zip(&expected).enumerate() {
                assert_eq!(a.to_bits(), b.to_bits(), "{name} rays={rays} sample={i}");
            }
        }
    }
}

#[test]
fn stop_with_a_partial_hop_then_restart() {
    let scene = scene();
    let settings = Settings::default();
    let input = vec![0.001; 129 * CHANNELS];
    for _ in 0..2 {
        let mut renderer = Renderer::new_parallel(&scene, &settings).unwrap();
        let mut output = [0.; 258];
        assert_eq!(renderer.process_into(&input, 0., &mut output).unwrap(), 258);
        // Stop without draining and join workers while the last hop is incomplete.
    }
}
