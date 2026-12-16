//! Address the original float pixels in rotated/mirrored canvas order.
use crate::{Settings, frame_buffer};
use image::Rgba32FImage;
use rayon::prelude::*;
use std::borrow::Cow;

// A quarter turn exchanges the row and column strides. A reflection changes
// the sign of one stride. This also folds 180° + two reflections into a no-op.
struct Axes {
    first: isize,
    dx: isize,
    dy: isize,
    width: usize,
    height: usize,
}

impl Axes {
    fn new(source: &Rgba32FImage, s: &Settings) -> Self {
        let (width, height) = s.canvas_size(source.width(), source.height());
        let (width, height) = (width as usize, height as usize);
        let row = source.width() as isize;
        let (mut dx, mut dy) = match s.quarter_turns {
            1 => (-row, 1),
            2 => (-1, -row),
            3 => (row, -1),
            _ => (1, row),
        };
        if s.flip_h {
            dx = -dx;
        }
        if s.flip_v {
            dy = -dy;
        }
        let first = (-dx).max(0) * (width as isize - 1) + (-dy).max(0) * (height as isize - 1);
        Self {
            first,
            dx,
            dy,
            width,
            height,
        }
    }

    fn index(&self, x: isize, y: isize) -> usize {
        (self.first + x * self.dx + y * self.dy) as usize
    }
}

pub(super) fn orient_pixels<'a>(
    mut source: Cow<'a, Rgba32FImage>,
    s: &Settings,
) -> Cow<'a, Rgba32FImage> {
    if !s.has_orientation() {
        return source;
    }
    let axes = Axes::new(&source, s);
    if s.quarter_turns.is_multiple_of(2) {
        match (axes.dx < 0, axes.dy < 0) {
            (false, false) => (),
            (true, true) => source.to_mut().as_mut().as_chunks_mut::<4>().0.reverse(),
            (true, false) => source
                .to_mut()
                .as_mut()
                .as_chunks_mut::<4>()
                .0
                .par_chunks_mut(axes.width)
                .for_each(|row| row.reverse()),
            (false, true) => image::imageops::flip_vertical_in_place(source.to_mut()),
        }
        return source;
    }
    // Read contiguous sensor runs and keep the destination rows in cache.
    const ROWS: usize = 32;
    let (w, h) = (axes.width as u32, axes.height as u32);
    let mut output = frame_buffer::<f32>(w, h);
    let pixels = source.as_raw().as_chunks::<4>().0;
    output
        .as_chunks_mut::<4>()
        .0
        .par_chunks_mut(axes.width * ROWS)
        .enumerate()
        .for_each(|(block, rows)| {
            let y = (block * ROWS) as isize;
            for x in 0..axes.width {
                let mut offset = axes.index(x as isize, y) as isize;
                for row in rows.chunks_exact_mut(axes.width) {
                    row[x] = pixels[offset as usize];
                    offset += axes.dy;
                }
            }
        });
    Cow::Owned(Rgba32FImage::from_raw(w, h, output).unwrap())
}

// Keep bilinear weights in canvas order: reversing fractional coordinates
// before interpolation can change the last bit on rotated or reflected photos.
pub(super) fn warp(
    source: &Rgba32FImage,
    s: &Settings,
    [left, top, width, height]: [u32; 4],
    map: impl Fn(f32, f32) -> (f32, f32) + Sync,
) -> Rgba32FImage {
    let axes = Axes::new(source, s);
    let pixels = source.as_raw().as_chunks::<4>().0;
    let mut output = frame_buffer::<f32>(width, height);
    output
        .as_chunks_mut::<4>()
        .0
        .par_chunks_mut(width as usize)
        .enumerate()
        .for_each(|(y, row)| {
            for (x, dst) in row.iter_mut().enumerate() {
                let (u, v) = map((left + x as u32) as f32, (top + y as u32) as f32);
                if !(u > -1. && v > -1. && u < axes.width as f32 && v < axes.height as f32) {
                    continue;
                }
                let ix = u.floor() as isize;
                let iy = v.floor() as isize;
                let sample = |x: isize, y: isize| {
                    if (x as usize) < axes.width && (y as usize) < axes.height {
                        pixels[axes.index(x, y)]
                    } else {
                        [0.; 4]
                    }
                };
                let (a, b) = (sample(ix, iy), sample(ix + 1, iy));
                let (c, d) = (sample(ix, iy + 1), sample(ix + 1, iy + 1));
                let (fx, fy) = (u - ix as f32, v - iy as f32);
                *dst = std::array::from_fn(|i| {
                    let upper = (1. - fx) * a[i] + fx * b[i];
                    let lower = (1. - fx) * c[i] + fx * d[i];
                    (1. - fy) * upper + fy * lower
                });
            }
        });
    Rgba32FImage::from_raw(width, height, output).unwrap()
}
