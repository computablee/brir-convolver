# Changelog

## Unreleased

### Head tracking

- **Turns no longer read too large.** The webcam sees how far your face is turned away from it, so moving sideways counted as a turn, and every real turn was exaggerated because your face swings out to the side. The app now corrects for where your face is in the picture.
- **Setting straight ahead has a second step:** after the chime, move your body to each side without turning. This measures your camera, so nothing about it is assumed. You have to set straight ahead again after updating.
- **Less delay:** every camera frame is used instead of about every other one, and the smoothing lets go while your head moves. Face detection uses about twice as much CPU as before while head tracking is on.
- **Set up again…** in Settings repeats both steps. Center Stage is turned off for this app, because it hides where your face is.

## 2.0.0

BRIR Convolver has been rewritten in Rust, with a new main window, webcam head tracking and a live spectrum. It uses far less CPU and no longer grows in memory the longer it runs.

### New

- **New main window:** the BRIR's analysis, the level meters and the preamp are now in one window, with the input, output, head tracking and speaker test below. Everything you set up once moved to **Settings** (⌘,), and every button is also a menu command. The charts follow light and dark mode.
- **Head tracking (optional):** with a folder of directional BRIRs, your webcam keeps the virtual speakers in place as you turn your head. Video never leaves your Mac and isn't recorded. Choose the camera, recenter at any time, and pick how directions are rounded to the BRIRs you have.
- **Live spectrum** of the output behind the frequency response.
- **Closing the window** now takes the app out of the Dock. It keeps running behind its menu bar icon, where you can reopen or quit it.

### Faster

Measured on an Apple M6 with a demanding 1.46 s true-stereo BRIR, against the last Swift version:

| | Swift | 2.0.0 |
|---|---|---|
| CPU while convolving, window closed | 41% of a core | 6.3% |
| CPU while convolving, analysis in view | 41% of a core | 14% |
| Memory after 20 minutes, analysis in view | 355 MB and growing | 109 MB |
| Resampling a BRIR from 196 to 48 kHz | 651 ms | 5 ms |
| Analysing a BRIR | 141 ms | 25 ms |

- Speakers of a surround BRIR that have nothing to play cost almost nothing.
- The memory leak is gone: the Swift version grew by 8 to 10 MB a minute.

### Fixed

- Intermittent sound caused by the app rebuilding a working audio path every few seconds.
- The macOS output staying on the surround device, and so silent, when a BRIR couldn't be loaded, microphone access was missing, or the app ended with an error.
- The window freezing while the audio path was set up, or while a BRIR loaded from iCloud or a slow disk.
- Meters and latency freezing while a button was held.
- A damaged partition size in the saved settings ending the app at every launch.
- Damaged, empty or implausible BRIR files and folders are now refused with an explanation.
- When another app has exclusive use of the output device, the message now names it.

### Install or update

1. Download **`BRIR-Convolver-v2.0.0.dmg`**, open it, and drag **BRIR Convolver** into **Applications**. If you're updating, quit the app first and replace the old one. Your settings are kept.
2. If macOS says it can't verify the app, go to **System Settings → Privacy & Security** and click **Open Anyway**.
3. Allow **System Audio Recording** when asked. macOS may ask again after an update.

**The surround device** was rewritten too. If you installed it with 1.0.0 it keeps working. To update it, click **Reinstall…** in Settings → *Audio*; this asks for your password and briefly restarts Core Audio.

Requires an Apple silicon Mac with macOS 14.4 or later.

**Full changes:** https://github.com/computablee/brir-convolver/compare/v1.0.0...v2.0.0
