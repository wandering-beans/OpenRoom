//! Built-in display-referred profiles. Channel triples are in RGB order.
//! Tone points are output levels at 0%, 25%, 50%, 75% and 100% input.
//! Chroma scales each channel's distance from luma. Shadows and lights are additive tints.
//! Grain is the amplitude at 100% strength; radius is in reference pixels at a 3200 px long edge.

use super::FilmLook;

pub(crate) const DEFAULT_GRAIN_STRENGTH: f32 = 35.;
const COLOR_LUMA: [f32; 3] = [0.2126, 0.7152, 0.0722];

pub(super) struct Profile {
    pub(super) luma: [f32; 3],
    pub(super) tone: [f32; 5],
    pub(super) chroma: [f32; 3],
    pub(super) shadows: [f32; 3],
    pub(super) lights: [f32; 3],
    pub(super) grain: f32,
    pub(super) radius: f32,
}

impl FilmLook {
    pub(super) const fn profile(self) -> Profile {
        match self {
            Self::Portra => Profile {
                luma: COLOR_LUMA,
                tone: [0.024, 0.266, 0.545, 0.784, 0.977],
                chroma: [0.99, 0.92, 0.89],
                shadows: [0.004, 0.002, 0.007],
                lights: [0.022, 0.003, -0.019],
                grain: 0.029,
                radius: 1.65,
            },
            Self::Pro400H => Profile {
                luma: COLOR_LUMA,
                tone: [0.031, 0.26, 0.535, 0.79, 0.989],
                chroma: [0.86, 0.97, 0.91],
                shadows: [-0.010, 0.012, 0.009],
                lights: [-0.009, 0.010, 0.008],
                grain: 0.027,
                radius: 1.50,
            },
            Self::TriX => Profile {
                luma: [0.30, 0.58, 0.12],
                tone: [0.016, 0.205, 0.49, 0.805, 0.988],
                chroma: [0.; 3],
                shadows: [0.; 3],
                lights: [0.; 3],
                grain: 0.071,
                radius: 2.15,
            },
            Self::Velvia => Profile {
                luma: COLOR_LUMA,
                tone: [0.004, 0.198, 0.49, 0.802, 0.993],
                chroma: [1.30, 1.27, 1.36],
                shadows: [0.002, -0.005, 0.010],
                lights: [0.008, 0.002, -0.003],
                grain: 0.016,
                radius: 1.15,
            },
            Self::Provia => Profile {
                luma: COLOR_LUMA,
                tone: [0.006, 0.236, 0.502, 0.768, 0.99],
                chroma: [1.07, 1.09, 1.11],
                shadows: [-0.004, 0., 0.007],
                lights: [0.; 3],
                grain: 0.014,
                radius: 1.05,
            },
            Self::Ultramax => Profile {
                luma: COLOR_LUMA,
                tone: [0.019, 0.23, 0.541, 0.808, 0.986],
                chroma: [1.18, 1.08, 1.22],
                shadows: [-0.004, 0.003, 0.012],
                lights: [0.024, 0.008, -0.021],
                grain: 0.046,
                radius: 1.80,
            },
        }
    }
}
