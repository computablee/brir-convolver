//! `BRIRConvolver --diagnose [output device name]` — checks the installed surround device directly:
//! its properties, which apps play into it, a loopback round trip (a quiet tone written to its output must
//! come back on its input), and optionally the full capture → convolver → output path.

use crate::brir::join;
use crate::ca::{self, buffers, ObjectId, GLOBAL, INPUT, OUTPUT};
use crate::pipeline::{create_aggregate, describe, AGGREGATE_UID_PREFIX};
use crate::virtual_device;
use block2::RcBlock;
use objc2_core_audio::*;
use objc2_core_audio_types::{AudioBuffer, AudioBufferList, AudioTimeStamp};
use objc2_foundation::{NSArray, NSNumber, NSString, NSUUID};
use std::f64::consts::PI;
use std::process::Command;
use std::ptr::NonNull;
use std::sync::{Arc, Mutex};
use std::thread::sleep;
use std::time::Duration;

fn or_na<T: ToString>(v: Option<T>) -> String {
    v.map_or("n/a".into(), |v| v.to_string())
}
fn pause(ms: u64) {
    sleep(Duration::from_millis(ms))
}

/// The samples of one buffer, interleaved. Empty if Core Audio supplied no data.
///
/// # Safety
/// Only for buffers passed to the current IO callback, and only one slice per buffer at a time.
#[allow(clippy::mut_from_ref)]
unsafe fn samples(b: &AudioBuffer) -> &mut [f32] {
    if b.mData.is_null() || b.mNumberChannels == 0 {
        return &mut [];
    }
    // SAFETY: per the contract.
    unsafe { std::slice::from_raw_parts_mut(b.mData.cast(), b.mDataByteSize as usize / 4) }
}

/// An IO block running on a device until dropped. The handler gets the input and output buffers and the sample
/// times of each.
struct Io {
    dev: ObjectId,
    id: AudioDeviceIOProcID,
    start_status: i32,
}
impl Io {
    fn start(
        dev: ObjectId,
        handler: impl Fn(&[AudioBuffer], &[AudioBuffer], f64, f64) + 'static,
    ) -> Result<Io, i32> {
        type Time = NonNull<AudioTimeStamp>;
        type List = NonNull<AudioBufferList>;
        // SAFETY: Core Audio calls the block with valid lists and times, and copies the block itself.
        unsafe {
            let block: RcBlock<dyn Fn(Time, List, Time, List, Time)> =
                RcBlock::new(move |_, input: List, in_time: Time, output: List, out_time: Time| {
                    let times = (in_time.as_ref().mSampleTime, out_time.as_ref().mSampleTime);
                    handler(buffers(input.as_ptr()), buffers(output.as_ptr()), times.0, times.1)
                });
            let mut id: AudioDeviceIOProcID = None;
            let st = AudioDeviceCreateIOProcIDWithBlock(NonNull::from(&mut id), dev, None, RcBlock::as_ptr(&block));
            if st != 0 || id.is_none() {
                return Err(st);
            }
            Ok(Io { dev, id, start_status: AudioDeviceStart(dev, id) })
        }
    }
}
impl Drop for Io {
    fn drop(&mut self) {
        // SAFETY: created in `start`.
        unsafe {
            AudioDeviceStop(self.dev, self.id);
            AudioDeviceDestroyIOProcID(self.dev, self.id);
        }
    }
}

fn silence(outs: &[AudioBuffer]) {
    for b in outs {
        // SAFETY: the current callback's buffers.
        unsafe { samples(b) }.fill(0.0);
    }
}

#[derive(Default)]
struct Stats {
    callbacks: usize,
    in_frames: usize,
    in_peak: Vec<f32>,
    in_nan: usize,
    in_channels: usize,
    out_channels: usize,
    phase: f64,
    first: Option<(f64, f64)>,
}

pub fn run(args: &[String]) -> bool {
    println!("=== BRIR Convolver diagnostics ===");
    let def = ca::default_output_device();
    println!(
        "Default output: {} [{}]",
        def.and_then(ca::device_name).unwrap_or("none".into()),
        def.and_then(ca::device_uid).unwrap_or("-".into())
    );
    let Some(dev) = virtual_device::device_id() else {
        println!("Surround device: NOT LOADED by Core Audio (not installed, or coreaudiod rejected it).");
        return false;
    };
    println!(
        "Surround device id {dev}: rate {} Hz, in {} ch, out {} ch, running {}, runningSomewhere {}, buffer {}",
        ca::rate_text(Some(dev), "n/a"),
        ca::channel_count(dev, INPUT),
        ca::channel_count(dev, OUTPUT),
        or_na(ca::get_u32(dev, kAudioDevicePropertyDeviceIsRunning, GLOBAL)),
        or_na(ca::get_u32(dev, kAudioDevicePropertyDeviceIsRunningSomewhere, GLOBAL)),
        or_na(ca::buffer_frame_size(dev))
    );
    let labels = ca::speaker_labels(dev).unwrap_or_default();
    println!("Layout labels: {}", join(labels.iter().map(u32::to_string), " "));
    for (scope, side) in [(OUTPUT, "output"), (INPUT, "input")] {
        for s in ca::get_ids(dev, kAudioDevicePropertyStreams, scope) {
            if let Some(f) = ca::get(s, kAudioStreamPropertyVirtualFormat, GLOBAL, ca::NO_FORMAT) {
                println!(
                    "  {side} stream {s}: {} Hz, {} ch, {}-bit, flags 0x{:x}, active {}",
                    f.mSampleRate as i64,
                    f.mChannelsPerFrame,
                    f.mBitsPerChannel,
                    f.mFormatFlags,
                    or_na(ca::get_u32(s, kAudioStreamPropertyIsActive, GLOBAL))
                );
            }
        }
    }
    for c in ca::get_ids(dev, kAudioObjectPropertyControlList, GLOBAL) {
        if let Some(v) = ca::get(c, kAudioLevelControlPropertyScalarValue, GLOBAL, -1f32) {
            println!("  volume control {c}: scalar {v:?}");
        }
        if let Some(m) = ca::get_u32(c, kAudioBooleanControlPropertyValue, GLOBAL) {
            println!("  mute control {c}: {m}");
        }
    }

    println!("Apps playing (output devices):");
    for p in ca::process_objects() {
        let outs = ca::process_output_devices(p.object_id);
        let running = ca::process_is_playing(p.object_id) as u32;
        if outs.is_empty() && running == 0 {
            continue;
        }
        let names: Vec<String> = outs.iter().map(|d| ca::device_name(*d).unwrap_or(d.to_string())).collect();
        println!("  {}: running output {running}, devices {names:?}", p.display_name());
    }

    // Loopback round trip on the surround device alone (no aggregate).
    println!(
        "Loopback test: writing a −20 dBFS 1 kHz tone to the surround device's L/R and reading its input for 2 s…"
    );
    let rate = ca::nominal_sample_rate(dev).unwrap_or(48000.0);
    let stats = Arc::new(Mutex::new(Stats { in_peak: vec![0.0; 64], ..Default::default() }));
    let shared = stats.clone();
    let io = Io::start(dev, move |ins, outs, in_time, out_time| {
        let mut st = shared.lock().unwrap();
        st.callbacks += 1;
        st.first.get_or_insert((in_time, out_time));
        let mut ch = 0;
        for b in ins {
            let n = b.mNumberChannels as usize;
            // SAFETY: the current callback's buffer.
            for frame in unsafe { samples(b) }.chunks_exact(n.max(1)) {
                st.in_frames += 1;
                for (c, v) in frame.iter().enumerate() {
                    if !v.is_finite() {
                        st.in_nan += 1;
                    } else if let Some(pk) = st.in_peak.get_mut(ch + c) {
                        *pk = pk.max(v.abs());
                    }
                }
            }
            ch += n;
        }
        st.in_channels = ch;
        let mut ch = 0;
        for b in outs {
            let n = b.mNumberChannels as usize;
            let mut phase = st.phase;
            // SAFETY: the current callback's buffer.
            for frame in unsafe { samples(b) }.chunks_exact_mut(n.max(1)) {
                let s = (0.1 * phase.sin()) as f32;
                phase += 2.0 * PI * 1000.0 / rate;
                for (c, v) in frame.iter_mut().enumerate() {
                    *v = if ch + c < 2 { s } else { 0.0 };
                }
            }
            if ch == 0 {
                st.phase = phase % (2.0 * PI);
            }
            ch += n;
        }
        st.out_channels = ch;
    });
    let start_status = match io {
        Ok(io) => {
            pause(2000);
            io.start_status
        }
        Err(st) => {
            println!("  FAIL creating IOProc: {st}");
            return false;
        }
    };
    let st = stats.lock().unwrap();
    let first = st.first.unwrap_or((-1.0, -1.0));
    println!(
        "  start status {start_status}, callbacks {}, input frames {}, in/out channels {}/{}, first input/output sample time {:?}/{:?}",
        st.callbacks, st.in_frames, st.in_channels, st.out_channels, first.0, first.1
    );
    let peaks = st.in_peak[..st.in_channels.min(12)].iter().map(|p| format!("{p:.3}"));
    println!("  input peaks per channel: {}, non-finite samples {}", join(peaks, " "), st.in_nan);
    let ok = st.callbacks > 10 && st.in_nan == 0 && st.in_peak[0] > 0.05 && st.in_peak[0] < 0.2;
    println!(
        "{}",
        if ok {
            "[PASS] loopback round trip works"
        } else {
            "[FAIL] loopback round trip (expected ≈0.100 on channels 1–2, no non-finite samples)"
        }
    );

    // Another process plays into the device; does its audio reach the input? Once with this client only
    // reading, once with it also writing silence to the output (as BRIR Convolver's capture aggregate does).
    let a = other_client_test(dev, false);
    if a > 0.01 {
        println!("[PASS] audio from another app reaches the input (peak {a:.3})");
    } else {
        println!("[FAIL] audio from another app did NOT reach the input (peak {a:.4})");
    }
    let b = other_client_test(dev, true);
    if b > 0.01 {
        println!("[PASS] …also while this client writes silence to the output (peak {b:.3})");
    } else {
        println!("[FAIL] …a client writing silence to the output wipes other apps' audio (peak {b:.4})");
    }

    // Recreate the app's capture aggregate in a few configurations and see which carry another app's audio.
    let wanted = args.iter().skip_while(|a| *a != "--diagnose").nth(1).map(|s| s.to_lowercase());
    let out_dev = ca::output_devices().into_iter().find(|d| {
        let name = d.name.to_lowercase();
        d.uid != virtual_device::UID && wanted.as_ref().map_or(!name.contains("graphworks"), |w| name.contains(w))
    });
    let mut agg_ok = true;
    match out_dev {
        Some(o) => {
            println!(
                "Aggregate tests with output {} [{}] (pass a name after --diagnose to pick another):",
                o.name, o.uid
            );
            let cases = [
                ("E70-style main + surround, drift on (current app)", true, true),
                ("main + surround, drift off", true, false),
                ("surround as main + output, drift on", false, true),
            ];
            for (i, (label, main_is_output, drift)) in cases.into_iter().enumerate() {
                let (peak, callbacks, running) = aggregate_test(&o.uid, dev, main_is_output, drift);
                let pass = peak > 0.01;
                println!(
                    "  {} {label}: input peak {peak:.3}, callbacks {callbacks}, surround driver running during test: {running}",
                    if pass { "[PASS]" } else { "[FAIL]" }
                );
                if i == 0 {
                    agg_ok = pass;
                }
            }
        }
        None => println!("Aggregate tests skipped: no other output device found."),
    }
    ok && a > 0.01 && b > 0.01 && agg_ok
}

fn say(dev: ObjectId) -> std::io::Result<()> {
    Command::new("/usr/bin/say").args(["-a", &dev.to_string(), "testing one two three"]).status().map(|_| ())
}

/// Returns the peak heard from the surround device, the number of callbacks, and the driver's running state.
fn aggregate_test(output: &str, dev: ObjectId, main_is_output: bool, drift: bool) -> (f32, usize, String) {
    let (output, surround) = (NSString::from_str(output), NSString::from_str(virtual_device::UID));
    let (main, other) = if main_is_output { (&output, &surround) } else { (&surround, &output) };
    let drift = NSNumber::new_bool(drift);
    let main_sub = describe(&[(kAudioSubDeviceUIDKey, main)]);
    let other_sub = describe(&[(kAudioSubDeviceUIDKey, other), (kAudioSubDeviceDriftCompensationKey, &drift)]);
    let dict = describe(&[
        (kAudioAggregateDeviceNameKey, &NSString::from_str("BRIR Convolver Diagnose")),
        (
            kAudioAggregateDeviceUIDKey,
            &NSString::from_str(&format!("{AGGREGATE_UID_PREFIX}.diag.{}", NSUUID::new().UUIDString())),
        ),
        (kAudioAggregateDeviceMainSubDeviceKey, main),
        (kAudioAggregateDeviceIsPrivateKey, &NSNumber::new_bool(true)),
        (kAudioAggregateDeviceIsStackedKey, &NSNumber::new_bool(false)),
        (kAudioAggregateDeviceSubDeviceListKey, &NSArray::from_slice(&[&*main_sub, &*other_sub])),
    ]);
    let agg = match create_aggregate(&dict) {
        Ok(a) => a,
        Err(st) => return (-1.0, 0, format!("aggregate failed {st}")),
    };
    pause(300);
    let want = ca::channel_count(dev, INPUT);
    let stats = Arc::new(Mutex::new((0f32, 0usize, 0usize))); // peak, callbacks, input channels
    let shared = stats.clone();
    let io = Io::start(agg, move |ins, outs, _, _| {
        let mut st = shared.lock().unwrap();
        st.1 += 1;
        st.2 = ins.iter().map(|b| b.mNumberChannels as usize).sum();
        // The surround device's channels: last `want` when the output is main, first `want` otherwise.
        let lo = if main_is_output { st.2.saturating_sub(want) } else { 0 };
        let mut g = 0;
        for b in ins {
            let n = b.mNumberChannels as usize;
            // SAFETY: the current callback's buffer.
            for frame in unsafe { samples(b) }.chunks_exact(n.max(1)) {
                for (c, v) in frame.iter().enumerate() {
                    if (lo..lo + want).contains(&(g + c)) && v.is_finite() {
                        st.0 = st.0.max(v.abs());
                    }
                }
            }
            g += n;
        }
        silence(outs);
    });
    let result = if let Ok(io) = io {
        pause(400);
        // Before anything else plays into it: has the aggregate started the surround device's driver?
        let running = or_na(ca::get_u32(dev, kAudioDevicePropertyDeviceIsRunning, GLOBAL));
        let _ = say(dev);
        pause(300);
        drop(io);
        let st = stats.lock().unwrap();
        (st.0, st.1, format!("{running} (aggregate in channels {})", st.2))
    } else {
        (-1.0, 0, "no IOProc".into())
    };
    // SAFETY: created above.
    unsafe { AudioHardwareDestroyAggregateDevice(agg) };
    result
}

/// Speak a phrase into the device from a separate process (`say -a`) while reading the device's input.
fn other_client_test(dev: ObjectId, write_silence: bool) -> f32 {
    let peak = Arc::new(Mutex::new(0f32));
    let shared = peak.clone();
    let io = Io::start(dev, move |ins, outs, _, _| {
        let mut pk = shared.lock().unwrap();
        for b in ins {
            // All channels: `say` is mono → centre.
            // SAFETY: the current callback's buffer.
            for v in unsafe { samples(b) }.iter().filter(|v| v.is_finite()) {
                *pk = pk.max(v.abs());
            }
        }
        if write_silence {
            silence(outs);
        }
    });
    let io = match io {
        Ok(io) => io,
        Err(st) => {
            println!("  IOProc failed: {st}");
            return -1.0;
        }
    };
    println!(
        "  {}: `say -a {dev}` into the surround device…",
        if write_silence { "reading + writing silence" } else { "reading only" }
    );
    if let Err(e) = say(dev) {
        println!("  couldn't run say: {e}");
    }
    pause(300);
    drop(io);
    let pk = *peak.lock().unwrap();
    pk
}
