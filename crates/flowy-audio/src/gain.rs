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

/// Android volume percentage expressed as 0..=2 (1 = 100%). The cubic lower
/// range gives finer quiet levels; the upper range adds at most +6.02 dB.
pub fn phone_volume_curve(value: f32) -> f32 {
    if value.is_nan() {
        return 0.0;
    }
    let value = value.clamp(0.0, 2.0);
    if value <= 1.0 { value.powi(3) } else { value }
}

/// Smoothly compress peaks above the knee instead of cutting them at full scale.
/// The signal is linear below the knee and approaches full scale asymptotically.
pub fn soft_limit(sample: f32) -> f32 {
    if !sample.is_finite() {
        return 0.0;
    }
    const KNEE: f32 = 0.85;
    let magnitude = sample.abs();
    if magnitude <= KNEE {
        return sample;
    }
    let excess = magnitude - KNEE;
    let headroom = 1.0 - KNEE;
    (KNEE + headroom * (excess / (excess + headroom))).copysign(sample)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phone_curve_is_monotone_bounded_and_fine_at_low_volume() {
        assert_eq!(phone_volume_curve(0.0), 0.0);
        assert_eq!(phone_volume_curve(1.0), 1.0);
        assert_eq!(phone_volume_curve(2.0), 2.0);
        assert_eq!(phone_volume_curve(f32::INFINITY), 2.0);
        assert_eq!(phone_volume_curve(f32::NEG_INFINITY), 0.0);
        assert_eq!(phone_volume_curve(f32::NAN), 0.0);
        assert!(phone_volume_curve(0.1) < volume_curve(0.1));
        let mut prev = 0.0;
        for i in 0..=2000 {
            let gain = phone_volume_curve(i as f32 / 1000.0);
            assert!(gain.is_finite() && gain >= prev && gain <= 2.0);
            prev = gain;
        }
    }

    #[test]
    fn soft_limiter_preserves_quiet_samples_and_protects_boosted_peaks() {
        assert_eq!(soft_limit(0.0), 0.0);
        assert_eq!(soft_limit(0.5), 0.5);
        assert_eq!(soft_limit(f32::NAN), 0.0);
        assert_eq!(soft_limit(f32::INFINITY), 0.0);
        assert_eq!(soft_limit(f32::NEG_INFINITY), 0.0);
        let mut prev = 0.0;
        for i in 0..=2000 {
            let input = i as f32 / 1000.0;
            let output = soft_limit(input);
            assert!(output.is_finite() && output >= prev && output < 1.0);
            assert_eq!(soft_limit(-input), -output);
            prev = output;
        }
        assert!(soft_limit(2.0) > soft_limit(1.0));
    }
}
