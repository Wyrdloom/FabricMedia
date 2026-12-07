//! Sound written to this computer's ALSA (its `null` device, which plays nowhere). It needs ALSA (`libasound.so.2`),
//! and fails without it: an end-to-end test, run only on a developer's computer.
#![cfg(target_os = "linux")]

use fabric_audio::{AudioError, Format, Output};

/// Writing, a part frame left off, and draining work; a device that isn't there says so.
#[test]
fn sound_is_written_to_alsas_null_device() {
    let mut out = Output::open("null", Format { sample_rate: 48_000, channels: 2 }).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(out.format(), Format { sample_rate: 48_000, channels: 2 });
    let tone: Vec<f32> = (0..4_801).map(|i| (i as f32 * 0.05).sin() * 0.2).collect();
    out.write(&tone).unwrap();
    out.drain().unwrap();
    assert!(matches!(Output::open("no-such-device-for-fabric", Format { sample_rate: 48_000, channels: 2 }), Err(AudioError::Device(_))));
}
