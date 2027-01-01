//! For continuous D1 point motion, interpolate on the input clock. Both ears
//! receive the same weight for an emitted sample, including the last tap.
use super::{
    BANK_TAPS, HIST_LEN, PreparedHrtf, Route, RouteState, SUB_HOP, TARGET_SR, finalize_delays,
};

struct Anchor {
    dir: [f32; 3],
    offset: [usize; 2],
    ir: [[f32; BANK_TAPS]; 2],
}

impl Anchor {
    fn empty() -> Self {
        Self {
            dir: [0.; 3],
            offset: [0; 2],
            ir: [[0.; BANK_TAPS]; 2],
        }
    }

    fn set(&mut self, state: &mut RouteState, bank: &PreparedHrtf, dir: [f32; 3]) {
        if self.dir == dir {
            return;
        }
        let (l, r, residual) = bank.eval_direction_spec(
            dir,
            &mut state.tgt_l_re,
            &mut state.tgt_l_im,
            &mut state.tgt_r_re,
            &mut state.tgt_r_im,
        );
        let (il, ir) = finalize_delays(
            state,
            l,
            r,
            residual,
            dir,
            bank.direct_delay,
            Some(&mut self.ir),
        );
        self.offset = [il as usize, ir as usize];
        self.dir = dir;
    }

    // Small angular changes may cross a rapidly varying part of the measured
    // response. Use one relative error budget for both ears, independent of PCM.
    fn parts(&self, next: &Self) -> usize {
        if self.dir == next.dir {
            return 1;
        }
        if self.offset != next.offset {
            return 2;
        }
        let mut energy = 0.;
        let mut delta = 0.;
        for ear in 0..2 {
            for (&x, &y) in self.ir[ear].iter().zip(next.ir[ear].iter()) {
                energy += x * x + y * y;
                delta += (x - y) * (x - y);
            }
        }
        if delta <= 0.5 * 0.24 * 0.24 * energy {
            1
        } else {
            ((2. * delta / energy).sqrt() / 0.24).ceil().min(4.) as usize
        }
    }
}

pub(super) struct Motion {
    anchors: [Anchor; 3],
    current: usize,
    pending: [[f32; HIST_LEN]; 2],
    used: usize,
}

impl Motion {
    pub(super) fn for_route(r: &Route) -> Option<Box<Self>> {
        if r.bed
            || r.lfe
            || r.room_bearing.is_some()
            || r.zone_mask != 0
            || r.positions.len() < 2
            || r.positions.iter().any(|p| {
                p.width != 0.
                    || p.height != 0.
                    || p.depth != 0.
                    || p.diffuse != 0.
                    || p.zone_mask != 0
            })
        {
            return None;
        }
        let mut moving = false;
        for pair in r.positions.windows(2) {
            let (a, b) = (&pair[0], &pair[1]);
            let span = if b.jump {
                b.interpolation.unwrap_or(0.)
            } else {
                b.duration
            };
            // Keep discontinuities, truncated ramps and over-dense controls on R3.
            if span <= 0.
                || span > b.duration + 1e-9
                || b.time <= a.time
                || (a.time + a.duration - b.time).abs() > 1e-9
            {
                return None;
            }
            match (a.spherical, b.spherical) {
                (Some(u), Some(v)) if u[2] > 0. && v[2] > 0. => {
                    moving |=
                        u[1] != v[1] || (u[1].abs() < 90. && (u[0] - v[0]).rem_euclid(360.) != 0.);
                }
                (None, None) => {
                    let dot = a.xyz.iter().zip(b.xyz).map(|(x, y)| x * y).sum::<f64>();
                    let len = |v: [f64; 3]| v.iter().map(|x| x * x).sum::<f64>();
                    let scale = len(a.xyz) * len(b.xyz);
                    if dot <= 0. && dot * dot >= 0.9999 * scale {
                        return None;
                    }
                    moving |= dot < 0. || dot * dot < (1. - 1e-12) * scale;
                }
                _ => return None,
            }
        }
        if r.positions
            .windows(4)
            .any(|w| w[3].time - w[0].time < SUB_HOP as f64 / TARGET_SR)
        {
            return None;
        }
        moving.then(|| {
            Box::new(Self {
                anchors: [Anchor::empty(), Anchor::empty(), Anchor::empty()],
                current: 0,
                pending: [[0.; HIST_LEN]; 2],
                used: 0,
            })
        })
    }

    // The input gain has already been applied to hist. The integer delay
    // belongs to each response separately, and its fractional part is in ir.
    fn deposit(&mut self, state: &RouteState, a: usize, b: usize, next: usize) {
        let first = &self.anchors[self.current];
        let last = &self.anchors[next];
        let base = state.write_pos + HIST_LEN + 1 - SUB_HOP;
        let inv = 1. / (b - a) as f32;
        for ear in 0..2 {
            let (d0, d1) = (first.offset[ear], last.offset[ear]);
            let (h0, h1) = (&first.ir[ear], &last.ir[ear]);
            for f in a..b {
                let x = state.hist[(base + f) & (HIST_LEN - 1)];
                let w = (f - a) as f32 * inv;
                let (x0, x1) = (x * (1. - w), x * w);
                let out = &mut self.pending[ear][f + d0..][..BANK_TAPS];
                if d0 == d1 {
                    // One store, same pair of rounded additions for each tap.
                    for k in 0..BANK_TAPS {
                        out[k] = (out[k] + x0 * h0[k]) + x1 * h1[k];
                    }
                    continue;
                }
                for k in 0..BANK_TAPS {
                    out[k] += x0 * h0[k];
                }
                let out = &mut self.pending[ear][f + d1..][..BANK_TAPS];
                for k in 0..BANK_TAPS {
                    out[k] += x1 * h1[k];
                }
            }
            self.used = self.used.max(b + d0.max(d1) + BANK_TAPS - 1);
        }
        self.current = next;
    }

    pub(super) fn render(
        &mut self,
        state: &mut RouteState,
        bank: &PreparedHrtf,
        time: f64,
        start: [f32; 3],
        output: [&mut [f32; SUB_HOP]; 2],
    ) {
        self.anchors[self.current].set(state, bank, start);
        let mut a = 0;
        while a < SUB_HOP {
            let i = state.cursor;
            let p = &state.route.positions[i];
            let mut b = SUB_HOP;
            let mut bound = |next: f64| {
                // Straddle a fractional event with a one-sample interval so
                // that its end pose never affects a sample preceding the event.
                let f = (next - time) * TARGET_SR;
                let before = (f + 1e-9 * TARGET_SR).floor() as usize;
                let after = (f - 1e-9 * TARGET_SR).ceil() as usize;
                if after > a {
                    b = b.min(if before > a { before } else { after });
                }
            };
            bound(p.time);
            if let Some(next) = state.route.positions.get(i + 1) {
                bound(next.time);
            }
            if p.jump {
                bound(p.time + p.interpolation.unwrap_or(0.));
            }
            bound(p.time + p.duration);
            let target = state.eval_at(time + b as f64 / TARGET_SR).dir;
            let end_cursor = state.cursor;
            let chord2 = |u: [f32; 3], v: [f32; 3]| {
                (u[0] - v[0]).powi(2) + (u[1] - v[1]).powi(2) + (u[2] - v[2]).powi(2)
            };
            let limit = (chord2(self.anchors[self.current].dir, target) / 256.).max(0.016 * 0.016);
            let start = a;
            while a < b {
                let first = self.anchors[self.current].dir;
                let mut end = b;
                let mut dir = target;
                // Cartesian distance can collapse in the last sample of a turn.
                while end > a + 1 && chord2(first, dir) > limit {
                    end = (a + end) / 2;
                    dir = state.eval_at(time + end as f64 / TARGET_SR).dir;
                }
                let last = (self.current + 1) % 3;
                self.anchors[last].set(state, bank, dir);
                if a == start && end == b && end - a >= 4 {
                    let parts = self.anchors[self.current].parts(&self.anchors[last]);
                    for part in 1..parts {
                        let mid = start + (b - start) * part / parts;
                        let dir = state.eval_at(time + mid as f64 / TARGET_SR).dir;
                        let scratch = 3 - self.current - last;
                        self.anchors[scratch].set(state, bank, dir);
                        self.deposit(state, a, mid, scratch);
                        a = mid;
                    }
                }
                self.deposit(state, a, end, last);
                a = end;
            }
            state.cursor = end_cursor;
        }
        for (buf, out) in self.pending.iter_mut().zip(output) {
            for (y, x) in out.iter_mut().zip(buf.iter()) {
                *y += *x;
            }
            buf.copy_within(SUB_HOP..self.used, 0);
            buf[self.used - SUB_HOP..self.used].fill(0.);
        }
        self.used -= SUB_HOP;
    }
}
