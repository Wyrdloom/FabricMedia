//! Fabric Media's end-to-end tests, in `tests/`: what the crates' own tests check against stand-ins, checked against
//! this computer's own decoders and sound devices. They need the whole environment (on Linux, FFmpeg's libavcodec and
//! ALSA; on Windows, Media Foundation; on macOS, VideoToolbox and AudioToolbox) and fail where it's missing. They run
//! on a developer's computer (`PowerShell/Publish.ps1`), never in CI; `cargo test` in the workspace leaves them out
//! (they aren't a default member), and `cargo test -p fabric_media_e2e` runs them.

/// A file the end-to-end tests read: one of `fabric_system_codecs`'s test fixtures.
pub fn fixture(name: &str) -> Vec<u8> {
    let path = format!("{}/../FabricSystemCodecs/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"));
    std::fs::read(&path).unwrap_or_else(|e| panic!("{path}: {e}"))
}

/// A fixture of little-endian `f32`s.
pub fn f32s(name: &str) -> Vec<f32> {
    fixture(name).as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)).collect()
}

#[cfg(test)]
mod tests {
    #[test]
    fn fixtures_are_read_as_little_endian_floats() {
        let reference = super::f32s("aac.f32");
        assert_eq!(reference.len() * 4, super::fixture("aac.f32").len());
    }
}
