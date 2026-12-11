//! Plays a sound file (WAV, FLAC, Ogg Vorbis or Opus, MP3, or the sound of an MP4, Matroska or WebM file) on this
//! computer's default output: `cargo run --example play -- <file>`.

fn main() {
    let Some(path) = std::env::args().nth(1) else {
        eprintln!("Give a sound file to play.");
        std::process::exit(2);
    };
    let result = std::fs::read(&path).map_err(|err| err.to_string()).and_then(|bytes| fabric_media::decode_audio(&bytes)).and_then(|audio| {
        let format = fabric_media::fabric_audio::Format { sample_rate: audio.sample_rate, channels: audio.channels };
        let mut out = fabric_media::fabric_audio::Output::open_default(format).map_err(|err| err.to_string())?;
        println!("Playing {path}: {} Hz, {} channels, {:.1} seconds.", audio.sample_rate, audio.channels, audio.samples.len() as f64 / f64::from(audio.channels) / f64::from(audio.sample_rate));
        out.write(&audio.samples).map_err(|err| err.to_string())?;
        out.drain().map_err(|err| err.to_string())
    });
    if let Err(err) = result {
        eprintln!("{err}");
        std::process::exit(1);
    }
}
