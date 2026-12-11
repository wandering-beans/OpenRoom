//! Compatibility with the prototype's NumPy array entry point.
use super::{LinearRgb, NightMist};

/// # Safety
/// 'buffer' must point to width * height aligned, writable RGB triples for
/// the duration of the call. Each component is a native-endian f32.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn openroom_night_mist(
    buffer: *mut [f32; 3],
    width: usize,
    height: usize,
    strength: f32,
    point_sources: bool,
) -> bool {
    let Some(count) = width.checked_mul(height) else {
        return false;
    };
    if buffer.is_null()
        || count == 0
        || count > isize::MAX as usize / size_of::<[f32; 3]>()
        || !(0.0..=100.0).contains(&strength)
    {
        return false;
    }
    if strength == 0. {
        return true;
    }
    std::panic::catch_unwind(|| {
        let pixels = unsafe { std::slice::from_raw_parts_mut(buffer, count) };
        let src = LinearRgb::new(width, height, pixels.to_vec())?;
        let result = NightMist::prepare(&src, point_sources).at_strength(strength)?;
        pixels.copy_from_slice(result.pixels());
        Ok::<_, anyhow::Error>(())
    })
    .is_ok_and(|v| v.is_ok())
}
