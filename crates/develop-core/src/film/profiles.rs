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
    // Master, red, green and blue use the same point-curve stage as the comparison recipes.
    pub(crate) fn curve_points(self, channel: usize) -> Option<[[f32; 2]; 7]> {
        let output = match (self, channel) {
            (Self::Pro400H, 0) => [0.019608, 0.086275, 0.247059, 0.521569, 0.792157, 0.929412, 0.984314],
            (Self::Pro400H, 1) => [0.0, 0.058824, 0.207843, 0.486275, 0.776471, 0.937255, 1.0],
            (Self::Pro400H, 2) => [0.003922, 0.07451, 0.235294, 0.517647, 0.792157, 0.937255, 1.0],
            (Self::Pro400H, 3) => [0.007843, 0.078431, 0.239216, 0.509804, 0.784314, 0.933333, 0.996078],
            (Self::Portra, 0) => [0.007843, 0.058824, 0.196078, 0.513725, 0.792157, 0.917647, 0.968627],
            (Self::Portra, 1) => [0.003922, 0.07451, 0.235294, 0.529412, 0.807843, 0.952941, 1.0],
            (Self::Portra, 2) => [0.0, 0.062745, 0.22353, 0.509804, 0.792157, 0.941177, 1.0],
            (Self::Portra, 3) => [0.015686, 0.078431, 0.223529, 0.482353, 0.74902, 0.909804, 0.984314],
            (Self::TriX, 0) => [0.0, 0.031373, 0.160784, 0.482353, 0.827451, 0.956863, 1.0],
            (Self::TriXV2, 0) => [0.003922, 0.066667, 0.219608, 0.482353, 0.827451, 0.956863, 1.0],
            (Self::Velvia, 0) => [0.0, 0.047059, 0.196078, 0.501961, 0.8, 0.941176, 0.992157],
            (Self::Velvia, 1) => [0.0, 0.058824, 0.211765, 0.501961, 0.796078, 0.941176, 1.0],
            (Self::Velvia, 2) => [0.0, 0.054902, 0.211765, 0.517647, 0.796078, 0.937255, 0.992157],
            (Self::Velvia, 3) => [0.0, 0.066667, 0.231373, 0.521569, 0.8, 0.937255, 0.992157],
            (Self::Provia, 0) => [0.0, 0.054902, 0.211765, 0.505882, 0.796078, 0.937255, 0.992157],
            (Self::Provia, 2) => [0.0, 0.062745, 0.223529, 0.505882, 0.784314, 0.937255, 1.0],
            (Self::Provia, 3) => [0.0, 0.066667, 0.227451, 0.509804, 0.784314, 0.937255, 1.0],
            (Self::Ultramax, 0) => [0.007843, 0.05098, 0.188235, 0.517647, 0.819608, 0.941176, 0.984314],
            (Self::Ultramax, 1) => [0.0, 0.05098, 0.203922, 0.529412, 0.831373, 0.956863, 1.0],
            (Self::Ultramax, 2) => [0.0, 0.062745, 0.223529, 0.505882, 0.788235, 0.937255, 1.0],
            (Self::Ultramax, 3) => [0.011765, 0.090196, 0.258824, 0.505882, 0.741176, 0.905882, 0.984314],
            (Self::Gold200, 0) => [0.007843, 0.113725, 0.301961, 0.509804, 0.745098, 0.890196, 0.988235],
            (Self::Gold200, 1) => [0.0, 0.121569, 0.321569, 0.521569, 0.741176, 0.886275, 1.0],
            (Self::Gold200, 2) => [0.0, 0.12549, 0.317647, 0.509804, 0.729412, 0.882353, 1.0],
            (Self::Gold200, 3) => [0.007843, 0.129412, 0.305882, 0.482353, 0.698039, 0.858824, 0.988235],
            _ => return None,
        };
        let input = match self {
            Self::Gold200 => [0.0, 0.12549, 0.313725, 0.501961, 0.721569, 0.878431, 1.0],
            _ => [0.0, 0.062745, 0.219608, 0.501961, 0.784314, 0.937255, 1.0],
        };
        Some(std::array::from_fn(|i| [input[i], output[i]]))
    }

    pub(super) const fn profile(self) -> Profile {
        match self {
            Self::PortraV1 | Self::Portra => Profile {
                luma: COLOR_LUMA,
                tone: [0.024, 0.266, 0.545, 0.784, 0.977],
                chroma: [0.99, 0.92, 0.89],
                shadows: [0.004, 0.002, 0.007],
                lights: [0.022, 0.003, -0.019],
                grain: 0.029,
                radius: 1.65,
            },
            Self::Pro400HV1 | Self::Pro400H => Profile {
                luma: COLOR_LUMA,
                tone: [0.031, 0.26, 0.535, 0.79, 0.989],
                chroma: [0.86, 0.97, 0.91],
                shadows: [-0.010, 0.012, 0.009],
                lights: [-0.009, 0.010, 0.008],
                grain: 0.027,
                radius: 1.50,
            },
            Self::TriXV1 | Self::TriXV2 | Self::TriX => Profile {
                luma: [0.30, 0.58, 0.12],
                tone: [0.016, 0.205, 0.49, 0.805, 0.988],
                chroma: [0.; 3],
                shadows: [0.; 3],
                lights: [0.; 3],
                grain: 0.071,
                radius: 2.15,
            },
            Self::VelviaV1 | Self::Velvia => Profile {
                luma: COLOR_LUMA,
                tone: [0.004, 0.198, 0.49, 0.802, 0.993],
                chroma: [1.30, 1.27, 1.36],
                shadows: [0.002, -0.005, 0.010],
                lights: [0.008, 0.002, -0.003],
                grain: 0.016,
                radius: 1.15,
            },
            Self::ProviaV1 | Self::Provia => Profile {
                luma: COLOR_LUMA,
                tone: [0.006, 0.236, 0.502, 0.768, 0.99],
                chroma: [1.07, 1.09, 1.11],
                shadows: [-0.004, 0., 0.007],
                lights: [0.; 3],
                grain: 0.014,
                radius: 1.05,
            },
            Self::Gold200V1 | Self::Gold200 => Profile {
                luma: COLOR_LUMA,
                tone: [0.018, 0.242, 0.538, 0.812, 0.986],
                chroma: [1.12, 1.07, 1.06],
                shadows: [0.002, 0.001, -0.002],
                lights: [0.026, 0.011, -0.023],
                grain: 0.024,
                radius: 1.30,
            },
            Self::UltramaxV1 | Self::Ultramax => Profile {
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
