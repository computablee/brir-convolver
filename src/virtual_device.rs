//! The BRIR Convolver Surround device (Driver/): a 7.1.4 loopback device that ships inside the app and is
//! installed into /Library/Audio/Plug-Ins/HAL on request.

use crate::ca;
use objc2::AnyThread;
use objc2_foundation::{NSAppleScript, NSBundle, NSNumber, NSString};
use std::path::PathBuf;

pub const UID: &str = "com.phil.brirconvolver.device.surround";
pub const NAME: &str = "BRIR Convolver Surround";
const BUNDLE_NAME: &str = "BRIRConvolverSurround.driver";
const HAL_DIRECTORY: &str = "/Library/Audio/Plug-Ins/HAL";
const RESTART_CORE_AUDIO: &str =
    "(/bin/launchctl kickstart -k system/com.apple.audio.coreaudiod 2>/dev/null || /usr/bin/killall coreaudiod)";

fn bundled_path() -> Option<PathBuf> {
    let dir = NSBundle::mainBundle().resourcePath()?;
    Some(PathBuf::from(dir.to_string()).join(BUNDLE_NAME)).filter(|p| p.exists())
}
pub fn is_bundled() -> bool {
    bundled_path().is_some()
}
/// The device, if Core Audio has loaded it.
pub fn device_id() -> Option<ca::ObjectId> {
    ca::device_for_uid(UID)
}

/// Copy the bundled driver into the HAL plug-ins folder and restart Core Audio (asks for an admin password).
pub fn install() -> Result<(), String> {
    let src =
        bundled_path().ok_or("This build doesn't contain the surround device. Rebuild the app with build.sh.")?;
    let installed = quote(&format!("{HAL_DIRECTORY}/{BUNDLE_NAME}"));
    let (src, dir) = (quote(&src.to_string_lossy()), quote(HAL_DIRECTORY));
    run_as_admin(&format!(
        "/bin/mkdir -p {dir} && /bin/rm -rf {installed} && /bin/cp -R {src} {dir}/ && {RESTART_CORE_AUDIO}"
    ))
}

pub fn uninstall() -> Result<(), String> {
    let installed = quote(&format!("{HAL_DIRECTORY}/{BUNDLE_NAME}"));
    run_as_admin(&format!("/bin/rm -rf {installed} && {RESTART_CORE_AUDIO}"))
}

/// Single-quote for the shell.
fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

fn run_as_admin(command: &str) -> Result<(), String> {
    let escaped = command.replace('\\', "\\\\").replace('"', "\\\"");
    let source = format!("do shell script \"{escaped}\" with administrator privileges");
    let script = NSAppleScript::initWithSource(NSAppleScript::alloc(), &NSString::from_str(&source))
        .ok_or("Couldn't prepare the install script.")?;
    let mut error = None;
    // SAFETY: called on the main thread with a valid out-pointer.
    unsafe { script.executeAndReturnError(Some(&mut error)) };
    let Some(error) = error else { return Ok(()) };
    let value = |key: &str| error.objectForKey(&NSString::from_str(key));
    let code = value("NSAppleScriptErrorNumber").and_then(|v| v.downcast::<NSNumber>().ok()).map(|n| n.as_i64());
    if code == Some(-128) {
        return Err("Cancelled.".into());
    }
    let message = value("NSAppleScriptErrorMessage").and_then(|v| v.downcast::<NSString>().ok());
    Err(message.map_or("The install script failed.".into(), |m| m.to_string()))
}
