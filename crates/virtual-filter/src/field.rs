//! Pixel-centred triangle resampling and separable scatter in linear light.
use anyhow::{Result, ensure};
use rayon::prelude::*;
use rustfft::{FftPlanner, num_complex::Complex32};

#[derive(Clone)]
pub struct Field<const N: usize> {
    pub(crate) w: usize,
    pub(crate) h: usize,
    pub(crate) pixels: Vec<[f32; N]>,
}

impl<const N: usize> Field<N> {
    pub fn new(width: usize, height: usize, pixels: Vec<[f32; N]>) -> Result<Self> {
        ensure!(
            width > 0 && height > 0 && width.checked_mul(height) == Some(pixels.len()),
            "Invalid image dimensions"
        );
        Ok(Self {
            w: width,
            h: height,
            pixels,
        })
    }
    pub fn pixels(&self) -> &[[f32; N]] {
        &self.pixels
    }
    pub fn dimensions(&self) -> (usize, usize) {
        (self.w, self.h)
    }

    pub(crate) fn map<const M: usize>(
        &self,
        f: impl Fn([f32; N]) -> [f32; M] + Sync + Send,
    ) -> Field<M> {
        Field {
            w: self.w,
            h: self.h,
            pixels: self.pixels.par_iter().copied().map(f).collect(),
        }
    }
    fn transpose(self) -> Self {
        let mut out = vec![[0.; N]; self.pixels.len()];
        out.par_chunks_mut(self.h)
            .enumerate()
            .for_each(|(x, column)| {
                for (y, pixel) in column.iter_mut().enumerate() {
                    *pixel = self.pixels[y * self.w + x];
                }
            });
        Self {
            w: self.h,
            h: self.w,
            pixels: out,
        }
    }
    fn resize_x<const M: usize, Row: AsRef<[[f32; M]]>>(
        &self,
        width: usize,
        rows: impl IndexedParallelIterator<Item = Row>,
    ) -> Field<M> {
        let scale = self.w as f64 / width as f64;
        let radius = scale.max(1.);
        let taps: Vec<_> = (0..width)
            .map(|i| {
                let center = (i as f64 + 0.5) * scale - 0.5;
                let start = (center - radius).ceil().max(0.) as usize;
                let end = ((center + radius).floor() as usize + 1).min(self.w);
                let mut weights: Vec<f64> = (start..end)
                    .map(|j| (1. - (center - j as f64).abs() / radius).max(0.))
                    .collect();
                let sum: f64 = weights.iter().sum();
                for value in &mut weights {
                    *value /= sum;
                }
                (start, weights)
            })
            .collect();
        let mut out = vec![[0.; M]; width * self.h];
        out.par_chunks_mut(width).zip(rows).for_each(|(dst, row)| {
            let src = row.as_ref();
            for (pixel, (start, weights)) in dst.iter_mut().zip(&taps) {
                *pixel = std::array::from_fn(|c| {
                    weights
                        .iter()
                        .zip(&src[*start..])
                        .map(|(v, p)| v * p[c] as f64)
                        .sum::<f64>() as f32
                });
            }
        });
        Field {
            w: width,
            h: self.h,
            pixels: out,
        }
    }
    fn resize_y(self, h: usize) -> Self {
        let t = self.transpose();
        t.resize_x(h, t.pixels.par_chunks(t.w)).transpose()
    }
    pub(crate) fn resize(&self, w: usize, h: usize) -> Self {
        if self.dimensions() == (w, h) {
            return self.clone();
        }
        self.resize_x(w, self.pixels.par_chunks(self.w)).resize_y(h)
    }
    pub(crate) fn map_resize<const M: usize>(
        &self,
        w: usize,
        h: usize,
        f: impl Fn([f32; N]) -> [f32; M] + Sync + Send,
    ) -> Field<M> {
        if self.dimensions() == (w, h) {
            return self.map(f);
        }
        // Detect highlights before averaging, keeping only one mapped row per worker.
        let rows = self
            .pixels
            .par_chunks(self.w)
            .map(|row| row.iter().copied().map(&f).collect::<Vec<_>>());
        self.resize_x(w, rows).resize_y(h)
    }
    pub(crate) fn blur(&self, relative_width: f32, reflected: bool) -> Self {
        let sigma = relative_width * self.w.max(self.h) as f32;
        self.blur_axes(sigma, reflected, None)
    }
    // Truncated photographic PSFs use a sampled Gaussian. The glare field uses
    // the discrete diffusion kernel; it remains positive at subpixel widths.
    pub(crate) fn blur_axes(&self, sigma: f32, reflected: bool, radius: Option<usize>) -> Self {
        self.blur_x(sigma, reflected, radius)
            .transpose()
            .blur_x(sigma, reflected, radius)
            .transpose()
    }
    fn blur_x(&self, sigma: f32, reflected: bool, radius: Option<usize>) -> Self {
        if self.w == 1 && reflected {
            return self.clone();
        }
        let fft_len = if reflected {
            2 * self.w
        } else {
            self.w + self.w.max((5. * sigma).ceil() as usize)
        };
        let mut planner = FftPlanner::<f32>::new();
        let forward = planner.plan_fft_forward(fft_len);
        let inverse = planner.plan_fft_inverse(fft_len);
        let gains: Vec<f32> = if let Some(radius) = radius {
            let mut kernel = vec![Complex32::default(); fft_len];
            let mut sum = 0.;
            for i in -(radius as isize)..=radius as isize {
                let weight = (-(i as f64).powi(2) / (2. * (sigma as f64).powi(2))).exp();
                kernel[i.rem_euclid(fft_len as isize) as usize].re += weight as f32;
                sum += weight;
            }
            forward.process(&mut kernel);
            kernel
                .iter()
                .map(|z| z.re / (sum as f32 * fft_len as f32))
                .collect()
        } else {
            (0..fft_len)
                .map(|i| {
                    let sin = (std::f64::consts::PI * i as f64 / fft_len as f64).sin();
                    ((-2. * (sigma as f64 * sin).powi(2)).exp() / fft_len as f64) as f32
                })
                .collect()
        };
        let mut out = vec![[0.; N]; self.pixels.len()];
        let scratch_len = forward
            .get_inplace_scratch_len()
            .max(inverse.get_inplace_scratch_len());
        out.par_chunks_mut(self.w)
            .zip(self.pixels.par_chunks(self.w))
            .for_each_init(
                || {
                    (
                        vec![Complex32::default(); fft_len],
                        vec![Complex32::default(); scratch_len],
                    )
                },
                |(buf, scratch), (dst, src)| {
                    for c in 0..N {
                        for (z, p) in buf.iter_mut().zip(src) {
                            *z = Complex32::new(p[c], 0.);
                        }
                        let tail = &mut buf[self.w..];
                        if reflected {
                            for (z, p) in tail.iter_mut().zip(src.iter().rev()) {
                                *z = Complex32::new(p[c], 0.);
                            }
                        } else {
                            tail.fill(Complex32::default());
                        }
                        forward.process_with_scratch(buf, scratch);
                        for (z, gain) in buf.iter_mut().zip(&gains) {
                            *z *= *gain;
                        }
                        inverse.process_with_scratch(buf, scratch);
                        for (p, z) in dst.iter_mut().zip(buf.iter()) {
                            p[c] = z.re;
                        }
                    }
                },
            );
        Self {
            w: self.w,
            h: self.h,
            pixels: out,
        }
    }
}

// Bilinear sampling of the small scatter maps in the final full-size pass.
pub(crate) fn upsample_axis(src: usize, dst: usize) -> Vec<(usize, usize, f32)> {
    (0..dst)
        .map(|i| {
            let x = ((i as f64 + 0.5) * src as f64 / dst as f64 - 0.5).clamp(0., (src - 1) as f64);
            let left = x.floor() as usize;
            (left, (left + 1).min(src - 1), (x - left as f64) as f32)
        })
        .collect()
}

#[test]
fn mapping_rows_before_resize_matches_a_full_resolution_map() {
    let pixels = (0..17 * 9)
        .map(|i| [i as f32 / 153., (i % 3) as f32])
        .collect();
    let source = Field::new(17, 9, pixels).unwrap();
    let detect = |[r, g]: [f32; 2]| [r * r, (g - r).max(0.), r - g];
    let mapped = source.map(detect);
    for (w, h) in [(17, 9), (7, 4), (1, 5), (3, 1)] {
        let expected = mapped.resize(w, h);
        let actual = source.map_resize(w, h, detect);
        assert_eq!(actual.dimensions(), (w, h));
        for (a, b) in actual.pixels().iter().zip(expected.pixels()) {
            assert_eq!(a.map(f32::to_bits), b.map(f32::to_bits));
        }
    }
}
