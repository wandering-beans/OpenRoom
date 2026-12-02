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

// Refinements of the v2 base curves, in master, red, green and blue order.
const ULTRAMAX_CURVES: [&[[f32; 2]]; 4] = [
    &[
        [0.0, 0.0],
        [0.062745, 0.082353],
        [0.219608, 0.25098],
        [0.501961, 0.501961],
        [0.784314, 0.760784],
        [0.937255, 0.921569],
        [1.0, 1.0],
    ],
    &[
        [0.0, 0.0],
        [0.219608, 0.219608],
        [0.392157, 0.392157],
        [0.529412, 0.529412],
        [0.647059, 0.643137],
        [0.745098, 0.731373],
        [0.831373, 0.803922],
        [0.909804, 0.882353],
        [0.964706, 0.947059],
        [1.0, 1.0],
    ],
    &[
        [0.0, 0.0],
        [0.219608, 0.219608],
        [0.392157, 0.392157],
        [0.529412, 0.529412],
        [0.647059, 0.647059],
        [0.745098, 0.74902],
        [0.831373, 0.839216],
        [0.909804, 0.917647],
        [0.964706, 0.970588],
        [1.0, 1.0],
    ],
    &[
        [0.0, 0.0],
        [0.219608, 0.219608],
        [0.392157, 0.392157],
        [0.529412, 0.529412],
        [0.647059, 0.647059],
        [0.745098, 0.74902],
        [0.831373, 0.847059],
        [0.909804, 0.933333],
        [0.964706, 0.984314],
        [1.0, 1.0],
    ],
];

const ULTRAMAX_MIXER: [[f32; 3]; 8] = [
    [5.0, -22.4, 0.0],
    [0.0, -20.0, 0.0],
    [0.0, -20.0, 0.0],
    [0.0, -20.0, 0.0],
    [0.0, -9.0, 0.0],
    [0.0, -6.0, 0.0],
    [0.0, -20.0, 0.0],
    [7.0, -36.0, 0.0],
];

const PORTRA_CURVES: [&[[f32; 2]]; 4] = [
    &[
    ],
    &[
        [0.0, 0.0],
        [0.062745, 0.062745],
        [0.219608, 0.218235],
        [0.501961, 0.499216],
        [0.784314, 0.782255],
        [0.937255, 0.936568],
        [1.0, 1.0],
    ],
    &[
        [0.0, 0.0],
        [0.062745, 0.063157],
        [0.219608, 0.221666],
        [0.501961, 0.504706],
        [0.784314, 0.786372],
        [0.937255, 0.937941],
        [1.0, 1.0],
    ],
    &[
    ],
];

const PORTRA_MIXER: [[f32; 3]; 8] = [
    [8.0, -8.0, 0.0],
    [0.0, 0.0, 0.0],
    [0.0, 0.0, 0.0],
    [0.0, 0.0, 0.0],
    [0.0, 0.0, 0.0],
    [0.0, 0.0, 0.0],
    [0.0, 0.0, 0.0],
    [5.0, -26.0, 0.0],
];

const VELVIA_SHADOW_CURVE: &[[f32; 2]] = &[
    [0. / 255., 0. / 255.],
    [5. / 255., 8. / 255.],
    [11. / 255., 17. / 255.],
    [22. / 255., 30. / 255.],
    [40. / 255., 50. / 255.],
    [63. / 255., 71. / 255.],
    [91. / 255., 96. / 255.],
    [122. / 255., 123. / 255.],
    [150. / 255., 150. / 255.],
    [197. / 255., 197. / 255.],
    [255. / 255., 255. / 255.],
];

impl FilmLook {
    pub(crate) fn refinement(self, channel: usize) -> Option<&'static [[f32; 2]]> {
        let points = match self {
            Self::Ultramax => ULTRAMAX_CURVES[channel],
            Self::Portra => PORTRA_CURVES[channel],
            Self::Velvia if channel == 0 => VELVIA_SHADOW_CURVE,
            _ => return None,
        };
        (!points.is_empty()).then_some(points)
    }

    pub(crate) fn mixer(self, mut user: [[f32; 3]; 8]) -> [[f32; 3]; 8] {
        let mixer = match self {
            Self::Ultramax => ULTRAMAX_MIXER,
            Self::Portra => PORTRA_MIXER,
            _ => return user,
        };
        {
            for (band, [hue, saturation, _]) in user.iter_mut().zip(mixer) {
                band[0] += hue;
                band[1] = saturation + band[1] * (1. + saturation / 100.);
            }
        }
        user
    }

    // Master, red, green and blue use the same point-curve stage as the comparison recipes.
    pub(crate) fn curve_points(self, channel: usize) -> Option<[[f32; 2]; 7]> {
        let output = match (self, channel) {
            (Self::Pro400H, 0) => [0.019608, 0.086275, 0.247059, 0.521569, 0.792157, 0.929412, 0.984314],
            (Self::Pro400H, 1) => [0.0, 0.058824, 0.207843, 0.486275, 0.776471, 0.937255, 1.0],
            (Self::Pro400H, 2) => [0.003922, 0.07451, 0.235294, 0.517647, 0.792157, 0.937255, 1.0],
            (Self::Pro400H, 3) => [0.007843, 0.078431, 0.239216, 0.509804, 0.784314, 0.933333, 0.996078],
            (Self::PortraV2 | Self::Portra, 0) => [0.007843, 0.058824, 0.196078, 0.513725, 0.792157, 0.917647, 0.968627],
            (Self::PortraV2 | Self::Portra, 1) => [0.003922, 0.07451, 0.235294, 0.529412, 0.807843, 0.952941, 1.0],
            (Self::PortraV2 | Self::Portra, 2) => [0.0, 0.062745, 0.22353, 0.509804, 0.792157, 0.941177, 1.0],
            (Self::PortraV2 | Self::Portra, 3) => [0.015686, 0.078431, 0.223529, 0.482353, 0.74902, 0.909804, 0.984314],
            (Self::TriX, 0) => [0.0, 0.031373, 0.160784, 0.482353, 0.827451, 0.956863, 1.0],
            (Self::TriXV2, 0) => [0.003922, 0.066667, 0.219608, 0.482353, 0.827451, 0.956863, 1.0],
            (Self::VelviaV2 | Self::Velvia, 0) => [0.0, 0.047059, 0.196078, 0.501961, 0.8, 0.941176, 0.992157],
            (Self::VelviaV2 | Self::Velvia, 1) => [0.0, 0.058824, 0.211765, 0.501961, 0.796078, 0.941176, 1.0],
            (Self::VelviaV2 | Self::Velvia, 2) => [0.0, 0.054902, 0.211765, 0.517647, 0.796078, 0.937255, 0.992157],
            (Self::VelviaV2 | Self::Velvia, 3) => [0.0, 0.066667, 0.231373, 0.521569, 0.8, 0.937255, 0.992157],
            (Self::Provia, 0) => [0.0, 0.054902, 0.211765, 0.505882, 0.796078, 0.937255, 0.992157],
            (Self::Provia, 2) => [0.0, 0.062745, 0.223529, 0.505882, 0.784314, 0.937255, 1.0],
            (Self::Provia, 3) => [0.0, 0.066667, 0.227451, 0.509804, 0.784314, 0.937255, 1.0],
            (Self::UltramaxV2 | Self::Ultramax, 0) => [0.007843, 0.05098, 0.188235, 0.517647, 0.819608, 0.941176, 0.984314],
            (Self::UltramaxV2 | Self::Ultramax, 1) => [0.0, 0.05098, 0.203922, 0.529412, 0.831373, 0.956863, 1.0],
            (Self::UltramaxV2 | Self::Ultramax, 2) => [0.0, 0.062745, 0.223529, 0.505882, 0.788235, 0.937255, 1.0],
            (Self::UltramaxV2 | Self::Ultramax, 3) => [0.011765, 0.090196, 0.258824, 0.505882, 0.741176, 0.905882, 0.984314],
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
            Self::PortraV1 | Self::PortraV2 | Self::Portra => Profile {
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
            Self::VelviaV1 | Self::VelviaV2 | Self::Velvia => Profile {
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
            Self::UltramaxV1 | Self::UltramaxV2 | Self::Ultramax => Profile {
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
