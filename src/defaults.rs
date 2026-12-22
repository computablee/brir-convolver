//! The app's saved settings (NSUserDefaults), with the same keys and encodings as every earlier version.

use objc2::rc::Retained;
use objc2::Message;
use objc2_foundation::{
    NSData, NSDictionary, NSJSONReadingOptions, NSJSONSerialization, NSJSONWritingOptions, NSNumber, NSObject,
    NSString, NSUserDefaults,
};

fn defaults() -> Retained<NSUserDefaults> {
    NSUserDefaults::standardUserDefaults()
}
fn number(key: &str) -> Option<Retained<NSNumber>> {
    let k = NSString::from_str(key);
    let v = defaults().objectForKey(&k)?;
    if let Some(n) = v.downcast_ref::<NSNumber>() {
        return Some(n.into());
    }
    // `defaults write` without a type stores strings; NSUserDefaults itself converts those.
    let s = v.downcast_ref::<NSString>()?.to_string();
    s.trim().parse().ok().map(NSNumber::new_f64)
}

pub fn string(key: &str) -> Option<String> {
    defaults().stringForKey(&NSString::from_str(key)).map(|s| s.to_string())
}
pub fn bool(key: &str) -> Option<bool> {
    number(key).map(|n| n.as_bool())
}
/// Never NaN or infinite, which a string or a damaged settings file can hold.
pub fn f64(key: &str) -> Option<f64> {
    number(key).map(|n| n.as_f64()).filter(|v| v.is_finite())
}
pub fn usize(key: &str) -> Option<usize> {
    number(key).and_then(|n| usize::try_from(n.as_i64()).ok())
}

pub fn set_string(key: &str, v: &str) {
    // SAFETY: a string is a property-list value.
    unsafe { defaults().setObject_forKey(Some(&NSString::from_str(v)), &NSString::from_str(key)) }
}
pub fn set_bool(key: &str, v: bool) {
    defaults().setBool_forKey(v, &NSString::from_str(key))
}
pub fn set_f64(key: &str, v: f64) {
    defaults().setDouble_forKey(v, &NSString::from_str(key))
}
pub fn set_usize(key: &str, v: usize) {
    defaults().setInteger_forKey(v as isize, &NSString::from_str(key))
}
pub fn remove(key: &str) {
    defaults().removeObjectForKey(&NSString::from_str(key))
}

// MARK: JSON values (stored as data)

pub type Json = NSDictionary<NSString, NSObject>;

pub fn json_object(entries: &[(&str, &NSObject)]) -> Retained<Json> {
    let keys: Vec<_> = entries.iter().map(|(k, _)| NSString::from_str(k)).collect();
    let keys: Vec<&NSString> = keys.iter().map(|k| &**k).collect();
    let values: Vec<&NSObject> = entries.iter().map(|(_, v)| *v).collect();
    NSDictionary::from_slices(&keys, &values)
}

pub fn set_json(key: &str, v: &Json) {
    // SAFETY: built from strings, numbers and dictionaries only.
    unsafe {
        if let Ok(d) = NSJSONSerialization::dataWithJSONObject_options_error(v, NSJSONWritingOptions::empty()) {
            defaults().setObject_forKey(Some(&d), &NSString::from_str(key))
        }
    }
}

pub fn json(key: &str) -> Option<Retained<Json>> {
    let d: Retained<NSData> = defaults().dataForKey(&NSString::from_str(key))?;
    let v = NSJSONSerialization::JSONObjectWithData_options_error(&d, NSJSONReadingOptions::empty()).ok()?;
    as_json(&v)
}

/// `v` as a JSON object. JSON keys are always strings, and its values always objects.
pub fn as_json(v: &objc2::runtime::AnyObject) -> Option<Retained<Json>> {
    let d: &NSDictionary = v.downcast_ref()?;
    // SAFETY: as above; only ever applied to NSJSONSerialization's output.
    Some(unsafe { Retained::cast_unchecked(d.retain()) })
}

pub fn json_f64(d: &Json, key: &str) -> Option<f64> {
    Some(d.objectForKey(&NSString::from_str(key))?.downcast_ref::<NSNumber>()?.as_f64())
}
