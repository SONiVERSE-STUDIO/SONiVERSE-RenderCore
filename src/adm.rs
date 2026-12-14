//! Scene types and cursor interpolation adapted from SONiVERSE. See NOTICE.md for point mapping.
pub const ZONE_NO_TOP: u8 = 1;
pub const ZONE_NO_BACK: u8 = 2;
pub const ZONE_NO_SIDES: u8 = 4;

#[derive(Clone, Debug, Default)]
pub struct Position {
    pub time: f64,
    pub duration: f64,
    pub xyz: [f64; 3],
    pub gain: f64,
    pub width: f64,
    pub height: f64,
    pub depth: f64,
    pub diffuse: f64,
    pub jump: bool,
    pub interpolation: Option<f64>,
    pub spherical: Option<[f64; 3]>,
    pub zone_mask: u8,
}
#[derive(Clone, Debug, Default)]
pub struct Route {
    pub channel: usize,
    pub bed: bool,
    pub lfe: bool,
    pub label: String,
    /// Original horizontal bearing of a fixed RoomCentric Cartesian bed.
    pub room_bearing: Option<f64>,
    pub zone_mask: u8,
    pub positions: Vec<Position>,
}
impl Route {
    // Adjacent decimal timestamps and sample clocks can differ by a few ULPs.
    // Only comparisons use this tolerance, never the interpolation time.
    const BOUNDARY_EPS: f64 = 1e-9;

    #[inline]
    fn index_with_cursor(&self, time: f64, cursor: &mut usize) -> usize {
        let pos = &self.positions;
        if pos.len() <= 1 {
            return 0;
        }
        let mut i = *cursor;
        if i >= pos.len() {
            i = pos
                .partition_point(|p| p.time <= time + Self::BOUNDARY_EPS)
                .saturating_sub(1);
        } else if pos[i].time > time + Self::BOUNDARY_EPS {
            if i == 0 {
                return 0;
            }
            i = pos
                .partition_point(|p| p.time <= time + Self::BOUNDARY_EPS)
                .saturating_sub(1);
        } else {
            while i + 1 < pos.len() && pos[i + 1].time <= time + Self::BOUNDARY_EPS {
                i += 1;
            }
        }
        *cursor = i;
        i
    }
    #[inline]
    pub fn shape_at_cursor(&self, time: f64, cursor: &mut usize) -> ([f64; 3], f64) {
        let p = &self.positions[self.index_with_cursor(time, cursor)];
        ([p.width, p.height, p.depth], p.diffuse)
    }
    #[inline]
    pub fn gain_at_cursor(&self, time: f64, cursor: &mut usize) -> f64 {
        let Some(first) = self.positions.first() else {
            return 0.;
        };
        let index = self.index_with_cursor(time, cursor);
        let p = &self.positions[index];
        if time + Self::BOUNDARY_EPS < first.time
            || time + Self::BOUNDARY_EPS >= p.time + p.duration
        {
            return 0.;
        }
        if index > 0 {
            let previous = &self.positions[index - 1];
            let span = if p.jump {
                p.interpolation.unwrap_or(0.)
            } else {
                p.duration
            };
            if span > 0. {
                let ratio = ((time - p.time) / span).clamp(0.0, 1.0);
                return previous.gain + (p.gain - previous.gain) * ratio;
            }
        }
        p.gain
    }
    #[inline]
    pub fn at_cursor(&self, time: f64, cursor: &mut usize) -> ([f64; 3], f64) {
        let Some(first) = self.positions.first() else {
            return ([0., 1., 0.], 0.);
        };
        let index = self.index_with_cursor(time, cursor);
        let p = &self.positions[index];
        if time + Self::BOUNDARY_EPS < first.time
            || time + Self::BOUNDARY_EPS >= p.time + p.duration
        {
            return (p.xyz, 0.);
        }
        if index > 0 {
            let previous = &self.positions[index - 1];
            let span = if p.jump {
                p.interpolation.unwrap_or(0.)
            } else {
                p.duration
            };
            if span > 0. {
                let ratio = ((time - p.time) / span).clamp(0.0, 1.0);
                if let (Some(a), Some(b)) = (previous.spherical, p.spherical) {
                    let delta = (b[0] - a[0] + 180.).rem_euclid(360.) - 180.;
                    let az = a[0] + delta * ratio;
                    let el = a[1] + (b[1] - a[1]) * ratio;
                    let distance = a[2] + (b[2] - a[2]) * ratio;
                    return (
                        polar(-az, el).map(|v| v * distance),
                        previous.gain + (p.gain - previous.gain) * ratio,
                    );
                }
                return (
                    std::array::from_fn(|i| previous.xyz[i] + (p.xyz[i] - previous.xyz[i]) * ratio),
                    previous.gain + (p.gain - previous.gain) * ratio,
                );
            }
        }
        (p.xyz, p.gain)
    }
}

#[derive(Clone, Debug)]
pub struct AdmScene {
    pub sample_rate: u32,
    pub channels: usize,
    pub frames: u64,
    pub routes: Vec<Route>,
}
pub fn polar(az: f64, el: f64) -> [f64; 3] {
    let (a, e) = (az.to_radians(), el.to_radians());
    [a.sin() * e.cos(), a.cos() * e.cos(), e.sin()]
}

/// BS.2127 room Cartesian coordinates are a cuboid, not physical unit Cartesian.
/// Equivalent point mapping to EBU libear conversion (Apache-2.0); derived Rust implementation.
pub fn room_to_polar([x, y, z]: [f64; 3]) -> [f64; 3] {
    let side = x.abs();
    if side < 1e-10 && y.abs() < 1e-10 {
        return [0., if z == 0. { 0. } else { z.signum() * 90. }, z.abs()];
    }
    let (left, right, p, radius) = if y >= side {
        (0., -30., side / y, y)
    } else if -y >= side {
        (-110., -250., (-y - side) / (-2. * y), -y)
    } else {
        (-30., -110., (side - y) / (2. * side), side)
    };
    let mid: f64 = (left + right) / 2.;
    let (gl, gr) = (
        (p * std::f64::consts::FRAC_PI_2).cos(),
        (p * std::f64::consts::FRAC_PI_2).sin(),
    );
    let az = mid
        + (2. * (gr / (gl + gr) - 0.5) * ((right - mid).to_radians()).tan())
            .atan()
            .to_degrees();
    let tilt = (z / radius).atan().to_degrees();
    let elevation = if tilt.abs() <= 45. {
        tilt * (30. / 45.)
    } else {
        tilt.signum() * (30. + (tilt.abs() - 45.) * (60. / 45.))
    };
    [
        if x < 0. { -az } else { az },
        elevation,
        radius.max(z.abs()),
    ]
}
