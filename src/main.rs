use anyhow::{Context, Result, ensure};
use soniverse_binaural::{
    Renderer, Settings,
    adm::{AdmScene, Position, Route, polar},
};
use std::{env, fs, io::Write, path::Path};

const RATE: usize = 48000;

fn position(time: f64, duration: f64, az: f64, el: f64, jump: bool) -> Position {
    Position {
        time,
        duration,
        xyz: polar(-az, el),
        spherical: Some([az, el, 1.0]),
        gain: 1.,
        jump,
        ..Default::default()
    }
}

fn render(input: &[f32], positions: Vec<Position>, direct: bool) -> Result<Vec<f32>> {
    let scene = AdmScene {
        channels: 1,
        routes: vec![Route {
            positions,
            ..Default::default()
        }],
        sample_rate: RATE as u32,
        frames: input.len() as u64,
    };
    let mut renderer = Renderer::new(
        &scene,
        &Settings {
            d1_direct_rays: direct,
        },
    )?;
    let mut output = vec![0.; input.len() * 2];
    for (i, block) in input.chunks(512).enumerate() {
        renderer.process_into(
            block,
            (i * 512) as f64 / RATE as f64,
            &mut output[i * 1024..],
        )?;
    }
    output.extend(renderer.tail()?);
    output.drain(..renderer.delay() * 2);
    ensure!(output.iter().all(|x| x.is_finite()), "non-finite output");
    Ok(output)
}

fn wav(path: &Path, pcm: &[f32]) -> Result<()> {
    let size = (pcm.len() * 2) as u32;
    let mut file = fs::File::create_new(path)?;
    file.write_all(b"RIFF")?;
    file.write_all(&(36 + size).to_le_bytes())?;
    file.write_all(b"WAVEfmt ")?;
    for field in [16u32, 0x00020001, 48000, 192000, 0x00100004] {
        file.write_all(&field.to_le_bytes())?;
    }
    file.write_all(b"data")?;
    file.write_all(&size.to_le_bytes())?;
    let bytes: Vec<u8> = pcm
        .iter()
        .flat_map(|s| ((s * 32767.).round() as i16).to_le_bytes())
        .collect();
    file.write_all(&bytes)?;
    Ok(())
}

fn demo(dir: &Path) -> Result<()> {
    // A deterministic train of short noise and chirp bursts, no recordings.
    let mut seed = 42u32;
    let input: Vec<f32> = (0..RATE * 8)
        .map(|i| {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            let noise = (seed >> 8) as f32 / 8388608. - 1.;
            let t = (i % (RATE / 2)) as f32 / RATE as f32;
            let envelope = (t * 150.).min(1.) * (-9. * t).exp() * (1. - t * 2.);
            envelope * (noise + (std::f32::consts::TAU * (380. * t + 450. * t * t)).sin()) * 0.15
        })
        .collect();
    let moving = [90., 0., -90., -180., -270.]
        .into_iter()
        .enumerate()
        .map(|(i, az)| {
            if i == 0 {
                position(0., 0.01, az, 0., true)
            } else {
                position(0.01 + (i - 1) as f64 * 2., 2., az, 0., false)
            }
        })
        .collect::<Vec<_>>();
    let mut tracks = [
        ("orbit-d1", render(&input, moving.clone(), false)?),
        ("orbit-d1-r3", render(&input, moving, true)?),
    ];
    let len = tracks.iter().map(|(_, s)| s.len()).max().unwrap();
    fs::create_dir(dir)?;
    for (name, s) in &mut tracks {
        s.resize(len, 0.);
        let rms = (s.iter().map(|x| (*x as f64).powi(2)).sum::<f64>() / len as f64).sqrt();
        let gain = (0.04 / rms) as f32;
        for x in s.iter_mut() {
            *x *= gain;
        }
        ensure!(s.iter().all(|x| x.abs() < 1.), "insufficient headroom");
        println!("{name}: linked gain {gain:.8}");
        wav(&dir.join(format!("{name}.wav")), s)?;
    }
    Ok(())
}

fn main() -> Result<()> {
    let args: Vec<_> = env::args().skip(1).collect();
    match args.as_slice() {
        [cmd, dir] if cmd == "demo" => demo(Path::new(dir)),
        [cmd, src, dst, az, el] if cmd == "render" => {
            let (a, e) = (az.parse::<f64>()?, el.parse::<f64>()?);
            ensure!(
                (-180.0..=180.0).contains(&a) && (-90.0..=90.0).contains(&e),
                "direction out of range"
            );
            let bytes = fs::read(src).context("read mono float32 little-endian PCM")?;
            ensure!(
                !bytes.is_empty() && bytes.len() % 4 == 0,
                "invalid PCM length"
            );
            let input: Vec<_> = bytes
                .chunks_exact(4)
                .map(|b| f32::from_le_bytes(b.try_into().unwrap()))
                .collect();
            ensure!(input.iter().all(|x| x.is_finite()), "non-finite input");
            let out = render(
                &input,
                vec![position(0., input.len() as f64 / RATE as f64, a, e, true)],
                false,
            )?;
            let mut f = std::io::BufWriter::new(fs::File::create_new(dst)?);
            for x in out {
                f.write_all(&x.to_le_bytes())?;
            }
            f.flush()?;
            Ok(())
        }
        _ => anyhow::bail!("demo NEW_DIR | render MONO.f32 STEREO.f32 AZ_DEG EL_DEG"),
    }
}
