use openroom_virtual_filter::{LinearRgb, NightMist};

// Selected linear RGBs from the approved NumPy render. Odd, non-square dimensions
// exercise resize alignment; the isolated glint and white panel use different lobes.
#[test]
fn reproduces_reference_core_and_wings_at_fractional_strength() {
    let (w, h) = (777, 101);
    let mut image = vec![[0.018, 0.025, 0.032]; w * h];
    for row in image.chunks_mut(w) {
        row[400..].fill([0.16, 0.19, 0.22]);
    }
    for row in image.chunks_mut(w).skip(14).take(51) {
        row[320..480].fill([1., 0.98, 0.93]);
    }
    image[66 * w + 101] = [1., 0.91, 0.81];
    let src = LinearRgb::new(w, h, image).unwrap();
    let coords = [66 * w + 101, 66 * w + 102, 38 * w + 301];
    let expected_photo = [
        [0.971927, 0.887145, 0.792705],
        [0.033391, 0.042688, 0.051916],
        [0.594420, 0.698725, 0.800788],
    ];
    let expected_optical = [
        [0.621398, 0.568863, 0.510183],
        [0.026514, 0.032735, 0.038867],
        [0.099410, 0.104716, 0.107574],
    ];
    for (estimate, expected) in [(true, expected_photo), (false, expected_optical)] {
        let filter = NightMist::prepare(&src, estimate);
        for strength in [0., 37.5, 100.] {
            let result = filter.at_strength(strength).unwrap();
            for (i, target) in coords.iter().copied().zip(expected) {
                for (c, full) in target.into_iter().enumerate() {
                    let original = src.pixels()[i][c];
                    let want = original + (full - original) * strength / 100.;
                    assert!((result.pixels()[i][c] - want).abs() < 0.00005);
                }
            }
        }
        assert!(filter.at_strength(f32::NAN).is_err());
    }
}

#[test]
fn uniform_dim_strip_retains_light_at_frame_edges() {
    for (w, h) in [(1, 1), (1, 73), (73, 1)] {
        let src = LinearRgb::new(w, h, vec![[0.18; 3]; w * h]).unwrap();
        let result = NightMist::prepare(&src, true).at_strength(100.).unwrap();
        for p in result.pixels() {
            assert!((p[0] - 0.18).abs() < 1e-6);
        }
    }
}
