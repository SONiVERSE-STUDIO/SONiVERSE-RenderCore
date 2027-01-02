<h1 align="center">SONiVERSE RenderCore</h1>

<p align="center"><strong>Binaural rendering in Rust for headphone monitoring and offline production</strong></p>

<p align="center">
  <a href="README.zh-CN.md">简体中文</a> ·
  <a href="#listen">Listen</a> ·
  <a href="#signal-path">Signal path</a> ·
  <a href="#d1">D1</a> ·
  <a href="#r3">R3</a> ·
  <a href="#measurements">Measurements</a> ·
  <a href="#integration">Integration</a>
</p>

A source on your left emits a click. One sample later, the mixer moves the object to your right. **Which side should the rest of that click arrive from?**

RenderCore aims to let that first response finish on the left while the next one starts on the right. **D1** determines what a direction sounds like at each ear. **R3** determines which direction belongs to each sound along a moving trajectory. The research branch takes that decision down to individual input samples.

Developed by **Jason at SONiVERSE STUDIO**, RenderCore takes decoded multichannel PCM and an authored scene and produces a stereo headphone mix. SONiVERSE SUPERENCODER has used the core for live monitoring and offline binaural export since **4.6.5**. This standalone library also makes it possible to build audio tools, inspect object motion and repeat the signal tests independently.

| Start here | What you get |
| --- | --- |
| [`main`][main-ref] | D1 by default. Enable `d1_direct_rays` to let R3 compensate for filter-update timing along authored trajectories. |
| [`dsp/trajectory-continuity`][preview-ref] | Research branch. R3 adds source-time rendering for eligible moving points. The branch also has sub-block event handling, explicit bed bearings and an optional parallel renderer. |

R3 defaults to off on both branches. Research features are marked below. A **direct ray** connects the source and listener. The HRTF lookup uses the bearing from the listener towards the source. The model adds no room geometry, reflections, occlusion or reverb.

## Listen

Use stereo headphones at a low level, check left and right, and turn off any additional spatial processing. All three files use the same synthetic bursts of noise and a frequency sweep. A burst sounds every half second as the source makes one circuit in about eight seconds.

| Download WAV | What to listen for |
| --- | --- |
| [A · D1][audio-base] | Establish where the sides, front and back appear to you. This file is byte-identical on both branches. |
| [B · D1 + R3 on main][audio-main] | Compare with A as the source crosses the front. Do the attack and decay seem to point to the same place? |
| [C · D1 + R3 on the research branch][audio-preview] | Compare with B through the centre and around the back. The differences can be subtle. |

**Approximate path · 0 s left → 2 s front → 4 s right → 6 s rear → 8 s left again.**

Try the bursts at 2 and 6 seconds. Over the first 100 ms at each of those times in C, the left channel measures **−0.14 and +0.08 dB** relative to the right. Both pairs of levels nearly match, yet one burst is directly ahead and the other directly behind. Listen for a change in the high-frequency shape of the attacks. A stereo level meter alone gives very little information about that distinction.

The [generator](src/main.rs) uses a fixed seed of 42. One gain per file brings the combined stereo RMS to 0.04 before quantization, keeping the ear-to-ear balance intact. The 48 kHz, 16-bit stereo WAVs contain 384,320 frames including the tail. This level matching applies only to the demos. Anatomy and headphone fit affect front/back and height perception.

## Signal path

```text
48 kHz PCM + AdmScene
          │
  Route × gain(t) ─┬─ Object → direction / extent → D1 (+ R3) ─┐
                   ├─ Bed    → fixed bearing      → D1 ────────┤
                   └─ LFE    → 120 Hz low-pass    → L = R ─────┘
                                                               │
                   Float32 [L, R, L, R, …] ← aligned sum ──────┘
```

Every route has its own filter history. Objects and bed channels acquire their binaural cues individually before summation. LFE joins the mix after separate alignment. Monitoring and export can use separate `Renderer` instances with the same scene. They share read-only D1 data while keeping independent clocks, histories and pending output.

### From scene to bearing

| Input | How RenderCore reads it |
| --- | --- |
| Source and time | `Route.channel` is a zero-based PCM channel index. A `Position` has a start and duration in seconds. The first segment establishes a pose. Each subsequent segment moves from the previous pose to its target. Activity and gain apply before filtering so earlier responses can finish. |
| Spherical coordinates | Zero is straight ahead, positive azimuth goes left and positive elevation goes up. A move from +170° to −170° takes the short arc across the rear. Distance travels separately from direction. The core adds no automatic distance attenuation. |
| Cartesian coordinates | Input axes are right, front, up. Listener axes are front, left, up. D1 objects take horizontal bearing from `atan2(−x, y)` and elevation from a BS.2127 point conversion for room coordinates. Fixed beds have separate label and bearing rules. |
| Beds and extent | Bed channels retain their own directions. The research branch distinguishes explicit bearings such as `M+090` and `M+110`. Extended sources sample the centre and angular offsets. A power-based magnitude estimate reduces high-frequency loss from cancellation. Zone exclusions restrict the available directions. |
| Size and diffusion | Spherical width and height are full angles. Cartesian extent uses an approximate transverse projection including depth. Beds and spherical objects can blend in a short all-pass decorrelator via `diffuse`. Cartesian objects skip this diffuse path. |
| Turns and cuts | A `jump` with positive `interpolation` specifies a timed transition. A jump without transition time is a hard cut. The research branch also handles multiple cuts inside a single internal hop. |

[Scene types and interpolation](src/adm.rs) · [Coordinates, filtering and mixing](src/binaural_core.rs)

## D1

**A sound arriving from the side takes a different path around the head and outer ears than one arriving from above and behind.** D1 starts with measured head-related impulse responses (HRIRs) for both ears. Their frequency-domain representation is the head-related transfer function (HRTF).

| Cue | How D1 treats it |
| --- | --- |
| Interaural time difference (ITD) | Keep separate arrival times for the two ears. Compensate only the common offset on export, leaving the peaks free to arrive at different samples. |
| Interaural level difference (ILD) | Use one scalar for the measurement bank to retain the balance created by head shadow. Calibrate the near and far ears by direction. |
| Interaural phase difference (IPD) | Separate arrival delay from residual phase and reconstruct them after interpolation. Reduce ear asymmetry smoothly near the median plane while retaining changes away from it. |
| Front/back and elevation | Retain directional peaks and notches. Estimating magnitude separately from the complex response helps keep phase cancellation between neighbouring measurements from creating misleading spectral notches. |

<details>
<summary><strong>From 794 measured directions to a filter for each ear</strong></summary>

1. **Prepare the bank.** The University of York's SADIE II Neumann KU 100 measurements are converted to `SVHRTF02`. Each direction has 256 taps per ear at 48 kHz and separate ear delays. Instances in the same process share the prepared read-only spectra and lookup tables.
2. **Establish a time reference.** Find the first point reaching 15% of each ear's absolute peak. Combine it with `Data.Delay` for phase referencing. Smooth the reference on sufficiently dense, evenly spaced azimuth rings and preserve residual phase. Integer delay lives in the history buffer and fractional delay in the filter phase. External delay is counted once.
3. **Find neighbours on the sphere.** Bracket azimuth on two neighbouring elevation rings, wrapping at ±180°. Up to four measurements contribute delay, complex spectra and magnitude. The magnitude correction is bounded where cancellation would make division unstable.
4. **Calibrate by direction.** At high frequencies D1 progressively blends magnitudes derived from the power of mirrored left/right pairs. Direction-dependent gain and phase adjustments account for the median plane, lateral angle, front/back position and elevation. These adjustments can move the result away from the raw measurement. A generic KU 100 cannot model every listener's ears.
5. **Convolve continuously.** The regular path emits 128 frames per hop. A 256-tap response needs at least 383 points for linear convolution, so D1 uses 512-point overlap-save. Packing two real ear signals into one complex FFT lets the renderer split their spectra, apply separate filters, then recombine them for a single inverse transform. Filter updates preserve input history and crossfade over a hop.

Trace a source through the research snapshot

[Bank reader](src/sofa.rs) → [Phase reference][timing] → [Direction interpolation][neighbors] → [Calibration][direction] → [Two-ear FFT][fft]

[Source and converted data hashes](NOTICE.md)

</details>

### Why LFE has its own path

Only routes marked `lfe: true` take the LFE path. One symmetric, 769-tap Kaiser-windowed low-pass at 120 Hz feeds both ears equally. Bass in an ordinary object keeps its direction. The host should map each LFE signal once.

D1 combines a −10 dB routing term with +17.3 dB of calibration, giving **+7.3 dB** nominal gain per ear before filtering. The resulting level also depends on frequency and input gain. The [LFE impulse regression][lfe-test] checks sample-identical ears, about +6.55 dB at 50 Hz, +1.42 dB at 120 Hz and a gain below −82 dB at 1 kHz. These targets are specific to this implementation. The sum can exceed ±1.0. Check peaks and leave headroom before delivery. The renderer applies no automatic loudness normalization or limiter.

## R3

**Which clock should choose the direction?** The first and last taps of one impulse can fall in different audio blocks. Updating a filter solely by output time can make the latter part of that impulse follow the source to a new position. RenderCore addresses this at three levels, from the control clock to individual input samples and event boundaries.

### Trajectory compensation · both branches

D1 can reuse a filter through small changes in direction. When it updates, it transitions smoothly between filters. For moving sources, both the hold and the transition can leave the rendered bearing trailing the authored motion.

The [R3 bearing correction][anchor] estimates local angular speed from the authored direction curve. It samples towards the centre of the next angular hold, allowing for half a filter ramp. It can read up to eight hops of upcoming **position metadata** within the current motion segment. It limits or skips the correction at cuts, near standstill and during abrupt turns. It reads no future audio. The research branch retains this method on applicable regular paths.

### Each sound finishes in its own direction · research branch

Take the sound emitted at input frame `n`. R3 evaluates D1 at two times bracketing that frame. It uses **one weight for both ears** to deposit the complete contribution of that input, with a distinct delay and response for each ear. When the object turns later, those contributions are already scheduled.

<details>
<summary><strong>Per-sample accumulation, adaptive subdivision and eligibility</strong></summary>

On the interval `[a, b)`, `x[n]` is the input after scene gain, `e` selects the ear and `k` is a tap index. Endpoint responses `h0` and `h1` include fractional delay. `d0` and `d1` are the respective integer offsets. For every ear and tap, accumulate the following.

```text
w = (n - a) / (b - a)
y[e, n + d0[e] + k] += (1 - w) * x[n] * h0[e, k]
y[e, n + d1[e] + k] +=      w  * x[n] * h1[e, k]
```

**How are the endpoints chosen?**

- Split at controls, ramp ends and activity boundaries. Keep a one-frame interval across a fractional boundary so a new instruction cannot take effect early.
- Bisect fast turns using the chord length between unit directions. A short Cartesian move close to the listener can rotate the bearing sharply and warrants extra samples.
- Even a small angle can cross a steep change in pinna response. For an interval of at least four frames left intact by the angular rule, compare both ears' taps. With matching integer offsets, use `E = √(2Σ(h1−h0)² / Σ(h0²+h1²))` and clamp `ceil(E / 0.24)` to 1–4 parts. With changing offsets, split in two. The 0.24 threshold allocates work. It gives no bound on perceptual error.
- Each eligible route preallocates three response anchors and 2,048 pending samples per ear. Each hop emits what is due and retains the remaining contributions. Keeping this history adds no requirement to buffer 2,048 frames of future input.

**Scope.** This path handles continuous directional point motion in positive-distance spherical coordinates or consistent Cartesian coordinates. Stationary and distance-only moves, beds, LFE, extent, diffuse sources, zones, hard cuts, gaps, very dense controls and possible crossings through the listener retain their respective regular paths. R3 can be enabled while only some objects use this accumulator.

[Anchor selection and accumulation][source-time] · [Motion and boundary tests][continuity]

</details>

### Half a millisecond on the right · research branch

At 48 kHz, one internal hop lasts 128 frames. An object jumps from left to right for **24 frames (0.5 ms)** and comes back. Observing just the start and end of that hop would miss the entire visit.

| Emission frame | 159 | 160 | 168 | 183 | 184 |
| --- | ---: | ---: | ---: | ---: | ---: |
| Expected side | Left | Right | Right | Right | Left |

The research branch [assigns independent filter histories][histories] at input event boundaries. The earlier tail and the new arrival coexist, and history slots can be reused once drained. This correction works with R3 on or off. A [regression test][event-test] feeds the scene in blocks of 1, 127, 128, 511 and 1,024 frames. At all five positions the peak sample difference against the appropriate stationary source is below `10⁻⁶`.

**What is specific to RenderCore?** Measured HRTFs, convolution, time-varying filtering and interpolation are established techniques. The engineering here separates bearing control, changes in the two-ear response, the lifetime of each emitted sample and the histories around hard cuts. Each can be tested independently.

## Measurements

### Did the impulse come from its authored position?

Render the same input twice. In the first pass, a moving source emits an impulse. In the second, D1 holds the source at the exact direction authored for that emission frame. Compare the stereo responses after removing common latency. A closer match gives a more negative residual and a phase error nearer zero.

Arrows show **[main R3 snapshot][main-snap] → [research R3 snapshot][preview-snap]**. Both runs enable R3 and use the same [trajectory probe][probe]. These tests use different signals from the orbit demos.

| Synthetic set | Impulses | Relative residual, dB | Weighted IPD RMS error, rad |
| --- | ---: | ---: | ---: |
| `normal` | 91 | −13.53 → −45.48 | 0.22558 → 0.00230 |
| `edges` | 26 | −13.15 → −61.72 | 0.20024 → 0.00065 |
| `holdout` | 36 | −12.24 → −44.53 | 0.10211 → 0.00224 |
| `blind` | 15 | −15.66 → −43.14 | 0.02756 → 0.00105 |

The 91 standard positions cover front, mirror, rear, side, elevation, ±180° wrap and Cartesian motion. The worst individual residual on the research branch in this set was **−34.63 dB**. A further nine stationary controls on each revision reached the probe's −300 dB reporting floor.

<details>
<summary><strong>How to read the measurements</strong></summary>

- Relative residual is `10 log₁₀(Σ|moving − fixed|² / Σ|fixed|²)` across both ears and the entire group.
- IPD uses the same 960-frame window at both ears over 200–1,500 Hz and 6–12 kHz. Each bin is weighted by the reference power in its weaker ear. The probe never shifts the ears independently.
- For the same 91 positions, median absolute ITD error from a low-frequency phase fit went from 0.366 to 0.000133 samples. Median absolute ILD error went from 0.170 to 0.00294 dB. All of these measure consistency with **this renderer's static D1 response**.
- `edges` exercises reversals and fast motion. `holdout` and `blind` are additional synthetic trajectories, now public. No human listening scores are involved. Future tuning needs a fresh, unseen evaluation set.

</details>

### A real-time budget for many objects · research branch

At 48 kHz, a 512-frame host block gives the renderer **10.67 ms** before the next block arrives. This run used Windows x64, a Xeon E5-2686 v4 and Rust 1.99.1 in release mode. Each row covers 32 warm-up blocks followed by 512 timed `process_into` calls. Times are in milliseconds.

| Moving routes | Processing | Lanes | P50 | P95 | P99 | Max | Over budget |
| ---: | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 16 | D1 | 1 | 3.00 | 3.11 | 3.17 | 3.40 | 0/512 |
| 16 | D1 + R3 | 1 | 3.47 | 3.90 | 4.13 | 5.60 | 0/512 |
| 118 | D1 | 8 | 3.14 | 3.39 | 4.26 | 5.07 | 0/512 |
| 118 | D1 + R3 | 8 | 4.13 | 4.61 | 5.13 | 6.09 | 0/512 |

`Renderer::new` runs serially. With at least 64 non-LFE routes and sufficient hardware, `Renderer::new_parallel` on the research branch can use up to eight lanes including the caller. Each source is computed independently and mixed in original route order, retaining the order of floating-point additions. Read `processing_lanes()` to see the actual count.

Each configuration matched its serial reference bit for bit across **558,336 Float32 values** including the tail. Parallel calls wait for workers to finish the current hop. Run these on a producer thread and let the device callback consume ready PCM. The benchmark excludes decoding, device I/O, playback queues and file writing. Hardware and the density of sharp turns affect the budget.

[Parallel implementation][parallel] · [Concurrent live/export test][parallel-test] · [Benchmark][bench]

## Integration

### Generate a headphone mix

Use Rust 1.98 or newer, Cargo and a native linker. These steps were checked on Windows x64. Choose a new directory for the demos and a new filename for each output.

```sh
git clone https://github.com/SONiVERSE-STUDIO/SONiVERSE-RenderCore.git
cd SONiVERSE-RenderCore
cargo test --locked --release
cargo run --locked --release -- demo orbit
```

Open `orbit/orbit-d1.wav` and `orbit/orbit-d1-r3.wav` to hear A and B on main. For your own mono signal, supply headerless, finite, little-endian Float32 PCM at 48 kHz. This example places a static D1 source 60° left and 20° up. The result is headerless interleaved stereo in the same format with the common delay trimmed and the tail retained.

```sh
cargo run --locked --release -- render mono.f32 stereo.f32 60 20
```

<details>
<summary><strong>Reproduce the research demos and compare both revisions</strong></summary>

Start from a separate working directory. Here `demo` generates A and C. The example programs live on the research branch.

```sh
git clone --branch dsp/trajectory-continuity https://github.com/SONiVERSE-STUDIO/SONiVERSE-RenderCore.git RenderCore-r3
cd RenderCore-r3
cargo test --locked --release
cargo run --locked --release -- demo orbit
cargo run --locked --release --example source_time_probe
cargo run --locked --release --example source_time_probe -- --holdout
cargo run --locked --release --example source_time_probe -- --blind
cargo run --locked --release --example motion_bench -- --parallel --verify
```

The measurements use [`ffc7929`][main-snap] and [`8549427`][preview-snap]. Check out those commits for an exact comparison. In a disposable copy of the main snapshot, put the unmodified research [`source_time_probe.rs`][probe] in `examples/` and run the three probe commands above. The timing table covers the research revision only. `--verify` runs both serial and selected configurations on the same input and compares output and tail.

</details>

### Drive a moving object from Rust

The package is `soniverse-binaural`, currently distributed as a path dependency. With the host project and this repository side by side, add the following to the host's `Cargo.toml`. For the research checkout use `../RenderCore-r3`. Pin the tested commit for deployment.

```toml
[dependencies]
soniverse-binaural = { path = "../SONiVERSE-RenderCore" }
```

This one-second scene sends four impulses from a source moving from front left to front right. Set `gain` explicitly because the default is zero. Spherical azimuth is positive left, while the `polar()` helper is positive right, hence the sign change.

```rust
use soniverse_binaural::{
    Renderer, Settings,
    adm::{AdmScene, Position, Route, polar},
};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let pose = |time, duration, az: f64| Position {
        time, duration, gain: 1.0,
        xyz: polar(-az, 10.0),
        spherical: Some([az, 10.0, 1.0]),
        ..Default::default()
    };
    let scene = AdmScene {
        sample_rate: 48_000, channels: 1, frames: 48_000,
        routes: vec![Route {
            channel: 0,
            positions: vec![pose(0.0, 0.01, 60.0), pose(0.01, 0.99, -60.0)],
            ..Default::default()
        }],
    };

    let mut r = Renderer::new(&scene, &Settings { d1_direct_rays: true })?;
    let mut mono = vec![0.0_f32; scene.frames as usize];
    for i in [6_000, 18_000, 30_000, 42_000] {
        mono[i] = 0.1;
    }
    let mut block = [0.0; 2 * 512];
    let mut stereo = Vec::new();
    for (i, input) in mono.chunks(512).enumerate() {
        let written = r.process_into(input, (i * 512) as f64 / 48_000.0, &mut block)?;
        stereo.extend_from_slice(&block[..written]);
    }
    stereo.extend(r.tail()?);
    stereo.drain(..2 * r.delay());
    assert!(stereo.iter().any(|s| s.abs() > 0.0));
    Ok(())
}
```

### Four streaming conventions

1. **Buffers.** Supply finite, interleaved 48 kHz Float32 PCM in whole frames. Reserve two output samples per input frame. The `process_into` return value counts Float32 **samples**. `delay()` counts **frames**.
2. **Clock.** The first non-empty block establishes the time origin. Subsequent calls advance by the number of input frames consumed. Block sizes can change without resetting the filters. For seeking or replay, start a new instance and pre-roll if the target depends on earlier sound.
3. **Alignment.** Common latency is 192 frames (4 ms) without LFE, combining a 128-frame hop buffer and a 64-frame reference. With aligned LFE it is 512 frames (10.67 ms). Account for it on the playback timeline. On export trim this offset once from the whole stereo stream, keeping the ears together.
4. **End of input.** The final block can be shorter than 128 frames. Append `tail()` once at EOF. A silence threshold and a 4,096-frame cap bound the [drain][drain]. The last 64 frames fade out. Repeating the call will not emit the same tail twice.

[Public API](src/lib.rs) · [Block and mirror tests](tests/stream.rs) · [Complete CLI](src/main.rs)

## Scope and licensing

This library renders pre-decoded scenes. The host handles master file parsing, codecs, resampling, devices and delivery containers. The standalone build uses the embedded D1 bank. It has no personal SOFA import, head tracking or room simulation. RenderCore is independently implemented by SONiVERSE. It uses no Dolby binaural algorithm, SDK or HRTF and has no Dolby certification or endorsement.

- SONiVERSE STUDIO's own work uses [MIT + No Claude (MITNC-1.0)](LICENSE), identified as `LicenseRef-MITNC-1.0`. Section 2 excludes Anthropic and the parties defined there. Earlier MIT releases retain their original terms.
- The University of York SADIE II data and BS.2127 coordinate mathematics derived from EBU libear retain their applicable [Apache-2.0 terms](licenses/Apache-2.0.txt). Keep the [attribution and notices](NOTICE.md) when redistributing those materials and the audio examples. The only direct Rust dependency in [Cargo.toml](Cargo.toml) is `anyhow`.

[main-ref]: https://github.com/SONiVERSE-STUDIO/SONiVERSE-RenderCore/tree/main
[preview-ref]: https://github.com/SONiVERSE-STUDIO/SONiVERSE-RenderCore/tree/dsp/trajectory-continuity
[main-snap]: https://github.com/SONiVERSE-STUDIO/SONiVERSE-RenderCore/tree/ffc79292a8099675904a958570cecfa746a955bbd8a3607af43803d753ec005c
[preview-snap]: https://github.com/SONiVERSE-STUDIO/SONiVERSE-RenderCore/tree/85494276252139cfce2d545dab5e578f428f43e60320cb8a223b977a2b6775d9
[audio-main]: https://github.com/SONiVERSE-STUDIO/SONiVERSE-RenderCore/blob/ffc79292a8099675904a958570cecfa746a955bbd8a3607af43803d753ec005c/samples/orbit-d1-r3.wav?raw=true
[audio-preview]: https://github.com/SONiVERSE-STUDIO/SONiVERSE-RenderCore/blob/85494276252139cfce2d545dab5e578f428f43e60320cb8a223b977a2b6775d9/samples/orbit-d1-r3.wav?raw=true
[source-time]: https://github.com/SONiVERSE-STUDIO/SONiVERSE-RenderCore/blob/85494276252139cfce2d545dab5e578f428f43e60320cb8a223b977a2b6775d9/src/source_time.rs
[continuity]: https://github.com/SONiVERSE-STUDIO/SONiVERSE-RenderCore/blob/85494276252139cfce2d545dab5e578f428f43e60320cb8a223b977a2b6775d9/tests/continuity.rs
[probe]: https://github.com/SONiVERSE-STUDIO/SONiVERSE-RenderCore/blob/85494276252139cfce2d545dab5e578f428f43e60320cb8a223b977a2b6775d9/examples/source_time_probe.rs
[parallel]: https://github.com/SONiVERSE-STUDIO/SONiVERSE-RenderCore/blob/85494276252139cfce2d545dab5e578f428f43e60320cb8a223b977a2b6775d9/src/parallel.rs
[parallel-test]: https://github.com/SONiVERSE-STUDIO/SONiVERSE-RenderCore/blob/85494276252139cfce2d545dab5e578f428f43e60320cb8a223b977a2b6775d9/tests/parallel.rs
[bench]: https://github.com/SONiVERSE-STUDIO/SONiVERSE-RenderCore/blob/85494276252139cfce2d545dab5e578f428f43e60320cb8a223b977a2b6775d9/examples/motion_bench.rs
[audio-base]: https://github.com/SONiVERSE-STUDIO/SONiVERSE-RenderCore/blob/ffc79292a8099675904a958570cecfa746a955bbd8a3607af43803d753ec005c/samples/orbit-d1.wav?raw=true
[anchor]: https://github.com/SONiVERSE-STUDIO/SONiVERSE-RenderCore/blob/85494276252139cfce2d545dab5e578f428f43e60320cb8a223b977a2b6775d9/src/binaural_core.rs#L1328
[histories]: https://github.com/SONiVERSE-STUDIO/SONiVERSE-RenderCore/blob/85494276252139cfce2d545dab5e578f428f43e60320cb8a223b977a2b6775d9/src/binaural_core.rs#L1218
[neighbors]: https://github.com/SONiVERSE-STUDIO/SONiVERSE-RenderCore/blob/85494276252139cfce2d545dab5e578f428f43e60320cb8a223b977a2b6775d9/src/binaural_core.rs#L277
[timing]: https://github.com/SONiVERSE-STUDIO/SONiVERSE-RenderCore/blob/85494276252139cfce2d545dab5e578f428f43e60320cb8a223b977a2b6775d9/src/binaural_core.rs#L523
[direction]: https://github.com/SONiVERSE-STUDIO/SONiVERSE-RenderCore/blob/85494276252139cfce2d545dab5e578f428f43e60320cb8a223b977a2b6775d9/src/binaural_core.rs#L755
[fft]: https://github.com/SONiVERSE-STUDIO/SONiVERSE-RenderCore/blob/85494276252139cfce2d545dab5e578f428f43e60320cb8a223b977a2b6775d9/src/binaural_core.rs#L1956
[drain]: https://github.com/SONiVERSE-STUDIO/SONiVERSE-RenderCore/blob/85494276252139cfce2d545dab5e578f428f43e60320cb8a223b977a2b6775d9/src/binaural_core.rs#L1741
[lfe-test]: https://github.com/SONiVERSE-STUDIO/SONiVERSE-RenderCore/blob/85494276252139cfce2d545dab5e578f428f43e60320cb8a223b977a2b6775d9/tests/continuity.rs#L219
[event-test]: https://github.com/SONiVERSE-STUDIO/SONiVERSE-RenderCore/blob/85494276252139cfce2d545dab5e578f428f43e60320cb8a223b977a2b6775d9/tests/continuity.rs#L78
