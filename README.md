<h1 align="center">SONiVERSE RenderCore</h1>

<p align="center">
  <a href="README.zh-CN.md">简体中文</a> ·
  <a href="#capabilities-and-specifications">Specifications</a> ·
  <a href="#moving-source-direction-compensation">Direction compensation</a> ·
  <a href="#integrate-into-your-project">Integration</a> ·
  <a href="#test-and-listen">Tests &amp; listening</a>
</p>

**RenderCore** is a new Rust binaural rendering system developed at **SONiVERSE STUDIO** by team member **Jason**. It turns decoded audio and authored source positions into a two-channel headphone mix, preserving directional cues for fixed and moving sources. The core is already integrated into **SONiVERSE SUPERENCODER 4.6.5** for real-time binaural playback and offline binaural export.

> **RenderCore is an independent implementation. It does not use or require Dolby's binaural rendering technology, SDKs, or HRTF data, and is not affiliated with, certified by, or endorsed by Dolby.**

## Capabilities and specifications

| Area | Specification |
| --- | --- |
| Audio interface | Interleaved finite Float32 PCM at 48 kHz in; interleaved Float32 stereo (left/right) at 48 kHz out. |
| Spatial scene | Zero-based source routing, fixed or moving object positions, linear gains, bed routing and LFE. Source positions may be Cartesian or spherical. |
| Coordinates | Cartesian order: right, front, up. Authored spherical angles: azimuth positive left, elevation positive up. The `polar()` helper takes a right-positive azimuth, so negate the authored azimuth when calling it. |
| Measured HRTF | Embedded University of York SADIE II measurements using a Neumann KU 100 dummy head: 794 directions, 256 HRIR taps per ear and direction, per-ear delay metadata and a single bank-wide gain. [Data provenance and licensing](NOTICE.md). |
| Rendering | D1 uses 512-point frequency-domain preparation and a 128-frame internal hop (2.67 ms at 48 kHz). Continuous point trajectories use time-domain accumulation. Other routes retain overlap-save processing. Device latency is separate. |
| Low frequencies | Separate delay-aligned LFE path with a 120 Hz low-pass filter. |
| Runtime | Rust 1.98 or newer, Cargo, and a native linker. Initial build and tests were verified on Windows x64; qualify other targets in your own CI. |

This repository distributes the standalone rendering core, not the entire SuperEncoder application. Your application handles media decoding and resampling, parsing master files into scene metadata, audio devices, file writers and delivery codecs. The current standalone build uses its embedded HRTF bank; it does not load arbitrary SOFA files.

## Moving-source direction compensation

Enable `Settings { d1_direct_rays: true }` for authored motion. The default remains off. For an impulse from a moving object, the direction at emission determines **both** ear responses through their final taps. An object turning while that impulse is still travelling through the filter cannot turn the old impulse with it.

1. Evaluate spherical short arcs or Cartesian bearings on the input timeline. Split at authored events, including the two sample boundaries around a fractional event.
2. Evaluate D1 at the ends of each interval. Refine turns by angular change and ordinary intervals by relative change in the **combined** left and right responses. Both ears use the same interpolation weights, with their own calibrated delay and spectrum.
3. Accumulate the complete response of each input sample into a preallocated buffer. No future PCM is read. Drain the tail once. The common processing delay stays at 192 frames for these D1-only scenes and 512 with aligned LFE.

Source-time processing is for continuous, directional point objects. Static and radial controls, beds, LFE, spread, exclusion zones, hard cuts, discontinuous or unusually dense automation and ambiguous crossings retain their existing paths. This is direct-path rendering. It models no walls, head tracker or personalized HRTF.

**Signal check.** A static D1 render at each emission bearing supplies the reference. Against the [previous R3 revision](https://github.com/SONiVERSE-STUDIO/SONiVERSE-RenderCore/tree/5c06f34069c9a6f83d32e5c48dbc4258b0fe5fa23cda804e78b99da59c216f83), relative stereo error across 91 positions fell from −13.53 to −45.48 dB. Weighted interaural phase error fell from 0.226 to 0.0023 rad RMS. The 36 held-out positions improved from −12.24 to −44.53 dB. The additional 15-point set improved from −15.66 to −43.14 dB. These synthetic cases are now public for reproduction. Future tuning needs fresh holdouts. This measures agreement with the renderer’s own stationary responses. Human front/back and elevation judgments still require listening.

**Cost.** On the test PC, 118 moving routes at 48 kHz took 5.71 ms at P99 against 10.67 ms per 512 frames, up from about 3.48 ms. No deadline misses occurred in those 512 measured calls. Benchmark on your own hardware, especially for synchronized fast turns.

### Short events and wide scenes

A hard jump gates the incoming signal at its authored frame. The outgoing filter finishes its own tail. This matters when an object visits the other side for less than the 128-frame filter hop. Explicit interpolation stays continuous. Numbered bed labels keep their authored bearing.

`Renderer::new` runs on one thread. For dense scenes use `Renderer::new_parallel(&scene, &settings)?` and check `renderer.processing_lanes()`. The renderer prepares up to eight lanes when at least 64 non-LFE routes are present and the machine permits it. Each lane renders independent sources for the current hop. The producer mixes in source order. The audio callback should only consume prepared PCM. The parallel path adds no PCM lookahead.

Run `cargo run --locked --release --example motion_bench -- --parallel --verify` to compare serial and parallel samples, including the tail, and measure the local 512-frame render budget. A CPU deadline measurement cannot establish device latency or perceptual accuracy.

## Integrate into your project

1. **Add the dependency.** Clone this repository and pin the revision you validated. In your application's `Cargo.toml`, point the dependency at that checkout. The Cargo package is `soniverse-binaural`; its Rust import is `soniverse_binaural`. It is not published to crates.io.
2. **Prepare audio and scene metadata.** Decode and, if needed, resample to interleaved 48 kHz Float32. Create an `AdmScene` with input channel count and zero-based `Route` entries. For moving sources, supply time-ordered `Position` values in seconds with explicit durations and linear gains.
3. **Render in order.** Construct a `Renderer` per continuous stream, outside the audio callback. Pass consecutive blocks and their cumulative timeline positions to `process_into()`. Reserve two output samples per input frame. Its return value counts **samples**, while `delay()` counts **frames**.
4. **Choose the output lifecycle.** In real time, feed the returned stereo samples to your output device and account for algorithm and device buffering separately. Do not trim delay on every block. For offline export, append `tail()` once, compensate the common delay once if alignment is needed, and check peaks before encoding. Reinitialize the renderer after a seek or discontinuity.

```toml
[dependencies]
soniverse-binaural = { path = "../SONiVERSE-RenderCore" }
```

With those dependencies in place, this example renders one source to a stereo buffer:

```rust
use soniverse_binaural::{adm::{polar, AdmScene, Position, Route}, Renderer, Settings};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let source = Position {
        time: 0.0,
        duration: 1.0,
        gain: 1.0,
        xyz: polar(-30.0, 10.0),
        spherical: Some([30.0, 10.0, 1.0]),
        ..Default::default()
    };
    let scene = AdmScene {
        sample_rate: 48_000,
        channels: 1,
        frames: 48_000,
        routes: vec![Route { channel: 0, positions: vec![source], ..Default::default() }],
    };

    let mut renderer = Renderer::new(&scene, &Settings::default())?;
    let mut input = vec![0.0_f32; 48_000];
    input[0] = 0.1;
    let mut stereo = Vec::new();
    let mut output = [0.0_f32; 1024];

    for (i, block) in input.chunks(512).enumerate() {
        let seconds = (i * 512) as f64 / 48_000.0;
        let samples_written = renderer.process_into(block, seconds, &mut output)?;
        stereo.extend_from_slice(&output[..samples_written]);
    }

    // Offline only: append the tail and compensate the common delay once.
    let delay_frames = renderer.delay();
    stereo.extend(renderer.tail()?);
    stereo.drain(..2 * delay_frames);
    assert!(stereo.iter().any(|sample| sample.abs() > 0.0));
    Ok(())
}
```

For non-Rust hosts, keep the Rust engine in a native wrapper and expose a small C ABI or a sidecar process. This repository does not ship that bridge.

## Test and listen

> Compare [D1](samples/orbit-d1.wav) and [D1 with R3](samples/orbit-d1-r3.wav) on ordinary stereo headphones at low volume. Both use the same eight-second synthetic chirps and noise, starting on the left and passing in front, to the right, then behind. Each clip uses one linked stereo gain to match RMS. Disable other spatial processing. Try both orders and listen for a continuous path across the center and behind you. Use a fresh directory for the demo command.

```sh
cargo test --locked --release
cargo run --locked --release --example source_time_probe
cargo run --locked --release --example source_time_probe -- --holdout
cargo run --locked --release --example source_time_probe -- --blind
cargo run --locked --release -- demo new-listening-dir
cargo run --locked --release -- render mono.f32 stereo.f32 60 20
```

The CLI accepts headerless mono little-endian Float32 PCM at 48 kHz and writes headerless interleaved stereo at 48 kHz. The last two arguments are azimuth and elevation in degrees. Use a new output filename. See the [streaming tests](tests/stream.rs) for scene and block handling.

## License and attribution

SONiVERSE STUDIO’s own code in this revision is available under [MIT + No Claude (MITNC-1.0)](LICENSE) (`LicenseRef-MITNC-1.0`). Section 2 excludes Anthropic and the parties defined there. Earlier MIT releases retain their original terms.

The University of York dataset and libear-derived coordinate math retain their applicable [Apache-2.0 terms](licenses/Apache-2.0.txt). Read and retain the [third-party notices](NOTICE.md) when redistributing those materials.
