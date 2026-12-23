//! Estimate Var(noise | linear signal x) = shot * x + read from one exposure.
#[derive(Debug, Default)]
pub(super) struct Noise {
    pub shot: f32,
    pub read: f32,
}

impl Noise {
    pub fn variance(&self, mean: f32) -> f32 {
        self.shot * mean.max(0.0) + self.read
    }

    pub fn estimate(pixels: &[f32], width: usize, height: usize, period: usize) -> Self {
        // Cap the number of phase probes at about 256² on either sensor.
        let mut probes = Vec::new();
        let mut shadows = Vec::new();
        let step = |dim: usize| period * dim.div_ceil(256).max(8);
        let span = 8 * period;
        for top in (0..height.saturating_sub(span - 1)).step_by(step(height)) {
            for left in (0..width.saturating_sub(span - 1)).step_by(step(width)) {
                for phase in 0..period * period {
                    let offset = phase / period * width + phase % period;
                    let mut sum = 0.0;
                    let mut energy = 0.0;
                    let mut clipped = 0;
                    let mut zero = 0;
                    for y in (0..span).step_by(2 * period) {
                        let base = (top + y) * width + left + offset;
                        for x in (base..base + span).step_by(2 * period) {
                            let (a, b) = (pixels[x], pixels[x + period]);
                            let next = x + period * width;
                            let (c, d) = (pixels[next], pixels[next + period]);
                            // Same CFA phase. This difference cancels a plane
                            // and preserves the variance of independent samples.
                            let diff = 0.5 * ((a - b) - (c - d));
                            energy += diff * diff;
                            sum += a + b + c + d;
                            clipped += u32::from(a.max(b).max(c).max(d) == 1.0);
                            zero += u32::from(a.min(b).min(c).min(d) == 0.0);
                        }
                    }
                    if clipped <= 3 {
                        let signal = (sum / 64.0).max(0.0);
                        if zero + clipped <= 3 {
                            probes.push((signal, energy / 16.0));
                        } else if signal < 0.05 && energy > 0.0 {
                            shadows.push(energy / 16.0);
                        }
                    }
                }
            }
        }
        // Some cameras already clip at black. If nearly the whole frame is
        // that dark, fit a constant variance to the remaining fluctuations.
        // Fully black blocks carry no usable information.
        if probes.len() < 16 && shadows.len() >= 16 {
            let idx = shadows.len() / 4;
            let quartile = *shadows.select_nth_unstable_by(idx, f32::total_cmp).1;
            return Self {
                shot: 0.0,
                read: (quartile / 0.744).min(0.0004),
            };
        }
        Self::fit(&mut probes)
    }

    fn fit(probes: &mut [(f32, f32)]) -> Self {
        if probes.len() < 16 {
            return Self::default();
        }
        probes.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
        // The lower quartile rejects busy patches. For 16 noise-only
        // differences its population scale is chi2_16(.25) / 16.
        let n = probes.len().div_ceil(24).max(16);
        let mut points = Vec::new();
        for bin in probes.chunks_mut(n).filter(|b| b.len() >= n / 2) {
            let signal = bin[bin.len() / 2].0;
            let (_, q, _) = bin.select_nth_unstable_by(bin.len() / 4, |a, b| a.1.total_cmp(&b.1));
            points.push((signal, q.1 / 0.744));
        }
        // Use widely separated pairs only. Fall back to constant variance
        // when a single-tone image does not constrain the slope.
        let mut slopes = Vec::new();
        let span = points.last().unwrap().0 - points[0].0;
        for (i, &(x, y)) in points.iter().enumerate() {
            for &(u, v) in &points[i + 1..] {
                if u - x > (0.3 * span).max(0.01) {
                    slopes.push((v - y) / (u - x));
                }
            }
        }
        let median = |v: &mut [f32]| *v.select_nth_unstable_by(v.len() / 2, f32::total_cmp).1;
        let shot = if slopes.is_empty() {
            0.0
        } else {
            median(&mut slopes).max(0.0)
        };
        let mut floor: Vec<_> = points.iter().map(|&(x, y)| y - shot * x).collect();
        let read = median(&mut floor).max(0.0);
        // In a textured frame even a quarter of the patches may contain
        // detail. Check the fit against the quiet tail away from clipping.
        let mut levels = Vec::new();
        let mut quiet = 0;
        for &(x, v) in probes.iter() {
            if (0.015..0.9).contains(&x) && v > 0.0 {
                levels.push(v / x);
                quiet += usize::from(v < 0.363 * (shot * x + read));
            }
        }
        // Under the fitted model only 1% of probes should be this quiet.
        // Test the full signal-dependent fit first to protect real read noise.
        if levels.len() >= 256 && quiet as f32 > 0.035 * levels.len() as f32 {
            levels.sort_unstable_by(f32::total_cmp);
            // For pure noise q01 / mean ~ 0.363 and q10 / q01 ~ 1.60
            // with 16 independent samples. A wider tail reduces confidence.
            let q01 = levels[levels.len() / 100];
            let q10 = levels[levels.len() / 10];
            let confidence = (1.60 * q01 / q10.max(1e-12)).min(1.0);
            return Self {
                shot: (q01 / 0.363 * confidence.powi(2)).min(0.01),
                read: 0.0,
            };
        }
        let mut ratios: Vec<_> = points.iter().map(|&(x, y)| y / x.max(1e-6)).collect();
        Self {
            shot: shot.min(median(&mut ratios)).min(0.02),
            read: read.min(0.0004),
        }
    }
}
