//! Loudness normalization and volume curve.

/// Attenuation-only normalization: tracks louder than the reference (positive `loudness_db`)
/// are turned down by that amount; quieter tracks are left alone.
pub fn normalization_gain(loudness_db: Option<f32>) -> f32 {
    match loudness_db {
        Some(db) if db > 0.0 => 10f32.powf(-db / 20.0),
        _ => 1.0,
    }
}

/// Perceptual volume curve: slider position (0..=1) to linear gain.
pub fn volume_curve(v: f32) -> f32 {
    if v.is_nan() {
        return 0.0;
    }
    v.clamp(0.0, 1.0).powf(2.0)
}
