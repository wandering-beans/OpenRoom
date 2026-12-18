use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Settings {
    pub version: u8,
    pub film_look: Option<crate::film::FilmLook>,
    pub film_grain: f32,
    pub masks: Vec<crate::masks::Mask>,
    pub aspect: f32,
    pub offset_x: f32,
    pub offset_y: f32,
    pub constrain_crop: bool,
    pub exposure: f32,
    pub temperature: f32,
    pub tint: f32,
    /// None retains as-shot WB and the legacy relative adjustments.
    pub raw_temperature: Option<f32>,
    pub raw_tint: f32,
    /// Raster images have baked WB; 6504 K is a reference, not camera metadata.
    pub raster_temperature: Option<f32>,
    /// Captured when editing; None keeps the original 6504 K reference of older recipes.
    pub raster_reference_temperature: Option<f32>,
    pub raster_tint: f32,
    pub contrast: f32,
    pub highlights: f32,
    pub shadows: f32,
    pub whites: f32,
    pub blacks: f32,
    pub texture: f32,
    pub clarity: f32,
    pub dehaze: f32,
    pub vibrance: f32,
    pub saturation: f32,
    pub monochrome: bool,
    /// Five output values at fixed input positions 0, .25, .5, .75, 1; master/R/G/B.
    pub curves: [[f32; 5]; 4],
    /// Empty channels retain legacy five-point rendering for existing catalogs.
    pub point_curves: [Vec<[f32; 2]>; 4],
    /// Hue, saturation, luminance for red/orange/yellow/green/aqua/blue/purple/magenta.
    pub mixer: [[f32; 3]; 8],
    /// Hue degrees, saturation, luminance for shadows/midtones/highlights/global.
    pub grading: [[f32; 3]; 4],
    pub grading_balance: f32,
    pub grading_blending: f32,
    pub sharpen: f32,
    pub sharpen_radius: f32,
    pub sharpen_detail: f32,
    pub sharpen_masking: f32,
    pub noise_luma: f32,
    pub noise_color: f32,
    pub lens_profile: bool,
    pub lens_model: Option<String>,
    pub ca_auto: bool,
    pub ca_red: f32,
    pub ca_blue: f32,
    pub defringe: bool,
    pub defringe_radius: f32,
    pub defringe_threshold: f32,
    /// Normalized x/y/width/height after rotation, flip and geometry correction.
    pub crop: [f32; 4],
    pub quarter_turns: u8,
    pub flip_h: bool,
    pub flip_v: bool,
    pub angle: f32,
    pub perspective_h: f32,
    pub perspective_v: f32,
    pub scale: f32,
    pub distortion: f32,
    pub vignette: f32,
    pub vignette_midpoint: f32,
    pub vignette_feather: f32,
    pub grain: f32,
    pub grain_size: f32,
    pub grain_roughness: f32,
    // Keep new spatial edits at the end for compatibility with existing preview cache keys.
    pub repairs: Vec<crate::repair::Spot>,
    /// Unexposed film sampled in sRGB, before the inversion curve.
    pub film_base: Option<[u8; 3]>,
    pub aspect_vertical: bool,
    pub crop_from_end: [bool; 2],
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            version: 1,
            film_look: None,
            film_grain: crate::film::DEFAULT_GRAIN_STRENGTH,
            repairs: Vec::new(),
            film_base: None,
            masks: Vec::new(),
            aspect: 0.,
            aspect_vertical: false,
            crop_from_end: [false; 2],
            offset_x: 0.,
            offset_y: 0.,
            constrain_crop: false,
            exposure: 0.,
            temperature: 0.,
            tint: 0.,
            raw_temperature: None,
            raw_tint: 0.,
            raster_temperature: None,
            raster_reference_temperature: None,
            raster_tint: 0.,
            contrast: 0.,
            highlights: 0.,
            shadows: 0.,
            whites: 0.,
            blacks: 0.,
            texture: 0.,
            clarity: 0.,
            dehaze: 0.,
            vibrance: 0.,
            saturation: 0.,
            monochrome: false,
            curves: [[0., 0.25, 0.5, 0.75, 1.]; 4],
            point_curves: Default::default(),
            mixer: [[0.; 3]; 8],
            grading: [[0.; 3]; 4],
            grading_balance: 0.,
            grading_blending: 50.,
            sharpen: 0.,
            sharpen_radius: 1.,
            sharpen_detail: 25.,
            sharpen_masking: 0.,
            noise_luma: 0.,
            noise_color: 0.,
            lens_profile: true,
            lens_model: None,
            ca_auto: false,
            ca_red: 0.,
            ca_blue: 0.,
            defringe: false,
            defringe_radius: 2.,
            defringe_threshold: 13.,
            crop: [0., 0., 1., 1.],
            quarter_turns: 0,
            flip_h: false,
            flip_v: false,
            angle: 0.,
            perspective_h: 0.,
            perspective_v: 0.,
            scale: 100.,
            distortion: 0.,
            vignette: 0.,
            vignette_midpoint: 50.,
            vignette_feather: 50.,
            grain: 0.,
            grain_size: 25.,
            grain_roughness: 50.,
        }
    }
}
impl Settings {
    /// Bind legacy manual selections to the saved photo before editing its geometry.
    fn anchor_masks(&mut self) {
        let space = crate::MaskSpace::from(&*self);
        for mask in &mut self.masks { mask.anchor(space); }
    }

    pub fn for_edit(recipe: &str) -> Result<Self> {
        let mut settings: Self = serde_json::from_str(recipe)?;
        settings.validate()?;
        settings.anchor_masks();
        Ok(settings)
    }

    pub(crate) fn has_geometry_transform(&self) -> bool {
        self.angle != 0. || self.perspective_h != 0. || self.perspective_v != 0.
            || self.scale != 100. || self.distortion != 0. || self.aspect != 0.
            || self.offset_x != 0. || self.offset_y != 0.
    }

    pub(crate) fn has_orientation(&self) -> bool {
        self.quarter_turns != 0 || self.flip_h || self.flip_v
    }

    pub(crate) fn canvas_size(&self, width: u32, height: u32) -> (u32, u32) {
        if self.quarter_turns % 2 == 1 { (height, width) } else { (width, height) }
    }

    /// Oriented crop in native pixels, before any display downsampling.
    pub fn native_crop(&self, width: u32, height: u32) -> [u32; 4] {
        let (w, h) = self.canvas_size(width, height);
        crate::crop_rect(self, w, h)
    }

    /// Undo the integer transforms on a rectangle already validated against the canvas.
    pub(crate) fn source_rect(&self, [x, y, w, h]: [u32; 4], sw: u32, sh: u32) -> [u32; 4] {
        let (cw, ch) = self.canvas_size(sw, sh);
        let left = if self.flip_h { cw - x - w } else { x };
        let top = if self.flip_v { ch - y - h } else { y };
        match self.quarter_turns {
            1 => [top, sh - left - w, h, w],
            2 => [sw - left - w, sh - top - h, w, h],
            3 => [sw - top - h, left, h, w],
            _ => [left, top, w, h],
        }
    }

    /// Finding an opaque constrained crop requires the full image's alpha.
    pub fn can_render_region(&self) -> bool {
        !self.constrain_crop
    }

    pub(crate) fn needs_native_detail(&self) -> bool {
        self.sharpen > 0. || self.noise_luma > 0. || self.noise_color > 0.
            || self.ca_red != 0. || self.ca_blue != 0. || self.defringe
    }

    pub fn can_render_raster_region(&self) -> bool {
        self.can_render_region() && !self.needs_native_detail()
    }

    /// A draft can be subsampled. Repairs and warps need a consistent sampling
    /// grid, so keep the whole-photo draft until the 1:1 tile is available.
    pub fn can_render_draft_region(&self) -> bool {
        self.can_render_region() && !self.has_geometry_transform()
            && self.repairs.iter().all(|spot| spot.opacity == 0.)
    }

    pub fn preview_cache_recipe(&self) -> Result<String> {
        let mut json = serde_json::to_string(self)?;
        // A mask anchored to this exact view renders identically to its legacy recipe.
        if !self.masks.is_empty() {
            let space = serde_json::to_string(&crate::MaskSpace::from(self))?;
            json = json.replace(&format!(r#""space":{space},"kind":"#), r#""kind":"#);
        }
        // Preserve existing keys when newly added spatial settings have their defaults.
        for suffix in [r#","crop_from_end":[false,false]}"#, r#","aspect_vertical":false}"#, r#","film_base":null}"#, r#","repairs":[]}"#] {
            if let Some(previous) = json.strip_suffix(suffix) {
                json.truncate(previous.len());
                json.push('}');
            }
        }
        Ok(json)
    }

    /// Version 1 defaults are part of the on-disk format; changing them requires a new version.
    pub fn catalog_recipe(&self) -> Result<String> {
        self.validate()?;
        static DEFAULTS: std::sync::LazyLock<serde_json::Value> = std::sync::LazyLock::new(|| {
            serde_json::to_value(Settings::default()).expect("default settings serialize")
        });
        let mut recipe = serde_json::to_value(self)?;
        recipe
            .as_object_mut()
            .expect("Settings serializes as an object")
            .retain(|key, value| {
                key == "version" || (key == "film_grain" && self.film_look.is_some()) || DEFAULTS.get(key) != Some(value)
            });
        Ok(serde_json::to_string(&recipe)?)
    }

    pub fn validate(&self) -> Result<()> {
        if let Some(model) = &self.lens_model {
            ensure!(!model.is_empty() && model.len() < 256 && !model.contains('\0'), "Invalid lens profile name");
        }
        ensure!(self.version == 1, "Unsupported development recipe version");
        ensure!(self.film_base.is_none_or(|rgb| !rgb.contains(&0)), "Film base channels must be 1..255");
        let range =
            |value: f32, min: f32, max: f32| value.is_finite() && (min..=max).contains(&value);
        ensure!(
            self.raw_temperature.is_none_or(|v| range(v, 2000., 60000.)),
            "RAW temperature must be 2000..60000 K"
        );
        ensure!(
            range(self.raw_tint, -150., 150.),
            "RAW tint must be -150..150"
        );
        ensure!(
            self.raster_temperature
                .is_none_or(|v| range(v, 2000., 60000.))
                && self
                    .raster_reference_temperature
                    .is_none_or(|v| range(v, 2000., 60000.))
                && range(self.raster_tint, -150., 150.),
            "Raster WB must be 2000..60000 K and tint -150..150"
        );
        ensure!(range(self.exposure, -5., 5.), "Exposure must be -5..5 EV");
        for value in [
            self.aspect,
            self.offset_x,
            self.offset_y,
            self.temperature,
            self.tint,
            self.contrast,
            self.highlights,
            self.shadows,
            self.whites,
            self.blacks,
            self.texture,
            self.clarity,
            self.dehaze,
            self.vibrance,
            self.perspective_h,
            self.perspective_v,
            self.distortion,
            self.vignette,
            self.grading_balance,
            self.ca_red,
            self.ca_blue,
        ] {
            ensure!(
                range(value, -100., 100.),
                "Adjustment must be finite and -100..100"
            );
        }
        ensure!(
            range(self.saturation, -100., 300.),
            "Saturation must be finite and -100..300"
        );
        for value in [
            self.sharpen_detail,
            self.sharpen_masking,
            self.noise_luma,
            self.noise_color,
            self.vignette_midpoint,
            self.vignette_feather,
            self.grain,
            self.film_grain,
            self.grain_size,
            self.grain_roughness,
            self.grading_blending,
            self.defringe_threshold,
        ] {
            ensure!(
                range(value, 0., 100.),
                "Adjustment must be finite and 0..100"
            );
        }
        ensure!(
            range(self.defringe_radius, 0.5, 5.),
            "Defringe radius must be 0.5..5"
        );
        ensure!(
            range(self.sharpen, 0., 150.) && range(self.sharpen_radius, 0.5, 3.),
            "Invalid sharpening settings"
        );
        ensure!(
            range(self.angle, -45., 45.) && range(self.scale, 50., 200.) && self.quarter_turns < 4,
            "Invalid geometry"
        );
        let [x, y, width, height] = self.crop;
        ensure!(
            range(x, 0., 1.)
                && range(y, 0., 1.)
                && range(width, 0.01, 1.)
                && range(height, 0.01, 1.)
                && x + width <= 1.00001
                && y + height <= 1.00001,
            "Crop must lie within the photo"
        );
        ensure!(
            self.curves
                .iter()
                .flatten()
                .all(|value| range(*value, 0., 1.)),
            "Invalid tone curve"
        );
        for points in &self.point_curves {
            ensure!(
                points.is_empty()
                    || (points.len() >= 2
                        && points.len() <= 32
                        && points[0][0] == 0.
                        && points.last().unwrap()[0] == 1.
                        && points
                            .iter()
                            .flatten()
                            .all(|v| v.is_finite() && (0. ..=1.).contains(v))
                        && points.windows(2).all(|p| p[1][0] - p[0][0] >= 0.0001)),
                "Invalid point curve"
            );
        }
        ensure!(
            self.mixer
                .iter()
                .flatten()
                .all(|value| range(*value, -100., 100.)),
            "Invalid color mixer"
        );
        for [hue, saturation, luminance] in self.grading {
            ensure!(
                range(hue, 0., 360.)
                    && range(saturation, 0., 100.)
                    && range(luminance, -100., 100.),
                "Invalid color grading"
            );
        }
        ensure!(self.repairs.len() <= 256, "Too many repair spots");
        let mut stroke_points = 0;
        for spot in &self.repairs {
            spot.validate()?;
            stroke_points += spot.stroke.len();
        }
        ensure!(stroke_points <= 16384, "Too many repair brush points");
        ensure!(self.masks.len() <= 32, "Too many masks (maximum 32)");
        let mut points = 0;
        for mask in &self.masks {
            mask.validate_tree(0, &mut 0, &mut points)?;
        }
        Ok(())
    }
}
