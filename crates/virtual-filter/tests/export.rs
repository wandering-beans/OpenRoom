use std::{fs, process::Command};

#[test]
fn exporting_to_a_hard_link_preserves_the_original_jpeg() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("original.jpg");
    let output = dir.path().join("export.png");
    image::RgbImage::from_pixel(8, 8, image::Rgb([120, 80, 100]))
        .save(&input)
        .unwrap();
    let original = fs::read(&input).unwrap();
    fs::hard_link(&input, &output).unwrap();
    let status = Command::new(env!("CARGO_BIN_EXE_openroom-virtual-filter"))
        .args([&input, &output])
        .args(["--strength", "0"])
        .status()
        .unwrap();
    assert!(status.success());
    assert_eq!(fs::read(input).unwrap(), original);
    assert_eq!(
        image::guess_format(&fs::read(output).unwrap()).unwrap(),
        image::ImageFormat::Png
    );
}
