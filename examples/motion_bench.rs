//! Run with cargo run --locked --release --example motion_bench.
//! Back-to-back DSP calls, no device or real-time scheduler. D1 stays active.
use soniverse_binaural::{
    Renderer, Settings,
    adm::{AdmScene, Position, Route, polar},
};
use std::time::Instant;

const RATE: usize = 48_000;
const BLOCK: usize = 512;
const WARM: usize = 32;
const RUN: usize = 512;
const FRAMES: usize = (WARM + RUN) * BLOCK;

fn scene(channels: usize) -> AdmScene {
    // The first eight blocks hold the initial pose, entirely within warm-up.
    // Each subsequent 128-frame hop moves 0.75-0.875 degrees in azimuth.
    const STEP: usize = BLOCK * 8;
    let mut routes = Vec::with_capacity(channels);
    for channel in 0..channels {
        let sign = if channel % 2 == 0 { 1.0 } else { -1.0 };
        let mut positions = Vec::new();
        for k in 0..FRAMES / STEP {
            let bearing = (channel * 137) as f64 + sign * (k * (24 + channel % 5)) as f64;
            let az = (bearing + 180.0).rem_euclid(360.0) - 180.0;
            let el = (((channel * 7 + k * 5) % 120) as f64 - 60.0).abs() - 30.0;
            positions.push(Position {
                time: (k * STEP) as f64 / RATE as f64,
                duration: STEP as f64 / RATE as f64,
                gain: 1.0,
                spherical: Some([az, el, 1.0]),
                xyz: polar(-az, el),
                ..Default::default()
            });
        }
        routes.push(Route {
            channel,
            positions,
            ..Default::default()
        });
    }
    AdmScene {
        sample_rate: RATE as u32,
        channels,
        frames: FRAMES as u64,
        routes,
    }
}

// FNV-1a over little-endian Float32 bits, including signed zeros.
fn fingerprint(samples: &[f32]) -> u64 {
    let mut hash = 0xcbf29ce484222325_u64;
    for &sample in samples {
        assert!(sample.is_finite());
        for byte in sample.to_le_bytes() {
            hash = (hash ^ u64::from(byte)).wrapping_mul(0x100000001b3);
        }
    }
    hash
}

fn stats(label: &str, ns: &mut [u128]) {
    ns.sort_unstable();
    let ms = |p: usize| ns[(p * ns.len()).div_ceil(100) - 1] as f64 / 1e6;
    let misses = ns
        .iter()
        .filter(|&&t| t * RATE as u128 > BLOCK as u128 * 1_000_000_000)
        .count();
    println!(
        "{label} n={} p50_ms={:.6} p95_ms={:.6} p99_ms={:.6} max_ms={:.6} misses={misses}",
        ns.len(),
        ms(50),
        ms(95),
        ms(99),
        ms(100)
    );
}

fn run(scene: &AdmScene, input: &[f32], rays: bool) -> u64 {
    let settings = Settings {
        d1_direct_rays: rays,
    };
    let parallel = std::env::args().any(|arg| arg == "--parallel");
    let mut renderer = if parallel {
        Renderer::new_parallel(scene, &settings)
    } else {
        Renderer::new(scene, &settings)
    }
    .unwrap();
    let mut pcm = Vec::with_capacity(FRAMES * 2);
    let mut output = [0.0; BLOCK * 2];
    let mut timings = [0; WARM + RUN];
    for (i, elapsed) in timings.iter_mut().enumerate() {
        let stride = BLOCK * scene.channels;
        let block = &input[i * stride..(i + 1) * stride];
        let seconds = (i * BLOCK) as f64 / RATE as f64;
        let start = Instant::now();
        let result = renderer.process_into(block, seconds, &mut output);
        *elapsed = start.elapsed().as_nanos();
        assert_eq!(result.unwrap(), output.len());
        pcm.extend_from_slice(&output);
    }
    let tail = renderer.tail().unwrap();
    assert!(renderer.tail().unwrap().is_empty());
    assert!(pcm.len() == FRAMES * 2 && pcm.iter().any(|v| *v != 0.0));
    assert!(tail.len().is_multiple_of(2) && tail.iter().any(|v| *v != 0.0));
    let body = fingerprint(&pcm);
    let drain = fingerprint(&tail);
    pcm.extend_from_slice(&tail);
    let full = fingerprint(&pcm);
    if parallel && std::env::args().any(|arg| arg == "--verify") {
        let mut serial = Renderer::new(scene, &settings).unwrap();
        let mut reference = vec![0.; FRAMES * 2];
        serial.process_into(input, 0., &mut reference).unwrap();
        reference.extend(serial.tail().unwrap());
        assert_eq!(serial.delay(), renderer.delay());
        assert_eq!(pcm.len(), reference.len());
        assert!(
            pcm.iter()
                .zip(&reference)
                .all(|(a, b)| a.to_bits() == b.to_bits())
        );
        println!("verified {} samples including tail", pcm.len());
    }
    println!(
        "routes={} r3={rays} parallel={parallel} lanes={} delay_frames={} pcm_frames={FRAMES} tail_frames={} \
         fnv64_pcm={body:016x} fnv64_tail={drain:016x} fnv64_full={full:016x}",
        scene.channels,
        renderer.processing_lanes(),
        renderer.delay(),
        tail.len() / 2
    );
    let (warm, measured) = timings.split_at_mut(WARM);
    stats("warmup", warm);
    stats("measured", measured);
    full
}

fn main() {
    println!(
        "D1 rate={RATE} block={BLOCK} budget_ms={:.9} nearest_rank process_into_only",
        BLOCK as f64 * 1000.0 / RATE as f64
    );
    for channels in [16, 118] {
        let scene = scene(channels);
        let mut seed = 0x5eed1234_u32;
        let input: Vec<f32> = (0..FRAMES * channels)
            .map(|_| {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                (seed as i32 >> 8) as f32 / 1_073_741_824.0
            })
            .collect();
        println!("routes={channels} fnv64_input={:016x}", fingerprint(&input));
        let d1 = run(&scene, &input, false);
        let r3 = run(&scene, &input, true);
        assert_ne!(d1, r3, "moving fixture did not distinguish R3");
    }
}
