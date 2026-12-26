use super::{Mosaic, Rgba32FImage};
use crate::color::gpu;

#[repr(C)]
#[derive(Clone, Copy)]
struct Site {
    channel: u32,
    black: f32,
    scale: f32,
}

#[repr(C)]
struct Parameters {
    source: [u32; 4],
    active: [u32; 4],
    width: u32,
    height: u32,
    stride: u32,
    period: u32,
    orientation: u32,
    first_sample: u32,
    padding: [u32; 2],
    sites: [[Site; 6]; 6],
    neutral: [f32; 4],
}

#[repr(C)]
#[derive(Default, Copy, Clone)]
struct Taps {
    offsets: [i32; 4],
    weights: [f32; 4],
}

#[repr(C)]
struct Interpolation {
    image: Parameters,
    taps: [[[Taps; 3]; 6]; 6],
    axes: [[i16; 6]; 6],
    padding: [i16; 4],
}

// Fits Metal's 4 KiB inline constant limit.
const _: () = assert!(
    std::mem::size_of::<Parameters>() == 512 && std::mem::size_of::<Interpolation>() == 4048
);

// 16 KiB, also aligned on systems with 4 KiB pages.
const PAGE_SAMPLES: usize = 8192;

pub(super) fn align(mut samples: rawler::RawImageData) -> rawler::RawImageData {
    if let rawler::RawImageData::Integer(data) = &mut samples
        && !gpu::disabled()
    {
        // A partial final page can be copied by the bridge if padding would exhaust memory.
        let _ = data.try_reserve_exact(data.len().next_multiple_of(PAGE_SAMPLES) - data.len());
    }
    samples
}

pub(super) fn project(
    grid: &Mosaic,
    data: &Vec<u16>,
    rect: [usize; 4],
    output: &mut Rgba32FImage,
) -> bool {
    if gpu::disabled() {
        return false;
    }
    let _stage = crate::timing::start("gpu-sensor");
    let (width, height) = output.dimensions();
    let full = width as usize == rect[2];
    let (swap, x, y) =
        rawler::decoders::Orientation::from_u16(grid.orientation.to_exif().into()).to_flips();
    let [_, first_row, _, last_row] = grid.active;
    // Only expose the rows the shader reads. Reduction is confined to the
    // crop. Interpolation also reads a four-row halo on the last 16-row group
    // and may wrap into a complete CFA period at the top or bottom edge.
    let (top, end) = if full {
        (
            rect[1]
                .saturating_sub(4)
                .clamp(first_row, last_row - grid.period),
            (rect[1] + rect[3].next_multiple_of(16) + 4).clamp(first_row + grid.period, last_row),
        )
    } else {
        (rect[1], rect[1] + rect[3])
    };
    let first = top * grid.stride / PAGE_SAMPLES * PAGE_SAMPLES;
    let rows = first..end * grid.stride;
    let image = Parameters {
        source: rect.map(|v| v as u32),
        active: grid.active.map(|v| v as u32),
        width,
        height,
        stride: grid.stride as u32,
        period: grid.period as u32,
        orientation: u32::from(swap) | (u32::from(x) << 1) | (u32::from(y) << 2),
        first_sample: first as u32,
        padding: [0; 2],
        neutral: [grid.neutral[0], grid.neutral[1], grid.neutral[2], 1.],
        sites: grid.balanced_sites().map(|row| {
            row.map(|s| Site {
                channel: s.channel as u32,
                black: s.black,
                scale: s.scale,
            })
        }),
    };
    // SAFETY: the validated rectangle is within the sensor. These repr(C)
    // constants match the selected kernel and remain alive until it finishes.
    if !full {
        return unsafe { gpu::project(gpu::Projection::Reduce, data, rows, output, &image) };
    }
    let kernels = grid.kernels(24);
    let axes = kernels
        .each_ref()
        .map(|row| row.each_ref().map(|k| k.axis as i16));
    let taps = kernels.map(|row| {
        row.map(|k| {
            k.taps.map(|t| Taps {
                offsets: t.items.map(|(offset, _)| offset as i32),
                weights: t.items.map(|(_, weight)| weight),
            })
        })
    });
    unsafe {
        gpu::project(
            gpu::Projection::Demosaic,
            data,
            rows,
            output,
            &Interpolation {
                image,
                taps,
                axes,
                padding: [0; 4],
            },
        )
    }
}

#[test]
#[ignore = "requires a Metal device"]
fn metal_projection_matches_cpu_for_bayer_and_xtrans() {
    use rawler::RawImageData;
    for (period, pattern) in [(2, "0112"), (6, "110112112110201021112110110112021201")] {
        let data = (0..800 * 600)
            .map(|v| ((v * 137 + 35) % 4096) as u16)
            .collect();
        let mut grid = Mosaic {
            samples: RawImageData::Integer(data),
            stride: 800,
            area: [0, 0, 800, 600],
            active: [0, 0, 800, 600],
            neutral: [0.51, 1., 0.63],
            period,
            orientation: image::metadata::Orientation::NoTransforms,
            sites: std::array::from_fn(|y| {
                std::array::from_fn(|x| super::Site {
                    channel: usize::from(
                        pattern.as_bytes()[(y % period) * period + x % period] - b'0',
                    ),
                    black: 128. + (x % 2) as f32,
                    scale: 1. / 3966.,
                })
            }),
        };
        for (width, height) in [
            (303, 207),
            (1, 1),
            (2, 3),
            (129, 65),
            (117, 87),
            (64, 48),
            (24, 18),
            (791, 597),
            (13, 9),
            (800, 600),
            (19, 7),
            (27, 35),
        ] {
            let RawImageData::Integer(data) = &grid.samples else {
                unreachable!()
            };
            let rect = match width {
                800 => [0, 0, 800, 600],
                64 => [531, 389, 257, 193],
                13 => [787, 591, 13, 9],
                19 | 27 => {
                    grid.active = [13, 27, 788, 585];
                    if width == 19 {
                        [769, 578, 19, 7]
                    } else {
                        [13, 27, 27, 35]
                    }
                }
                _ => [3, 1, 791, 597],
            };
            let mut cpu = Rgba32FImage::new(width, height);
            grid.fill(data, rect, &mut cpu);
            let mut max = 0f32;
            for exif in 1..=8 {
                grid.orientation = image::metadata::Orientation::from_exif(exif).unwrap();
                let mut metal = Rgba32FImage::new(width, height);
                assert!(project(&grid, data, rect, &mut metal));
                let expected = grid.orient(cpu.clone());
                for (a, b) in expected.as_raw().iter().zip(metal.as_raw()) {
                    assert!(a.is_finite() && b.is_finite());
                    max = max.max((a - b).abs());
                }
            }
            eprintln!("CFA {period} {width}x{height} max error {max}");
            assert!(max < 0.00002);
        }
    }
}
