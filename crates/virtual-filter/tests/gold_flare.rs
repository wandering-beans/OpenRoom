use openroom_virtual_filter::{LinearRgb, VirtualFilter};

#[test]
fn white_reflections_make_a_warm_halo_at_fractional_strength() {
    let (w, h) = (360, 120);
    let mut pixels = vec![[0.012; 3]; w * h];
    for row in pixels.chunks_mut(w).skip(52).take(16) {
        row[82..98].fill([1.; 3]);
        row[262..278].fill([0.01, 0.02, 1.]);
    }
    let input = LinearRgb::new(w, h, pixels).unwrap();
    for point_sources in [false, true] {
        let filter = VirtualFilter::GoldFlare.prepare(&input, point_sources);
        let full = filter.at_strength(100.).unwrap();
        let half = filter.at_strength(50.).unwrap();
        let zero = filter.at_strength(0.).unwrap();
        assert_eq!(zero.pixels(), input.pixels());
        let halo = full.pixels()[60 * w + 100];
        assert!(halo[0] > halo[1] && halo[1] > halo[2] && halo[0] > 0.012);
        assert!(halo[0] > full.pixels()[60 * w + 125][0]);
        if point_sources {
            let red_lift = |x: usize| full.pixels()[60 * w + x][0] - 0.012;
            // A broad bright band gives way to a short, faint wing.
            assert!(red_lift(110) > 0.45 * red_lift(98));
            assert!(red_lift(160) < 0.01 * red_lift(98));
            assert!(full.pixels()[60 * w + 125][0] > 0.013);
        }
        assert!(full.pixels()[60 * w + 280][0] < halo[0]);
        for ((src, dst), mid) in input.pixels().iter().zip(full.pixels()).zip(half.pixels()) {
            for c in 0..3 {
                assert!((mid[c] - (src[c] + dst[c]) * 0.5).abs() < 1e-6);
                assert!(dst[c].is_finite());
            }
        }
    }
}

#[test]
fn extended_backlight_reaches_farther_than_a_small_reflection() {
    let (w, h) = (480, 180);
    let lift = |width: usize| {
        let mut pixels = vec![[0.02; 3]; w * h];
        for row in pixels.chunks_mut(w).skip(80 - width / 2).take(width) {
            row[200 - width..200].fill([1.0, 0.99, 0.83]);
        }
        let image = LinearRgb::new(w, h, pixels).unwrap();
        let result = VirtualFilter::GoldFlare
            .prepare(&image, true)
            .at_strength(100.)
            .unwrap();
        result.pixels()[80 * w + 245][1] - 0.02
    };
    let small = lift(8);
    let large = lift(48);
    assert!(
        small < 0.005 && large > 0.08,
        "small={small}, large={large}"
    );
}

#[test]
fn a_uniform_blue_field_does_not_create_a_gold_light_source() {
    let color = [0.10, 0.19, 0.41];
    let image = LinearRgb::new(48, 33, vec![color; 48 * 33]).unwrap();
    let result = VirtualFilter::GoldFlare
        .prepare(&image, true)
        .at_strength(100.)
        .unwrap();
    for p in result.pixels() {
        for c in 0..3 {
            assert!((p[c] - color[c]).abs() < 1e-6);
        }
    }
}

#[test]
fn distant_shadows_and_diffuse_midtones_keep_their_contrast() {
    let (w, h) = (640, 120);
    let mut pixels = vec![[0.012; 3]; w * h];
    for row in pixels.chunks_mut(w) {
        row[260..].fill([0.08, 0.14, 0.22]);
    }
    let render = |pixels: Vec<[f32; 3]>| {
        let source = LinearRgb::new(w, h, pixels).unwrap();
        VirtualFilter::GoldFlare
            .prepare(&source, true)
            .at_strength(100.)
            .unwrap()
    };
    let diffuse = render(pixels.clone());
    for (p, original) in diffuse.pixels().iter().zip(&pixels) {
        for c in 0..3 {
            assert!((p[c] - original[c]).abs() < 1e-6);
        }
    }

    for row in pixels.chunks_mut(w).skip(40).take(20) {
        row[45..65].fill([1.0, 0.98, 0.85]);
    }
    let lit = render(pixels.clone());
    let rim = 50 * w + 69;
    assert!(lit.pixels()[rim][0] > pixels[rim][0] + 0.04);
    for x in [69, 95, 125] {
        let i = 50 * w + x;
        let [r, g, b] = std::array::from_fn(|c| lit.pixels()[i][c] - pixels[i][c]);
        assert!(
            r > g && g > b && r < 1.35 * g,
            "near-neutral reflection at x={x}"
        );
    }
    // Check both sides of the distant dark / midtone boundary for a lifted black level.
    for x in [240, 259, 260, 280, 600] {
        let i = 50 * w + x;
        for c in 0..3 {
            assert!(
                (lit.pixels()[i][c] - pixels[i][c]).abs() < 1e-4,
                "x={x} channel={c} {} vs {}",
                lit.pixels()[i][c],
                pixels[i][c]
            );
        }
    }
}
