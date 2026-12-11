use flowy_audio::gain::{normalization_gain, volume_curve};

#[test]
fn normalization_only_attenuates() {
    assert!((normalization_gain(Some(6.0)) - 0.501).abs() < 0.001);
    assert_eq!(normalization_gain(Some(-3.0)), 1.0);
    assert_eq!(normalization_gain(Some(0.0)), 1.0);
    assert_eq!(normalization_gain(None), 1.0);
}

#[test]
fn volume_curve_is_squared_and_clamped() {
    assert_eq!(volume_curve(0.0), 0.0);
    assert_eq!(volume_curve(1.0), 1.0);
    assert!((volume_curve(0.5) - 0.25).abs() < 1e-6);
    assert_eq!(volume_curve(-1.0), 0.0);
    assert_eq!(volume_curve(2.0), 1.0);
}
