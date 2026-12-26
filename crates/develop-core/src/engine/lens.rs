//! Lensfun calibration in oriented, full-canvas coordinates.
use crate::Settings;
use image::Rgba32FImage;
use openroom_media::develop_input::SensorInput;
use rayon::prelude::*;
use serde::Deserialize;
use std::{collections::HashMap, io::Read, sync::LazyLock};

#[derive(Deserialize)]
struct Database {
    cameras: HashMap<String, (Vec<String>, f32)>,
    aliases: HashMap<String, String>,
    lenses: Vec<Lens>,
}
#[derive(Deserialize)]
struct Lens {
    name: String,
    model: String,
    mounts: Vec<String>,
    crop: f32,
    aspect: f32,
    projection: Projection,
    distortion: Vec<(f32, [f32; 5])>,
    tca: Vec<(f32, [f32; 6])>,
    vignette: Vec<[f32; 6]>,
}

static DATABASE: LazyLock<Database> = LazyLock::new(|| {
    let data = include_bytes!(concat!(env!("OUT_DIR"), "/lenses.z"));
    let mut json = Vec::new();
    flate2::read::ZlibDecoder::new(&data[..])
        .read_to_end(&mut json)
        .expect("bundled lens data");
    serde_json::from_slice(&json).expect("validated Lensfun database")
});

pub(super) struct Profile {
    pub name: &'static str,
    pub flags: u32,
    optics: Optics,
    saved_only: bool,
}

impl Profile {
    pub fn visible(&self, settings: &Settings) -> bool {
        !self.saved_only || settings.lens_model.as_deref() == Some(self.name)
    }
}

fn key(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_ascii_whitespace())
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

fn at_focal<const N: usize>(table: &[(f32, [f32; N])], f: f32, default: [f32; N]) -> [f32; N] {
    let i = table.partition_point(|(focal, _)| *focal < f);
    match (table.get(i.wrapping_sub(1)), table.get(i)) {
        (Some((a, left)), Some((b, right))) => {
            let t = (f - a) / (b - a);
            std::array::from_fn(|i| left[i] + (right[i] - left[i]) * t)
        }
        (Some(row), _) | (_, Some(row)) => row.1,
        _ => default,
    }
}

fn vignette(table: &[[f32; 6]], focal: f32, aperture: f32) -> [f32; 3] {
    // Calibrations vary most at the wide, open and close-focus ends.
    let mut sum = [0.; 3];
    let mut norm = 0.;
    for &[f, a, d, k1, k2, k3] in table {
        let distance =
            ((f - focal) / focal).powi(2) + (4. / a - 4. / aperture).powi(2) + (0.1 / d).powi(2);
        let weight = 1. / distance.max(1e-8).powf(1.75);
        for (total, k) in sum.iter_mut().zip([k1, k2, k3]) {
            *total += k * weight;
        }
        norm += weight;
    }
    if norm > 0. {
        sum.map(|v| v / norm)
    } else {
        [0.; 3]
    }
}

pub(super) fn candidates(input: &SensorInput) -> Vec<Profile> {
    let Some(exif) = &input.exif else {
        return vec![];
    };
    let Some(focal) = exif
        .focal_length
        .map(|r| r.as_f32())
        .filter(|v| v.is_finite() && *v > 0.)
    else {
        return vec![];
    };
    let make = key(&input.raw.clean_make);
    let model = key(&input.raw.clean_model);
    let camera = format!("{make}{}", model.strip_prefix(&make).unwrap_or(&model));
    let db = &*DATABASE;
    let make_id = key(&input.raw.make);
    let model_id = key(&input.raw.model);
    let id = format!(
        "{make_id}{}",
        model_id.strip_prefix(&make_id).unwrap_or(&model_id)
    );
    let Some((mounts, crop)) = db.cameras.get(&id).or_else(|| db.cameras.get(&camera)) else {
        return vec![];
    };
    let label = exif
        .lens_model
        .as_deref()
        .unwrap_or_default()
        .to_ascii_lowercase();
    let reported = key(&label);
    let alias = db.aliases.get(&format!("{make}:{reported}"));
    let normalized = reported.replace("f/", "f");
    let aperture = exif
        .fnumber
        .map(|v| v.as_f32())
        .filter(|v| v.is_finite() && *v > 0.);
    let automatic = mounts[0].starts_with(char::is_lowercase);
    let mut available = Vec::new();
    for lens in &db.lenses {
        if !lens.mounts.iter().any(|m| mounts.contains(m)) || lens.crop > *crop * 1.1 {
            continue;
        }
        let model = key(&lens.model);
        // Lensfun's display name is "maker model". Some models repeat the
        // lens maker, which can differ from the camera manufacturer.
        let maker = key(lens.name.strip_suffix(&lens.model).unwrap_or_default());
        let model_short = model.strip_prefix(&maker).unwrap_or(&model);
        let matched = alias == Some(&lens.name)
            || (!reported.is_empty()
                && [model.as_str(), model_short, &key(&lens.name)]
                    .iter()
                    .any(|name| name.replace("f/", "f") == normalized));
        let saved_only = !matched
            && !automatic
            && (alias.is_some() || !similar(&label, &lens.name.to_ascii_lowercase()));
        // Older recipes may explicitly select a converter or another variant
        // in the same focal range. Never infer that choice from EXIF alone.
        let reported_model = reported.strip_prefix(&maker).unwrap_or(&reported);
        let same_range = model_short
            .split_once("mm")
            .zip(reported_model.split_once("mm"))
            .is_some_and(|((a, _), (b, _))| a == b);
        if saved_only && !same_range {
            continue;
        }
        if lens.name.len() < 256 {
            available.push((lens, matched, saved_only));
        }
    }
    // An extender is a manual alternative for a known base lens. Its
    // generation number must never make it the sole automatic match.
    let hide_extenders =
        !label.contains("extender") && !available.iter().any(|(_, matched, _)| *matched);
    let mut profiles = Vec::new();
    let mut exact = Vec::new();
    for &(lens, matched, saved_only) in &available {
        if profiles.iter().any(|p: &Profile| p.name == lens.name) {
            continue;
        }
        // The same lens can have a separate calibration for each sensor size.
        // Choose the closest measured crop for each correction independently.
        let closest = |has: fn(&Lens) -> bool| {
            available
                .iter()
                .map(|&(l, _, _)| l)
                .filter(|l| l.name == lens.name && has(l))
                .min_by(|a, b| (a.crop - crop).abs().total_cmp(&(b.crop - crop).abs()))
                .unwrap_or(lens)
        };
        let light = closest(|l| !l.vignette.is_empty());
        let chromatic = closest(|l| !l.tca.is_empty());
        let lens = closest(|l| !l.distortion.is_empty());
        let v = aperture.map_or([0.; 3], |a| vignette(&light.vignette, focal, a));
        let flags = u32::from(!lens.distortion.is_empty())
            | (u32::from(!chromatic.tca.is_empty()) << 1)
            | (u32::from(v != [0.; 3]) << 2);
        if flags == 0 {
            continue;
        }
        let defaults = Optics::default();
        let unit = |l: &Lens| l.crop / crop * l.aspect.hypot(1.);
        let mut tca = at_focal(&chromatic.tca, focal, defaults.tca);
        // Express both polynomials in the distortion profile's radius units.
        let ratio = unit(chromatic) / unit(lens);
        for channel in tca.as_chunks_mut::<3>().0 {
            channel[1] *= ratio;
            channel[2] *= ratio * ratio;
        }
        if matched {
            exact.push(profiles.len());
        }
        profiles.push(Profile {
            name: &lens.name,
            flags,
            saved_only: saved_only || (hide_extenders && lens.name.contains("extender")),
            optics: Optics {
                unit: unit(lens),
                vignette_radius: light.crop / crop,
                projection: lens.projection,
                // Radius of the sensor diagonal in units of focal length.
                field: 0.5 * 36f32.hypot(24.) / (*crop * focal),
                distortion: at_focal(&lens.distortion, focal, defaults.distortion),
                tca,
                vignette: v,
                ..defaults
            },
        });
    }
    if profiles.iter().filter(|p| !p.saved_only).nth(1).is_some()
        && let [i] = exact[..]
    {
        profiles[i].flags |= 8;
    }
    profiles
}

fn similar(reported: &str, model: &str) -> bool {
    // Lensfun labels can add a generation, converter or product code. Keep
    // focal lengths and apertures in order, but allow reordered VR/ED labels.
    fn numbers(name: &str) -> impl Iterator<Item = &str> {
        name.split(|c: char| !(c.is_ascii_digit() || c == '.'))
            .filter(|s| s.starts_with(|c: char| c.is_ascii_digit()))
    }
    fn words(name: &str) -> impl Iterator<Item = &str> {
        name.split(|c: char| !c.is_ascii_alphabetic())
            .filter(|s| !s.is_empty())
            .map(|s| match s {
                "mkii" => "ii",
                "mkiii" => "iii",
                _ => s,
            })
    }
    let mut actual = numbers(model);
    numbers(reported).nth(1).is_some()
        && numbers(reported).all(|n| actual.next() == Some(n))
        && words(reported).all(|word| words(model).any(|w| w == word))
}

#[test]
fn a_focal_length_and_aperture_do_not_identify_the_lens_family() {
    assert!(!similar("xf35mmf1.4r", "ttartisanaps-c35mmf1.4"));
    assert!(!similar(
        "smcpentax-da70mmf2.4limited",
        "hdpentax-da70mmf/2.4limited"
    ));
    assert!(similar("ef24-105mm f/4l is", "ef 24-105mm f/4l is ii usm"));
    assert!(similar(
        "vr 70-200mm f/2.8g",
        "af-s nikkor 70-200mm f/2.8g ed vr ii 162"
    ));
    assert!(similar("ef 50mm f/1.8 ii", "ef 50mm f/1.8 mkii"));
    assert!(!similar("fe 35mm f1.4 gm", "fe 35mm f/1.4 za"));
    assert!(!similar("e 50mm f1.8 oss", "fe 50mm f1.8 oss"));
    assert!(!similar("fe 24-70mm f2.8 gm ii", "fe 24-70mm f2.8 gm iii"));
}

#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Projection {
    Rectilinear,
    Fisheye,
    Stereographic,
    Equisolid,
    Panoramic,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Optics {
    projection: Projection,
    field: f32,
    vignette_radius: f32,
    unit: f32,
    distortion: [f32; 5],
    tca: [f32; 6],
    vignette: [f32; 3],
    shift: [f32; 2],
}

impl Default for Optics {
    fn default() -> Self {
        Self {
            projection: Projection::Rectilinear,
            field: 0.,
            vignette_radius: 1.,
            unit: 1.,
            distortion: [1., 0., 0., 0., 0.],
            tca: [1., 0., 0., 1., 0., 0.],
            vignette: [0.; 3],
            shift: [0.; 2],
        }
    }
}

impl Optics {
    pub fn select(profiles: &[Profile], s: &Settings, auto: impl FnOnce() -> [f32; 2]) -> Self {
        let mut visible = profiles.iter().filter(|p| p.visible(s));
        let single = visible.clone().nth(1).is_none();
        let selected = visible.find(|p| {
            s.lens_profile
                && match &s.lens_model {
                    Some(name) => name == p.name,
                    None => single || p.flags & 8 != 0,
                }
        });
        let mut optics = selected.map_or_else(Self::default, |p| p.optics);
        let ca = if s.ca_auto && selected.is_none_or(|p| p.flags & 2 == 0) {
            auto()
        } else {
            [0.; 2]
        };
        optics.shift = [ca[0] + s.ca_red * 0.00005, ca[1] + s.ca_blue * 0.00005];
        optics
    }

    pub fn active(&self) -> bool {
        *self != Self::default()
    }

    pub fn map(self, size: (u32, u32)) -> Map {
        let center = [(size.0 - 1) as f32 * 0.5, (size.1 - 1) as f32 * 0.5];
        let norm = 1. / center[0].hypot(center[1]).max(1.);
        // Invert the radial mapping at the two axis ends and the corner. Use
        // one scale for the whole canvas, including cropped and rotated views.
        let mut zoom = 1.;
        if self.distortion != Self::default().distortion
            || self.projection != Projection::Rectilinear
        {
            for radius in [center[0] * norm, center[1] * norm, 1.] {
                let (mut lo, mut hi) = (0., zoom);
                for _ in 0..18 {
                    let mid = (lo + hi) * 0.5;
                    if mid * self.radial(mid * radius) > 1. {
                        hi = mid;
                    } else {
                        lo = mid;
                    }
                }
                zoom = lo;
            }
            // Reserve a narrow optical border for the interpolation and TCA taps.
            zoom /= if self.tca == Self::default().tca {
                1.001
            } else {
                1.002001
            };
        }
        Map {
            optics: self,
            center,
            norm,
            size,
            zoom,
        }
    }

    #[inline]
    fn projection_scale(&self, radius: f32) -> f32 {
        let q = radius * self.field;
        if q < 1e-6 || self.projection == Projection::Rectilinear {
            1.
        } else {
            let angle = q.atan();
            match self.projection {
                Projection::Fisheye | Projection::Panoramic => angle / q,
                Projection::Equisolid => 2. * (angle * 0.5).sin() / q,
                Projection::Stereographic => 2. * (angle * 0.5).tan() / q,
                Projection::Rectilinear => 1.,
            }
        }
    }

    #[inline]
    fn radial(&self, radius: f32) -> f32 {
        let projection = self.projection_scale(radius);
        let r = radius * projection * self.unit;
        let [a, b, c, d, e] = self.distortion;
        projection * (a + r * (b + r * (c + r * (d + r * e))))
    }
}

pub(super) struct Map {
    zoom: f32,
    optics: Optics,
    center: [f32; 2],
    norm: f32,
    size: (u32, u32),
}

impl Map {
    fn scales(&self, x: f32, y: f32) -> ([f32; 3], f32) {
        let o = &self.optics;
        let radius = (x * x + y * y).sqrt() * self.norm;
        let s = self.zoom * o.radial(self.zoom * radius);
        let t = s * radius * o.unit;
        let rr = (s * radius * o.vignette_radius).powi(2);
        let [vr, cr, br, vb, cb, bb] = o.tca;
        let [k1, k2, k3] = o.vignette;
        let gain = (1. + rr * (k1 + rr * (k2 + rr * k3)))
            .clamp(0.125, 4.)
            .recip();
        (
            [
                s * (vr + t * (cr + t * br)) + o.shift[0],
                s,
                s * (vb + t * (cb + t * bb)) + o.shift[1],
            ],
            gain,
        )
    }

    fn coords(&self, x: u32, y: u32) -> ([[f32; 2]; 3], f32) {
        let [cx, cy] = self.center;
        let (dx, dy) = (x as f32 - cx, y as f32 - cy);
        let (scale, gain) = self.scales(dx, dy);
        (
            scale.map(|s| {
                [
                    (cx + dx * s).clamp(0., (self.size.0 - 1) as f32),
                    (cy + dy * s).clamp(0., (self.size.1 - 1) as f32),
                ]
            }),
            gain,
        )
    }

    /// Bound every bilinear tap without scanning the tile before demosaicing it.
    /// Coefficients may have either sign. Bounding each Horner step also covers
    /// extrema inside the tile, which a check of the four corners would miss.
    pub fn bounds(&self, rect @ [x, y, w, h]: [u32; 4]) -> [u32; 4] {
        if !self.optics.active() || (w, h) == self.size {
            return rect;
        }
        fn product([a, b]: [f32; 2], [c, d]: [f32; 2]) -> [f32; 2] {
            let [p, q, r, s] = [a * c, a * d, b * c, b * d];
            [p.min(q).min(r.min(s)), p.max(q).max(r.max(s))]
        }
        fn polynomial<const N: usize>(r: [f32; 2], coefficients: [f32; N]) -> [f32; 2] {
            coefficients
                .into_iter()
                .rev()
                .fold([0.; 2], |v, k| product(v, r).map(|x| k + x))
        }

        let [cx, cy] = self.center;
        let dx = [x as f32 - cx, (x + w - 1) as f32 - cx];
        let dy = [y as f32 - cy, (y + h - 1) as f32 - cy];
        let distances = |[l, r]: [f32; 2]| [l.max(-r).max(0.), l.abs().max(r.abs())];
        let (xs, ys) = (distances(dx), distances(dy));
        let radius = [0, 1].map(|i| (xs[i] * xs[i] + ys[i] * ys[i]).sqrt() * self.norm);
        let o = self.optics;
        let zoomed = radius.map(|r| self.zoom * r);
        // Every supported projection has a constant or decreasing radial scale.
        let projection = [zoomed[1], zoomed[0]].map(|r| o.projection_scale(r));
        let r = product(zoomed, projection).map(|v| v * o.unit);
        let green = product(projection, polynomial(r, o.distortion)).map(|v| v * self.zoom);
        let t = product(green, radius).map(|v| v * o.unit);
        let [vr, cr, br, vb, cb, bb] = o.tca;
        let mut scale = green;
        for (coefficients, shift) in [([vr, cr, br], o.shift[0]), ([vb, cb, bb], o.shift[1])] {
            let [lo, hi] = product(green, polynomial(t, coefficients));
            scale = [scale[0].min(lo + shift), scale[1].max(hi + shift)];
        }

        // Include the original tile and one extra tap for GPU rounding.
        let window = |d, center: f32, start: u32, length: u32, limit: u32| {
            let [lo, hi] = product(d, scale).map(|v| (center + v) as u32);
            let left = start.min(lo).saturating_sub(1);
            let right = (start + length).max(hi.saturating_add(3)).min(limit);
            (left, right - left)
        };
        let (x, w) = window(dx, cx, x, w, self.size.0);
        let (y, h) = window(dy, cy, y, h, self.size.1);
        [x, y, w, h]
    }

    pub fn apply(&self, source: &Rgba32FImage, window: [u32; 4], output: [u32; 4]) -> Rgba32FImage {
        let [_, _, w, h] = output;
        let mut image = Rgba32FImage::from_raw(w, h, crate::frame_buffer(w, h)).unwrap();
        #[cfg(all(target_os = "macos", feature = "metal"))]
        if self.size.0 * self.size.1 >= 512 * 512
            && self.apply_metal(source, window, output, &mut image)
        {
            return image;
        }
        self.apply_cpu(source, window, output, &mut image);
        image
    }

    // Use the same rectilinear polynomial in Rust and Metal. Non-rectilinear
    // projections use the reference trigonometric functions on the CPU.
    #[cfg(all(target_os = "macos", feature = "metal"))]
    fn apply_metal(
        &self,
        source: &Rgba32FImage,
        window: [u32; 4],
        output: [u32; 4],
        image: &mut Rgba32FImage,
    ) -> bool {
        use crate::color::gpu;
        let o = &self.optics;
        if gpu::disabled() || o.projection != Projection::Rectilinear {
            return false;
        }
        #[repr(C)]
        struct Parameters {
            source: [u32; 4],
            output: [u32; 4],
            canvas: [u32; 2],
            center: [f32; 2],
            norm: f32,
            zoom: f32,
            unit: f32,
            vignette_radius: f32,
            distortion: [f32; 5],
            tca: [f32; 6],
            vignette: [f32; 3],
            shift: [f32; 2],
        }
        const _: () = assert!(std::mem::size_of::<Parameters>() == 128);
        let params = Parameters {
            source: window,
            output,
            canvas: self.size.into(),
            center: self.center,
            norm: self.norm,
            zoom: self.zoom,
            unit: o.unit,
            vignette_radius: o.vignette_radius,
            distortion: o.distortion,
            tca: o.tca,
            vignette: o.vignette,
            shift: o.shift,
        };
        // SAFETY: source and destination are independent linear RGBA images.
        // The source window contains the destination and all interpolation taps.
        let pixels = source.as_raw();
        unsafe {
            gpu::project(
                gpu::Projection::Optics,
                pixels,
                0..pixels.len(),
                image,
                &params,
            )
        }
    }

    fn apply_cpu(
        &self,
        source: &Rgba32FImage,
        [ox, oy, ..]: [u32; 4],
        [x, y, w, _]: [u32; 4],
        image: &mut Rgba32FImage,
    ) {
        let pixels = image.as_mut();
        let width = source.width() as usize;
        let src = source.as_raw().as_chunks::<4>().0;
        pixels
            .par_chunks_mut(w as usize * 4)
            .enumerate()
            .for_each(|(j, row)| {
                for (i, pixel) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                    let (pos, gain) = self.coords(x + i as u32, y + j as u32);
                    for (c, [sx, sy]) in pos.into_iter().enumerate() {
                        let (u, v) = ((sx as u32 - ox) as usize, (sy as u32 - oy) as usize);
                        let (fx, fy) = (sx - sx.floor(), sy - sy.floor());
                        let right = (u + 1).min(width - 1);
                        let bottom = (v + 1).min(source.height() as usize - 1);
                        let at = |row: usize| {
                            let a = src[row * width + u][c];
                            a + fx * (src[row * width + right][c] - a)
                        };
                        let top = at(v);
                        pixel[c] = top + fy * (at(bottom) - top);
                    }
                    // RAW is opaque, so this carries gain to the camera pass. Raster
                    // corrections have unit gain and retain the original alpha.
                    let index = (y + j as u32 - oy) as usize * width + (x + i as u32 - ox) as usize;
                    pixel[3] = src[index][3] * gain;
                }
            });
    }
}

// Fit one radial displacement per channel. Within each patch, eliminate
// brightness and contrast before solving for motion along the color gradient.
// The median ignores colored edges and patches with a different depth of field.
pub(super) fn estimate_ca(image: &Rgba32FImage) -> [f32; 2] {
    let (w, h) = image.dimensions();
    if w < 16 || h < 16 {
        return [0.; 2];
    }
    let pixels = image.as_raw().as_chunks::<4>().0;
    let row = w as usize;
    [0, 2].map(|c| {
        let mut estimates = Vec::new();
        for top in (1..h - 1).step_by(32) {
            for left in (1..w - 1).step_by(32) {
                let [
                    mut n,
                    mut g,
                    mut v,
                    mut d,
                    mut gg,
                    mut vv,
                    mut dd,
                    mut gv,
                    mut gd,
                    mut vd,
                ] = [0f64; 10];
                for y in (top..(top + 32).min(h - 1)).step_by(2) {
                    let dy = y as f32 - (h - 1) as f32 * 0.5;
                    for x in (left..(left + 32).min(w - 1)).step_by(2) {
                        let dx = x as f32 - (w - 1) as f32 * 0.5;
                        let i = y as usize * row + x as usize;
                        let a = f64::from(pixels[i][1]);
                        let b = f64::from(pixels[i][c]);
                        if !(0.01..0.95).contains(&a) || !(0.01..0.95).contains(&b) {
                            continue;
                        }
                        let r = f64::from(
                            dx * (pixels[i + 1][c] - pixels[i - 1][c])
                                + dy * (pixels[i + row][c] - pixels[i - row][c]),
                        ) * 0.5;
                        n += 1.;
                        g += a;
                        v += b;
                        d += r;
                        gg += a * a;
                        vv += b * b;
                        dd += r * r;
                        gv += a * b;
                        gd += a * r;
                        vd += b * r;
                    }
                }
                if n < 32. {
                    continue;
                }
                gg -= g * g / n;
                vv -= v * v / n;
                dd -= d * d / n;
                gv -= g * v / n;
                gd -= g * d / n;
                vd -= v * d / n;
                if gg < 0.001 || gv <= 0. || gv * gv < 0.6 * gg * vv {
                    continue;
                }
                let weight = dd - gd * gd / gg;
                if weight > 1. {
                    let shift = (gd * gv / gg - vd) / weight;
                    if shift.abs() <= 0.01 {
                        estimates.push(shift as f32);
                    }
                }
            }
        }
        if estimates.len() < 4 {
            return 0.;
        }
        let middle = estimates.len() / 2;
        estimates
            .select_nth_unstable_by(middle, f32::total_cmp)
            .1
            .clamp(-0.005, 0.005)
    })
}

#[test]
fn tile_bounds_cover_all_channels_and_bilinear_neighbors() {
    // Include distortion with a turning point, asymmetric TCA, all projections
    // and the extreme edges of a large frame.
    let (width, height) = (11654, 8726);
    for projection in [
        Projection::Rectilinear,
        Projection::Fisheye,
        Projection::Equisolid,
        Projection::Stereographic,
        Projection::Panoramic,
    ] {
        let map = Optics {
            projection,
            field: 1.75,
            distortion: [1.04, -0.18, 0.05, 0.12, -0.05],
            unit: 1.82,
            tca: [1.001, 0.002, -0.0005, 0.999, -0.001, 0.0006],
            shift: [0.005, -0.005],
            ..Optics::default()
        }
        .map((width, height));
        for rect @ [x, y, w, h] in [
            [0, 0, 1, 1],
            [0, 8353, 527, 373],
            [width - 259, 0, 259, 198],
            [5709, 4351, 277, 39],
            [6732, 7316, 140, 83],
        ] {
            let [l, t, sw, sh] = map.bounds(rect);
            assert!(l <= x && t <= y && x + w <= l + sw && y + h <= t + sh);
            assert!(l + sw <= width && t + sh <= height);
            for j in y..y + h {
                for i in x..x + w {
                    for [sx, sy] in map.coords(i, j).0 {
                        let (a, b) = (sx as u32, sy as u32);
                        assert!(
                            a >= l && (a + 1).min(width - 1) < l + sw,
                            "{projection:?} {i} {j} x"
                        );
                        assert!(
                            b >= t && (b + 1).min(height - 1) < t + sh,
                            "{projection:?} {i} {j} y"
                        );
                    }
                }
            }
        }
    }
}

#[cfg(all(test, target_os = "macos", feature = "metal"))]
#[test]
#[ignore = "requires a Metal device"]
fn metal_optics_match_cpu_and_full_frame_at_the_edges() {
    let (w, h) = (873, 661);
    let frame = Rgba32FImage::from_fn(w, h, |x, y| {
        image::Rgba([
            ((x + 5 * y) * 157 % 256) as f32 / 255.,
            ((x + 11 * y) * 317 % 256) as f32 / 255.,
            ((7 * x + y) * 137 % 256) as f32 / 255.,
            (x % 4) as f32 * 0.25,
        ])
    });
    let map = Optics {
        distortion: [1.03, -0.007, -0.017, 0.001, -0.001],
        unit: 1.8,
        tca: [1.001, 0.002, -0.0005, 0.999, -0.001, 0.0006],
        vignette: [-0.4, 0.15, -0.05],
        shift: [0.00004, -0.0005],
        ..Default::default()
    }
    .map((w, h));
    let all = [0, 0, w, h];
    let mut cpu = Rgba32FImage::new(w, h);
    let mut gpu = cpu.clone();
    map.apply_cpu(&frame, all, all, &mut cpu);
    assert_eq!(cpu.get_pixel(1, 0)[3], frame.get_pixel(1, 0)[3] * map.coords(1, 0).1);
    assert!(map.apply_metal(&frame, all, all, &mut gpu));
    let max = cpu
        .as_raw()
        .iter()
        .zip(gpu.as_raw())
        .map(|(a, b)| (a - b).abs())
        .fold(0., f32::max);
    eprintln!("Lens max error {max}");
    assert!(max < 0.0005);
    for rect in [
        [0, 0, 13, 83],
        [133, 179, 256, 127],
        [710, 419, w - 710, h - 419],
    ] {
        let window = map.bounds(rect);
        let tile = map.apply(&crate::crop_pixels(&frame, window), window, rect);
        assert!(tile == crate::crop_pixels(&gpu, rect));
    }
}
