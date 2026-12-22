# BRIR Convolver

A native macOS app (Apple silicon, macOS 14.4+) that applies a BRIR to **all system audio** and plays the
result to any output device. It takes true-stereo, HeSuVi 14-channel and ASH Toolset 16-channel BRIRs, or a folder
of ASH Toolset directional BRIRs (7.1.4 with height speakers). It virtualises the speaker setup with its own
built-in surround audio device (see [Surround](#surround)). It can also run alongside a system-wide EQ app such as
GraphWorks EQ, with the EQ applied after the BRIR (see [Using it with GraphWorks EQ](#using-it-with-graphworks-eq)).

![The BRIR Convolver while running](Screenshots/brir-convolver.gif)

## Signal flow

```
Every app ──▶ [Core Audio process tap: originals muted] ──▶ BRIR Convolver ──▶ Output device
                                                            (64-bit FFT convolution)   (headphones / DAC)
```

There's no extra driver. The app uses Apple's process-tap API to capture the system mix and mute the
originals, so you don't get a dry signal plus a convolved one at the same time. It never taps its own
output, so its audio can't loop back into the chain.

## Setup

1. Double-click `Build and Test.command`. It builds the app, runs the self-test and installs it to
   `/Applications`. You need [Rust](https://rustup.rs) and the Command Line Tools (`xcode-select --install`).
2. Open **BRIR Convolver**, drop a BRIR WAV onto the window (a 4-channel true-stereo, 14-channel HeSuVi or
   16-channel file exported from ASH Toolset), and turn on the *Convolution* switch at the top left.
3. The first time, macOS asks for **System Audio Recording** permission. Allow it. If you dismissed the
   prompt, go to System Settings → Privacy & Security → Screen & System Audio Recording →
   *System Audio Recording Only* and enable BRIR Convolver. Each rebuild changes the ad-hoc signature,
   so you may need to allow it again after rebuilding.
4. At the bottom of the window, keep *Output* on *System default output* to follow whatever macOS is set to, or
   pick a device.

![The main window, convolving a true-stereo BRIR into GraphWorks EQ](Screenshots/main-window.png)

The window shows what you use all the time:
- **Across the top:** the *Convolution* switch, the loaded BRIR with *Choose…*, and *Hold for A/B* and *Bypass*
  for hearing the audio without the BRIR.
- **In the middle:** the [analysis](#brir-analysis) of the BRIR. Beside it are the input and output levels (hold
  an input channel to hear only that channel) and the adaptive preamp, with *Reset* to bring it back to 0 dB.
- **Below:** the *Input* and *Output* devices, *Head Tracking…* and *Test Speakers*.

Every button also has a command in the *File* or *Audio* menu. The headphone icon in the menu bar has quick
enable/bypass controls. Closing the window takes the app out of the Dock, but it keeps running behind that icon:
*Open BRIR Convolver* there brings the window back, and *Quit* ends the app.

Everything that is set up once is in **Settings** (⌘,), in four panes: *Audio*, *Head Tracking*, *Advanced* and
*Diagnostics*.

![The Audio pane of Settings](Screenshots/settings.png)

The line at the bottom of the window shows live performance figures, and *Details…* opens Settings → *Diagnostics*
with the full breakdown:
- **Added delay** is the latency this app adds: Core Audio capture→output (measured from HAL timestamps)
  plus the convolver partition. The output device's own reported latency is shown separately, because
  it applies with or without this app.
- **DSP** is the compute time per audio callback (average and recent peak) against the callback's deadline.
- **Load** is that average as a share of the deadline.

## Using it with GraphWorks EQ

Running alongside GraphWorks EQ is supported, so you can keep using it for headphone EQ. Leave
GraphWorks EQ set as the macOS output, outputting to your DAC as usual, and keep BRIR Convolver's output
on *System default output* (or pick the GraphWorks EQ device explicitly):

```
Every app ──▶ [process tap] ──▶ BRIR Convolver ──▶ GraphWorks EQ virtual device
                                                              │
                                                  GraphWorks EQ app (headphone EQ)
                                                              │
                                                              ▼
                                                    Your DAC / headphones
```

The BRIR (virtual speakers + room) comes first and the headphone EQ comes last, which is the correct
order: the EQ corrects the headphone itself, so it should apply to whatever reaches the headphone.

BRIR Convolver never taps GraphWorks EQ: any audio process whose bundle ID or executable path contains
`graphworks` or `gweq` is excluded automatically, so GraphWorks EQ's own output doesn't loop back into
the chain. Other EQ apps that work through their own virtual output device should chain the same way
(only GraphWorks EQ has been tested): add their bundle IDs under Settings → *Advanced* → *Also never tap*.

## Surround

### The BRIR Convolver Surround device

The app ships with **BRIR Convolver Surround**, a 12-channel (7.1.4) virtual audio device. Apps only send
surround to a device that offers multichannel output; the stereo system tap only ever receives a stereo mix.

1. In Settings → *Audio*, under *Surround device*, click **Install…**. macOS asks for your password once; the device is copied to
   `/Library/Audio/Plug-Ins/HAL` and Core Audio restarts (all audio drops out for a moment). You can also run
   `sudo Driver/install.sh` (and `sudo Driver/uninstall.sh`) after `./build.sh`.
2. Load a surround BRIR (HeSuVi, 16-channel or a directional folder) and enable convolution.
3. Allow **Microphone** access when macOS asks. Reading the surround device's input counts as microphone access
   (no microphone is used). Without it macOS silently delivers silence. If you dismissed the prompt, enable
   BRIR Convolver under System Settings → Privacy & Security → Microphone. As with System Audio Recording, a
   rebuild may need the permission granted again.

While a surround BRIR is loaded, the app makes the surround device the macOS output, captures from it and
plays the convolved result to the output it replaced:

```
Every app ──▶ BRIR Convolver Surround (7.1.4) ──▶ BRIR Convolver ──▶ GraphWorks EQ ──▶ DAC
```

Loading a stereo BRIR, turning convolution off or quitting puts the previous macOS output back.

- **Changing the output.** While surround is active, picking another output in macOS (or plugging in headphones
  that take over) sends the *convolved* audio there; the surround device stays the macOS output.
- **Volume keys** control the surround device's volume, which is applied before the convolver.
- **Channel layout.** The device reports a 7.1.4 layout, so there is nothing to set up in Audio MIDI Setup.
  Stereo sources play through FL/FR, 7.1 sources through the 7.1 bed, and 7.1.4 (Atmos rendered by the playing
  app) through all twelve channels.
- **GraphWorks EQ** keeps working: it stays the convolver's output. Set **GraphWorks EQ's own output to your DAC,
  not System Default.** Otherwise it would play into the surround device once that becomes the default, feeding
  the convolved audio back into itself. The app watches for this: if GraphWorks EQ (or anything under
  *Also never tap*) plays into the surround device, surround is paused, the previous output is restored, and a
  message explains why. Surround also pauses if another app keeps forcing itself back as the macOS output.
- Uncheck *Use the BRIR Convolver Surround device* to keep the stereo tap (or another capture device) with a
  surround BRIR.

The device is written from scratch against Apple's AudioServerPlugIn API (`Driver/`). `./build.sh --test` loads
it in-process and checks its properties, clock, loopback, volume and mute before you install it.

### Other capture devices

Any multichannel loopback device also works as *Capture* (for example BlackHole set to 7.1 in Audio MIDI Setup
and made the macOS output). Set *Output* to your DAC or GraphWorks EQ, not the system default. *Channel layout*
defaults to the device's speaker configuration; if it doesn't report one, the standard order
L R C LFE Ls Rs Lrs Rrs (Ltf Rtf Ltr Rtr) is used, or you can pick an order by hand.

### Routing details

- **LFE** is played through the BRIR's LFE speaker, or through the centre speaker when the LFE BRIR is just a copy
  of the centre one (as ASH exports it). *LFE level* sets its gain (0 dB by default; some players expect +10 dB at
  playback) or turns it off.
- **Missing speakers:** if the BRIR lacks a speaker the input has, its channel folds onto the nearest available
  speakers at −3 dB (heights fold onto the speakers below them).
- **16-channel files:** ASH lets you choose the speaker order at export. Pick the same order under
  *16-channel speaker order*.

### Directional BRIR folders (heights / Dolby Atmos)

Export ASH Toolset's *directional* BRIRs (a folder of stereo `BRIR_E<elevation>_A<azimuth>.wav` files), then drop
the folder on the window or pick it with *Choose…*. Each virtual speaker uses the exported direction
nearest its position. The defaults are FL/FR ±30°, centre 0°, sides ±90°, backs ±135° and tops at 45° up, ±45° and
±135°. Change any of them in Settings → *Audio* → *Speaker positions*. Heights are included when the folder has directions at least
20° up. Export at a spatial resolution that includes elevations around 45°.

Dolby Atmos reaches the convolver as the 7.1.4 bed the playing app renders; individual objects aren't available
to other apps. Whether an app renders heights at all varies (Apple's apps have been inconsistent about using more
than 5.1).

### Head tracking (webcam)

With a directional folder loaded, turn on *Head tracking (webcam)* to keep the virtual speakers fixed in the room as
you turn your head. It's off by default, and the camera permission prompt appears only the first time you turn it on.
If access is later lost (for example after rebuilding the app, which changes its ad-hoc signature), the app turns
head tracking off at launch and tells you; it never prompts at launch.

- **Tracking** uses Apple's frameworks only: AVFoundation captures from the camera you pick, and Vision's face
  detection (`VNDetectFaceRectanglesRequest`, revision 3) reports the face's yaw and pitch for every frame, 15 to 30 times a second.
  Head tilt (roll) is ignored. The app does no image processing of its own, and video is never stored. The angles are
  smoothed while your head is still, and hardly at all while it moves, where smoothing would be heard as delay.
- **Straight ahead** is set the first time, and again whenever you pick another camera: look forward, wait through a
  3-second countdown, and hold still until the chime. Then move your whole body to the left and to the right without
  turning your head, until the second chime. After that, press *Recenter* at any time to make wherever you're looking
  straight ahead, or *Set up again…* to repeat both steps.
- **Moving isn't turning.** Vision measures how far your face is turned away from the camera, so just moving sideways
  reads as a turn, and a real turn reads too large, because your face swings out to the side as your neck turns. The
  app notes where in the picture your face was when you looked straight ahead, and corrects for how far it has moved
  since. How much a movement counts for depends on the camera's lens, which macOS doesn't tell; that is what the
  second step measures. Center Stage is turned off for this app, because it moves the picture along with you.
- **Angles** are Vision's change from straight ahead. Apple documents pitch as positive when
  nodding down and yaw as positive counterclockwise, which is taken to mean turning left. If your camera reports a
  direction backwards in the live readout, turn on *Reverse left/right* or *Reverse up/down*.
- **Mapping:** each speaker's position is rotated opposite to your head (yaw, then pitch) and snapped to the nearest
  exported direction, with 2° of hysteresis so a head held on a boundary doesn't flip between files. With your head
  turned 90° left, the side-left speaker plays the A0° BRIR. The finer the folder's spatial resolution, the smoother
  the movement: export at ASH Toolset's *High*, which has a direction every 5°. *Low* has gaps of 15° to the sides. *Direction rounding* changes how the measured direction picks a file. *Round to nearest* is the
  default. *Round towards front* takes the closest file that's no further from straight ahead on each axis: with files
  at A0° and A5°, 0–4.99° uses A0° and 5–9.99° uses A5°. *Round away from front* does the opposite. Both modes round
  azimuth and elevation, with the same 2° hysteresis.
- **Switching** is click-free. The new BRIR is loaded off the audio thread (resampled if the folder's rate differs
  from the device's) and crossfaded over about 20 ms on the same input. After the fade the output is exactly the input
  convolved with the new BRIR. Recently used directions are cached.
- **Delay:** the sound follows a turn after the camera's own delay (written to the log), the face detection (about
  13 ms), and the audio's: a smaller partition size makes that shorter.
- **Limits:** a webcam loses your face somewhere past about 60–75° of yaw. When it does, the last position is held for
  2 s and then eases back to the front. The surround test plays with the speakers facing forward.

### Surround test

*Surround test → Play from each speaker* plays a stock macOS sound (pick it from the list) from each virtual
speaker in turn: front left, centre, front right, around the back, then the heights. The current speaker is shown
while it plays. The test is rendered through the BRIRs at −6 dBFS and mixed in before the preamp. Other audio is
muted while it plays, and the test never makes the adaptive preamp drop.

## BRIR analysis

Most of the main window is the analysis of the loaded impulse response, in four charts: frequency response, reverb
decay, spectrogram and impulse. For surround BRIRs, a menu beside the chart tabs chooses the speaker pair. Orange is
the left speaker and blue the right. Solid lines are the same-side ear and dashed lines the opposite ear. Hover any
chart for exact values, and click a legend entry to hide that path. The charts follow the system's light or dark
appearance. The tiles across the top summarise reverb time (RT60), early decay time (EDT),
direct-to-reverberant ratio (DRR), clarity (C50) and the interaural level and time differences (ILD, ITD).

**Frequency response** (shown in the screenshot of the main window above): the EQ the BRIR applies on each
speaker-to-ear path, with ¹⁄₄₈ to ⅓-octave smoothing. *Ear sum* shows the net colouration of centred content
instead, and *Include preamp* shifts the curves by the preamp's current gain.

*Live spectrum* shades the spectrum of what is playing right now behind the curves: the output, at twelfth-octave
resolution, from −90 dBFS at the bottom of the chart to 0 dBFS at the top (its own scale, not the chart's dB axis). It
shows the last 85 ms with no averaging or decay, so it moves with the music, and it runs only while convolution is
on and the chart is in view.

**Reverb decay:** Schroeder energy-decay curves for each path over the 1 ms peak envelope, plus RT60 per
octave band.

![Reverb decay](Screenshots/reverb-decay.png)

**Spectrogram:** time–frequency energy of all four paths on a shared dB scale.

![Spectrogram](Screenshots/spectrogram.png)

**Impulse:** the raw waveforms over the first 3–100 ms, showing the direct sound, the interaural delay and
level difference, and the first reflections.

![Impulse](Screenshots/impulse.png)

## Audio quality notes

- **The audio stream is never resampled by this app.** Convolution runs at whatever rate the output
  device is running (for example GraphWorks EQ's device). If that rate isn't the BRIR's native rate, only the
  *impulse response* is resampled. That happens once, offline, with a 64-zero-crossing Kaiser-windowed
  sinc in double precision. The status line says "IR native rate" or "IR resampled from …".
- **64-bit DSP.** The WAV is decoded exactly to double. FFTs, spectral multiply-accumulate and the
  inverse transform are all double precision (Accelerate/vDSP). The self-test checks the output against
  a direct time-domain convolution, and the error should sit at the Float32 output floor (≈ −140 dB or better).
- **A/B and bypass.** Hold the **A/B** button to hear the original without the BRIR, with the preamp
  still applied, so you can compare at matched levels. The *Bypass* switch is different: it is a
  bit-exact passthrough (no preamp), so stereo output is the input sample-for-sample. Multichannel input is
  downmixed to stereo (centre and surrounds at −3 dB, LFE omitted). Both crossfade over
  30 ms and keep the same latency as the convolved path, so switching causes no timing shift. The
  self-test checks both: bypass bit for bit, and A/B as exactly the input times the preamp.
- **Adaptive preamp.** The preamp starts at 0 dB and is lowered only when the output would otherwise exceed
  −0.01 dBFS, and then only as far as needed. Each partition's output is computed one block before it plays, so
  the gain drops before the loud samples go out. Nothing clips, and there is no extra latency. The gain never
  rises on its own, so quiet material stays at full level until something loud needs room. Press *Reset to
  0 dB* after a loud passage, or load a different BRIR, to start again. Apart from those gain steps the
  processing is linear; there is no limiter or compressor. Only sample peaks are measured, not inter-sample peaks.
- **Latency** = partition size (256 samples = 5.3 ms at 48 kHz) plus the device IO buffer.
  Smaller partitions lower the latency and cost more CPU. The self-test prints CPU cost for each size.
- The render thread does no allocation, locking or Objective-C messaging.

## Channel order

| Channels | Layout |
|---|---|
| 2 | Symmetric pair: same-side ear, opposite ear |
| 4 | True stereo, default **L→L, L→R, R→L, R→R** (Equalizer APO / ASH Toolset). An alternative order is in the picker. |
| 14 | HeSuVi: FL-L FL-R SL-L SL-R BL-L BL-R FC-L FR-R FR-L SR-R SR-L BR-R BR-L FC-R |
| 16 | ASH Toolset: 8 speakers × (left ear, right ear), in the speaker order chosen at export (default FL FR FC LFE SL SR BL BR) |

## Troubleshooting

- **Silence after enabling:** check the System Audio Recording permission (step 3) and that the
  *In* meter moves while something plays. With a loopback capture device, check that it is the macOS output
  and that BRIR Convolver's Output is a different device.
- **Wobbling pitch or silence with AirPods and Apple Music (stereo BRIR):** turn Music → Settings → Playback →
  Dolby Atmos **Off**. With AirPods, Atmos tracks play through head-tracked Spatial Audio. That path bypasses the
  system tap, so you hear silence, and each time it switches on or off the Bluetooth link briefly runs at 0.9–1.1×
  speed, which drift compensation turns into pitch wobble. The app warns about the silent case at the top of the window. With a
  surround BRIR and the surround device, use Dolby Atmos **Automatic** instead (see Surround).
- **Collecting logs:** after reproducing a problem, run `bash collect-logs.sh 5`. It gathers the app's log
  (subsystem `com.phil.brirconvolver`), the driver's, Core Audio's, recent crash reports and the device list into
  `logs/<time>/`.
- **No sound after a crash** while surround was active: the macOS output is still BRIR Convolver Surround. Relaunch
  the app (it restores the output), or pick your usual output in Sound settings.
- **Clicks or dropouts:** raise the partition size, or try turning off *Drift compensation*.
- **Using GraphWorks EQ (or another EQ app) and it isn't listed under "Not tapping" in Settings → *Diagnostics*:** add its bundle ID
  under Settings → *Advanced* → *Also never tap*.
- Quitting the app removes the tap, and every other app is unmuted immediately.

## Rebuild / self-test only

```
./build.sh --test                  # unit tests, self-test with built-in synthetic BRIRs (stereo, 7.1, 7.1.4), driver test
./build.sh --test path/to/brir.wav # or with your own
"build/BRIR Convolver.app/Contents/MacOS/BRIRConvolver" --bench   # timings, for comparing two builds
```

The app and the driver are written in Rust (`src/` and `Driver/src/`), with AppKit for the interface.
`Driver/DriverTest.c` stays in C on purpose: it loads the built driver the way Core Audio does.

### Compared with earlier versions

The app was originally written in Swift and SwiftUI. `bench/compare.sh path/to/brir.wav` builds that version (`8103a4f`)
and the last Rust version before the optimizations (`d7c8eed`) from git history, and compares them with the current one.

Measured on an Apple M6 on mains power, at `57d277d`, with a demanding true-stereo BRIR of 1.46 s. It is used at 48 kHz,
the output's rate, so that nothing needs resampling, and converted to 196 kHz, so that the app has to resample it to
48 kHz. The app only ever resamples the BRIR: when a track has another rate than the output, macOS converts it, the same
way for every version.

**CPU of the running app**, % of one core, with partition 512 and stereo noise playing into the 12-channel surround
device (median of three runs):

| | Swift | Rust, before optimizing | Rust, now |
|---|---|---|---|
| Convolving, windows closed | 41% | 6.4% | 6.3% |
| Convolving, analysis in view | 41% | 14% | 14% |
| Convolution off, analysis in view | 0.1% | 0.0% | 0.0% |

Resampling happens once, when the BRIR is loaded, so it costs nothing while playing, only time while loading:

| Loading | Swift | Rust, before optimizing | Rust, now |
|---|---|---|---|
| Resampling the BRIR from 196 to 48 kHz | 651 ms | 664 ms | 5.0 ms |
| Analysing the BRIR (at 48 kHz) | 141 ms | 70 ms | 25 ms |

**Memory**, as Activity Monitor shows it, while convolving with the analysis in view (one run):

| | Swift | Rust, before optimizing | Rust, now |
|---|---|---|---|
| No resampling, just after launch | 199 MB | 152 MB | 177 MB |
| No resampling, after 20 minutes | 355 MB and growing | 108 MB | 109 MB |
| Resampled BRIR, just after launch | 354 MB | 319 MB | 424 MB |
| Resampled BRIR, after 20 minutes | 455 MB and growing | 170 MB | 162 MB |

The Swift version leaks 8 to 10 MB a minute, with its windows closed too: SwiftUI's records of what to update pile up
each time the meters move. At that rate it reaches 3.5 GB in about 6 hours. The Rust versions shrink instead, as macOS
takes back the memory that loading a BRIR needed.

**The convolver on its own**, % of one core, from the self-test:

| | Swift | Rust, before optimizing | Rust, now |
|---|---|---|---|
| Stereo, partition 128 | 6.5% | 2.1% | 2.2% |
| Stereo, partition 512 | 1.9% | 0.56% | 0.58% |
| 7.1 (every speaker playing), partition 128 | 27% | 7.7% | 7.7% |
| 7.1 (every speaker playing), partition 512 | 6.4% | 2.1% | 2.0% |

The optimizations made loading faster, and surround BRIRs cheaper while some of their speakers are silent, which none of
these cases has. In the Swift version the analysis is a window of its own, open here next to the main one; in the Rust
versions it is part of the main window.
