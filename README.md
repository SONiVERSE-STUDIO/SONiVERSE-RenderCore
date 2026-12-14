# SONiVERSE Binaural

[简体中文](README.zh-CN.md)

Render decoded 48 kHz sources to stereo headphones in Rust. This standalone subset of SONiVERSE SUPERENCODER 4.6.5 keeps calibrated **D1** and its optional **R3 direct-path ray tracing**. It uses the measured SADIE II D1 responses.

## Hear the same moving source

[Download D1](samples/orbit-d1.wav) · [Download D1 with R3](samples/orbit-d1-r3.wav)

Use ordinary stereo headphones at low volume with extra spatial processing off. The source moves left → front → right → back → left over eight seconds. Listen for continuity as it crosses the front and rear. Differences can be subtle and depend on the listener.

The [demo generator](src/main.rs) creates identical synthetic noise and chirp bursts (seed 42) and the same trajectory for both renders. Each stereo pair gets one linked gain to match combined RMS to 0.04 before 16-bit WAV conversion. No recordings are used. The library does not apply this demo gain.

## Run locally

Use Rust 1.98 or later with Cargo and a working native linker. Cargo downloads one dependency on first build. Tested on Windows x64 with Rust 1.99.1. Run from the checkout.

```sh
cargo test --locked --release
cargo run --locked --release -- demo my-listening-set
cargo run --locked --release -- render mono.f32 stereo.f32 60 20
```

Use a new directory for the demo and a new file for render. The render command takes **headerless little-endian float32 mono at 48 kHz** and writes headerless stereo at the same rate, including the tail after trimming common delay. The last two arguments are azimuth (−180 to 180 degrees, positive left) and elevation (−90 to 90, positive up). This in-memory utility uses a fixed D1 source. For streaming and automation use the library. Leave headroom and check for peaks before integer conversion.

## Rust API

Add a local checkout with `cargo add --path ../SONiVERSE-Binaural` in a sibling Rust project.

```rust
use soniverse_binaural::{Renderer, Settings, adm::{AdmScene, Position, Route, polar}};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let point = |t, duration, az: f64| Position {
        time: t, duration, xyz: polar(-az, 0.0),
        spherical: Some([az, 0.0, 1.0]), gain: 1.0, ..Default::default()
    };
    let scene = AdmScene {
        sample_rate: 48000, channels: 1, frames: 48000,
        routes: vec![Route {
            positions: vec![point(0.0, 0.01, 60.0), point(0.01, 0.99, -60.0)],
            ..Default::default()
        }],
    };
    let settings = Settings { d1_direct_rays: true };
    let mut engine = Renderer::new(&scene, &settings)?;
    let mut mono = vec![0.0; 48000];
    mono[0] = 0.1;
    let mut stereo = Vec::new();
    let mut block = [0.0; 1024];
    for (i, x) in mono.chunks(512).enumerate() {
        let used = engine.process_into(x, (i * 512) as f64 / 48000.0, &mut block)?;
        stereo.extend_from_slice(&block[..used]);
    }
    stereo.extend(engine.tail()?);
    stereo.drain(..2 * engine.delay());
    assert!(stereo.iter().any(|x| x.abs() > 0.0));
    Ok(())
}
```

- Use one renderer per continuous stream. Prepare it outside the device callback. Supply finite interleaved samples, zero-based route indices and positions ordered by start time in seconds. Set duration and linear gain explicitly. Non-jump blocks interpolate from the prior position over their duration. For Cartesian data use right/front/up. For spherical data set both fields as shown. The helper `polar` takes a right-positive angle.
- Supply two output samples per input frame. The return count is **samples**, while `delay()` is **frames**. Pass consecutive blocks from one timeline. Recreate the renderer after a discontinuity. Drain once on completion. Keep delay for real-time scheduling and compensate only once for aligned files.

## Scope

D1 is the default. Set `d1_direct_rays` to true to enable R3 for object motion. It tracks the direct source-to-listener direction, accounts for interpolation and guards against anticipating jumps or extrapolating through the listener. Fixed beds and LFE keep their D1 routing. There is no scene geometry, occlusion or reflected sound. The trajectory tests measure control directions, not perceived localization.

This subset uses the application's standard Mid processing. It accepts decoded PCM and route data. It does not parse master files, load arbitrary SOFA files, control devices or encode delivery formats. See [streaming tests](tests/stream.rs).

## Licensing

The [MIT license](LICENSE) covers SONiVERSE STUDIO's own code. The modified York data and libear-derived coordinate conversion retain [Apache-2.0](licenses/Apache-2.0.txt). Keep the [notices](NOTICE.md) with the data and rendered examples. The examples demonstrate this implementation only.
