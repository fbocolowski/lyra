//! Four overlapping sine windows. Only the estimated vocal is resynthesized.

use rustfft::{Fft, FftPlanner, num_complex::Complex32};
use std::sync::Arc;

#[derive(Clone, Copy, Default)]
struct Bin {
    mid: Complex32,
    magnitude: f32,
    ratio: f32,
    mid_power: f32,
    side_power: f32,
    cross: Complex32,
    history: f32,
}

#[derive(Clone)]
pub(super) struct Spectrum {
    forward: Arc<dyn Fft<f32>>,
    inverse: Arc<dyn Fft<f32>>,
    scratch: Vec<Complex32>,
    data: Vec<Complex32>,
    window: Vec<f32>,
    bins: Vec<Bin>,
    weights: Vec<(f32, f32)>,
    speed: f32,
    removed: Vec<f32>,
    dry: Vec<[i32; 2]>,
    head: usize,
    held: usize,
    ready: usize,
}

impl std::fmt::Debug for Spectrum {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Spectrum")
            .field("held", &self.held)
            .field("ready", &self.ready)
            .finish_non_exhaustive()
    }
}

fn fade(x: f32, low: f32, high: f32) -> f32 {
    let t = ((x - low) / (high - low)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

impl Spectrum {
    pub(super) fn size(rate: u32) -> usize {
        (rate.clamp(8_000, 384_000) as usize / 32).next_power_of_two()
    }

    pub(super) fn new(rate: u32) -> Self {
        let n = Self::size(rate);
        let hz = rate.max(8_000) as f32 / n as f32;
        let mut planner = FftPlanner::new();
        let forward = planner.plan_fft_forward(n);
        let inverse = planner.plan_fft_inverse(n);
        let scratch_len = forward
            .get_inplace_scratch_len()
            .max(inverse.get_inplace_scratch_len());
        let count = ((16_000.0 / hz).ceil() as usize).min(n / 2);
        let weights = (0..count)
            .map(|i| {
                let f = i as f32 * hz;
                let band = fade(f, 175., 300.) * (1. - fade(f, 12000., 16000.));
                // Protect broadband attacks more strongly around the snare fundamental.
                let onset = 0.9 + 0.6 * fade(f, 280., 600.);
                (band, onset)
            })
            .collect();
        Self {
            forward,
            inverse,
            scratch: vec![Complex32::default(); scratch_len],
            data: vec![Complex32::default(); n],
            window: (0..n)
                .map(|i| (std::f32::consts::PI * i as f32 / n as f32).sin())
                .collect(),
            bins: vec![Bin::default(); (count + 6).min(n / 2)],
            weights,
            speed: 1. - (-0.25 / (hz * 0.05)).exp(),
            removed: vec![0.; n],
            dry: vec![[0; 2]; n],
            head: 0,
            held: 0,
            ready: 0,
        }
    }

    pub(super) fn reset_analysis(&mut self) {
        self.bins.fill(Bin::default());
        self.removed.fill(0.);
        self.ready = 0;
    }

    pub(super) fn held(&self) -> usize {
        self.held
    }

    pub(super) fn needed(&self, count: usize) -> usize {
        let n = self.dry.len();
        let hop = n / 4;
        let hops = count.saturating_sub(self.ready).div_ceil(hop);
        if hops == 0 {
            return 0;
        }
        (self.ready + n + (hops - 1) * hop).saturating_sub(self.held)
    }

    pub(super) fn wanted(&self) -> usize {
        if self.ready == 0 {
            self.dry.len() - self.held
        } else {
            0
        }
    }

    pub(super) fn push(&mut self, frame: [i32; 2]) {
        let n = self.dry.len();
        debug_assert!(self.held < n);
        self.dry[(self.head + self.held) & (n - 1)] = frame;
        self.held += 1;
    }

    pub(super) fn pop(&mut self, ended: bool, active: bool) -> Option<([i32; 2], f32)> {
        if self.held == 0 {
            return None;
        }
        if active && self.ready == 0 {
            if !ended && self.held < self.dry.len() {
                return None;
            }
            self.analyze();
            self.ready = (self.dry.len() / 4).min(self.held);
        }
        let i = self.head;
        self.head = (i + 1) & (self.dry.len() - 1);
        self.held -= 1;
        self.ready = self.ready.saturating_sub(1);
        Some((self.dry[i], std::mem::take(&mut self.removed[i])))
    }

    fn analyze(&mut self) {
        let n = self.data.len();
        for (i, (x, &w)) in self
            .data
            .iter_mut()
            .zip(&self.window)
            .take(self.held)
            .enumerate()
        {
            let [l, r] = self.dry[(self.head + i) & (n - 1)].map(|s| s as f32);
            *x = Complex32::new(l + r, l - r) * (w * (0.5 / super::FULL_SCALE as f32));
        }
        self.data[self.held..].fill(Complex32::default());
        self.forward
            .process_with_scratch(&mut self.data, &mut self.scratch);

        // Unpack FFT(mid + i*side) using conjugate symmetry.
        for (i, b) in self.bins.iter_mut().enumerate() {
            let x = self.data[i];
            let y = self.data[(n - i) & (n - 1)].conj();
            let m = (x + y) * 0.5;
            let s = Complex32::new(x.im - y.im, y.re - x.re) * 0.5;
            let mm = m.norm_sqr();
            let ss = s.norm_sqr();
            b.mid = m;
            b.magnitude = mm.sqrt();
            b.ratio = ss / (mm + 1e-15);
            b.mid_power += (mm - b.mid_power) * self.speed;
            b.side_power += (ss - b.side_power) * self.speed;
            b.cross += (m * s.conj() - b.cross) * self.speed;
            if b.mid_power + b.side_power < 1e-20 {
                b.mid_power = 0.;
                b.side_power = 0.;
                b.cross = Complex32::default();
            }
        }

        self.data.fill(Complex32::default());
        for (i, &(band, onset)) in self.weights.iter().enumerate() {
            if band == 0. {
                continue;
            }
            let b = self.bins[i];
            let left = self.bins[i - 1];
            let right = self.bins[(i + 1).min(self.bins.len() - 1)];
            let mm = left.mid_power + b.mid_power + right.mid_power;
            let ss = left.side_power + b.side_power + right.side_power;
            let cross = left.cross + b.cross + right.cross;
            let coherence = cross.norm_sqr() / (mm * ss + 1e-30);
            let ratio = ss / (mm + 1e-20);
            // Require both instantaneous and sustained evidence of panning.
            let wide = fade(ratio, 1.25, 2.5) * fade(b.ratio, 1.25, 2.5);
            let panned =
                fade(coherence, 0.85, 1.) * fade(ratio, 0.07, 0.14) * fade(b.ratio, 0.07, 0.14);

            // A sudden broadband rise is more likely a drum than a harmonic.
            let neighborhood = &self.bins[i.saturating_sub(6)..(i + 7).min(self.bins.len())];
            let local =
                neighborhood.iter().map(|b| b.magnitude).sum::<f32>() / neighborhood.len() as f32;
            let transient = fade(local / (b.history + 1e-10), onset, 2. * onset)
                * fade(local / (b.magnitude + 1e-10), 0.3, 0.7);
            self.bins[i].history = (b.history + 0.18 * (b.magnitude - b.history)).max(1e-20);
            self.data[i] = b.mid * (band * (1. - wide.max(panned)) * (1. - transient));
        }
        // Positive frequencies alone halve the real part, cancelling the window sum of two.
        self.inverse
            .process_with_scratch(&mut self.data, &mut self.scratch);
        let scale = 1. / n as f32;
        for (i, (x, &w)) in self.data.iter().zip(&self.window).enumerate() {
            self.removed[(self.head + i) & (n - 1)] += x.re * (w * scale);
        }
    }
}
