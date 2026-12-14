# SONiVERSE RenderCore

[简体中文](README.zh-CN.md)

**RenderCore** is a new Rust binaural rendering system developed at **SONiVERSE STUDIO** by team member **Jason**. It turns decoded audio and authored source positions into a two-channel headphone mix, preserving directional cues for fixed and moving sources. The core is already integrated into **SONiVERSE SUPERENCODER 4.6.5** for real-time binaural playback and offline binaural export.

**RenderCore is an independent implementation. It does not use or require Dolby's binaural rendering technology, SDKs, or HRTF data, and is not affiliated with, certified by, or endorsed by Dolby.**

## Capabilities and specifications

| Area | Specification |
| --- | --- |
| Audio interface | Interleaved finite Float32 PCM at 48 kHz in; interleaved Float32 stereo (left/right) at 48 kHz out. |
| Spatial scene | Zero-based source routing, fixed or moving object positions, linear gains, bed routing and LFE. Source positions may be Cartesian or spherical. |
| Coordinates | Cartesian order: right, front, up. Authored spherical angles: azimuth positive left, elevation positive up. The `polar()` helper takes a right-positive azimuth, so negate the authored azimuth when calling it. |
| Measured HRTF | Embedded University of York SADIE II measurements using a Neumann KU 100 dummy head: 794 directions, 256 HRIR taps per ear and direction, per-ear delay metadata and a single bank-wide gain. [Data provenance and licensing](NOTICE.md). |
| Rendering | Direction-dependent binaural convolution and direct-path trajectory tracking for supported motion. 512-point overlap-save FFT with an internal 128-frame hop (about 2.67 ms at 48 kHz). The hop is **not** end-to-end device latency. |
| Low frequencies | Separate delay-aligned LFE path with a 120 Hz low-pass filter. |
| Runtime | Rust 1.98 or newer, Cargo, and a native linker. Initial build and tests were verified on Windows x64; qualify other targets in your own CI. |

This repository distributes the standalone rendering core, not the entire SuperEncoder application. Your application handles media decoding and resampling, parsing master files into scene metadata, audio devices, file writers and delivery codecs. The current standalone build uses its embedded HRTF bank; it does not load arbitrary SOFA files.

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

```sh
cargo test --locked --release
cargo run --locked --release -- render mono.f32 stereo.f32 60 20
```

The CLI accepts headerless mono little-endian Float32 PCM at 48 kHz and writes headerless interleaved stereo at 48 kHz. The last two arguments are azimuth and elevation in degrees. Use a new output filename. See the [streaming tests](tests/stream.rs) for scene and block handling.

[Download the RenderCore headphone demo](samples/orbit-d1-r3.wav) · 48 kHz / 16-bit stereo WAV. Over eight seconds, the same synthetic sound circles the listener. Try stereo headphones at low volume with any additional spatial processing turned off. Localization varies by listener and headphone fit.

## License and attribution

SONiVERSE STUDIO’s own code is [MIT licensed](LICENSE). The University of York dataset and libear-derived coordinate math retain their applicable [Apache-2.0 terms](licenses/Apache-2.0.txt). Read and retain the [third-party notices](NOTICE.md) when redistributing those materials.
