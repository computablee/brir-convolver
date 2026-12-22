// Times what the Swift version does to a BRIR whose rate isn't the output's. compare.sh builds it with that version's
// own BRIR.swift and WAV.swift; resample.rs is the same for the Rust versions.
//   Usage: resample path/to/brir.wav output-rate
import Foundation

@main
enum Main {
    static func main() throws {
        let args = CommandLine.arguments
        let set = try BRIRSet(wav: WAVFile(url: URL(fileURLWithPath: args[1])), order: .inputMajor, mapping: .standard)
        var energy = 0.0
        let times = (0..<5).map { _ -> Double in
            let t0 = DispatchTime.now().uptimeNanoseconds
            let out = set.resampled(to: Double(args[2])!)
            let ms = Double(DispatchTime.now().uptimeNanoseconds - t0) / 1e6
            energy = out.speakers.flatMap { [$0.left, $0.right] }.joined().reduce(0) { $0 + $1 * $1 }
            return ms
        }.sorted()
        // The energy shows that all versions computed the same.
        print(String(format: "%.2f ms, energy %.9f", times[2], energy))
    }
}
