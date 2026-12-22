// Times what a Rust version does to a BRIR whose rate isn't the output's; see resample.swift. compare.sh puts the
// `mod` lines for that version's own files in front of this.
//   Usage: resample path/to/brir.wav output-rate

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let rate: f64 = args[2].parse().unwrap();
    let wav = wav::WavFile::open(args[1].as_ref()).unwrap();
    let (order, mapping) = (brir::ChannelOrder::InputMajor, brir::SpeakerOrder::Standard);
    let set = brir::BrirSet::from_channels(wav.channels, wav.sample_rate, order, mapping).unwrap();
    let mut energy = 0.0;
    let mut times: Vec<f64> = (0..5)
        .map(|_| {
            let t0 = std::time::Instant::now();
            let out = set.resampled(rate);
            let ms = t0.elapsed().as_secs_f64() * 1e3;
            energy = out.speakers.iter().flat_map(|s| s.left.iter().chain(s.right.iter())).map(|v| v * v).sum::<f64>();
            ms
        })
        .collect();
    times.sort_by(f64::total_cmp);
    // The energy shows that all versions computed the same.
    println!("{:.2} ms, energy {energy:.9}", times[2]);
}
