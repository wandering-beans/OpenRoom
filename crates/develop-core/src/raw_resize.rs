//! Separable Lanczos3 for small reductions of opaque linear RAW projections.
//! Match fast_image_resize's pixel centers, normalized f64 weights, order of
//! operations and f32 rounding between passes. The general resizer handles
//! other scales, alpha and unchanged axes.
use image::Rgba32FImage;
use rayon::prelude::*;

type Pixel = [f32; 4];
const TAPS: usize = 12; // radius 3 at most twice the input pixel spacing
struct Kernel {
    start: usize,
    len: usize,
    weights: [f64; TAPS],
}

fn kernels(input: usize, output: usize) -> Vec<Kernel> {
    fn sinc(x: f64) -> f64 {
        if x == 0. { return 1.; }
        let a = x * std::f64::consts::PI;
        a.sin() / a
    }
    let scale = input as f64 / output as f64;
    let radius = 3. * scale;
    let inverse = 1. / scale;
    (0..output).map(|i| {
        let center = (i as f64 + 0.5) * scale;
        let first = (center - radius).floor() as usize;
        let mut start = first;
        let end = input.min((center + radius).ceil() as usize);
        let mut weights = [0.; TAPS];
        let mut sum = 0.;
        let mut len = 0;
        for p in first..end {
            let x = (p as f64 - (center - 0.5)) * inverse;
            if !(-3.0..3.0).contains(&x) {
                if start == p { start += 1; }
                continue;
            }
            let w = sinc(x) * sinc(x / 3.);
            weights[p - start] = w;
            sum += w;
            len = p - start + 1;
        }
        for w in &mut weights[..len] { *w /= sum; }
        Kernel { start, len, weights }
    }).collect()
}

fn horizontal(input: &[Pixel], row: &mut [Pixel], columns: &[Kernel]) {
    for (dest, k) in row.iter_mut().zip(columns) {
        let mut sum = [0.; 4];
        for (pixel, &w) in input[k.start..].iter().zip(&k.weights[..k.len]) {
            for c in 0..4 { sum[c] += pixel[c] as f64 * w; }
        }
        *dest = sum.map(|v| v as f32);
    }
}

fn vertical(output: &mut [Pixel], rows: &[(f64, &[Pixel])]) {
    // Padded rows keep the inner loop fixed-width even on the right edge.
    for (x, chunk) in output.chunks_mut(4).enumerate() {
        let mut sum = [[0.; 4]; 4];
        for &(w, row) in rows {
            let block = &row[x * 4..][..4];
            for i in 0..4 {
                for c in 0..4 { sum[i][c] += block[i][c] as f64 * w; }
            }
        }
        for (p, a) in chunk.iter_mut().zip(sum) { *p = a.map(|v| v as f32); }
    }
}

pub(super) fn resize(src: &Rgba32FImage, dst: &mut Rgba32FImage) -> bool {
    let (sw, sh) = (src.width() as usize, src.height() as usize);
    let (dw, dh) = (dst.width() as usize, dst.height() as usize);
    if sw <= dw || sh <= dh || sw > 2 * dw || sh > 2 * dh { return false; }
    let columns = kernels(sw, dw);
    let lines = kernels(sh, dh);
    let stride = dw.next_multiple_of(4);
    let pixels = src.as_raw().as_chunks::<4>().0;
    let output = dst.as_flat_samples_mut().samples.as_chunks_mut::<4>().0;
    // Each band owns a ring of at most 12 horizontally filtered rows.
    const BAND: usize = 64;
    output.par_chunks_mut(dw * BAND).zip(lines.par_chunks(BAND)).for_each_init(
        || vec![[0.; 4]; stride * TAPS],
        |scratch, (band, filters)| {
            let mut next = filters[0].start;
            for (row, k) in band.chunks_exact_mut(dw).zip(filters) {
                while next < k.start + k.len {
                    let pos = next % TAPS * stride;
                    horizontal(&pixels[next * sw..][..sw], &mut scratch[pos..pos + dw], &columns);
                    next += 1;
                }
                let mut rows = [(0., &[] as &[Pixel]); TAPS];
                for (i, entry) in rows[..k.len].iter_mut().enumerate() {
                    let pos = (k.start + i) % TAPS * stride;
                    *entry = (k.weights[i], &scratch[pos..pos + stride]);
                }
                vertical(row, &rows[..k.len]);
            }
        },
    );
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_resize_preserves_lanczos_pixels_and_edges() {
        use fast_image_resize::{FilterType, ResizeAlg, ResizeOptions, Resizer};
        let options = ResizeOptions::new()
            .resize_alg(ResizeAlg::Convolution(FilterType::Lanczos3))
            .use_alpha(false);
        let mut reference = Resizer::new();
        for (sw, sh, dw, dh) in [
            (2, 2, 1, 1), (8, 12, 4, 6), (79, 103, 71, 100), (703, 389, 352, 195),
            (383, 255, 382, 254), (590, 522, 295, 261), (411, 731, 338, 591),
        ] {
            let pixels = Rgba32FImage::from_fn(sw, sh, |x, y| {
                let v = ((x * 43 + y * 97) % 1021) as f32 / 117.;
                image::Rgba([v - 1.2, 2. / (v + 0.1), x as f32 * y as f32 / 1024., 1.])
            });
            let mut actual = Rgba32FImage::new(dw, dh);
            let mut expected = Rgba32FImage::new(dw, dh);
            assert!(resize(&pixels, &mut actual));
            reference.resize(&pixels, &mut expected, &options).unwrap();
            assert!(actual == expected, "different pixels at {sw}x{sh} -> {dw}x{dh}");
        }
        let mut dst = Rgba32FImage::new(2, 3);
        for (sw, sh) in [(2, 4), (4, 3), (5, 6), (4, 7)] {
            assert!(!resize(&Rgba32FImage::new(sw, sh), &mut dst));
        }
    }
}
