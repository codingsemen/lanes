//! "Lanes Microphone" without any driver (macOS 14.2+), an experiment: Lanes plays the viewer's
//! microphone (muted, nothing comes out of the speakers), taps its own sound with a Core Audio
//! process tap, and offers the tap as a public aggregate device that other apps can pick as
//! their microphone.
//!
//! Open questions only a real Mac answers: whether apps may record from a tap-backed device
//! (macOS asks Lanes for "System Audio Recording"; maybe the recording app too), and whether
//! they list it. BlackHole stays the proven way.

use crate::sound::out::AudioOut;
use anyhow::{Result, anyhow, bail};
use lanes_engine::media::AudioSink;
use objc2::msg_send;
use objc2::rc::{Allocated, Retained};
use objc2::runtime::{AnyClass, AnyObject};
use objc2_foundation::{NSArray, NSDictionary, NSNumber, NSString};
use std::ffi::c_void;
use std::sync::Mutex;
use std::time::{Duration, Instant};

pub const NAME: &str = "Lanes Microphone";
const UID: &str = "io.github.codingsemen.lanes.microphone";

const fn fourcc(s: &[u8; 4]) -> u32 {
    u32::from_be_bytes(*s)
}
const SYSTEM_OBJECT: u32 = 1;
const SCOPE_GLOBAL: u32 = fourcc(b"glob");
const PID_TO_PROCESS: u32 = fourcc(b"id2p");
const UID_TO_DEVICE: u32 = fourcc(b"uidd");
const TAP_UID: u32 = fourcc(b"tuid");
const DEFAULT_OUTPUT: u32 = fourcc(b"dOut");
const DEVICE_UID: u32 = fourcc(b"uid ");
const TAP_LIST: u32 = fourcc(b"tps#");
const TAP_DESCRIPTION: u32 = fourcc(b"tdsc");
const DEFAULT_INPUT: u32 = fourcc(b"dIn ");
const CAN_BE_DEFAULT: u32 = fourcc(b"dflt");
const SCOPE_INPUT: u32 = fourcc(b"inpt");
const MUTED: isize = 1; // CATapMuted

#[repr(C)]
struct Address {
    selector: u32,
    scope: u32,
    element: u32,
}

#[link(name = "CoreAudio", kind = "framework")]
unsafe extern "C" {
    fn AudioObjectGetPropertyData(
        object: u32,
        address: *const Address,
        qualifier_size: u32,
        qualifier: *const c_void,
        size: *mut u32,
        data: *mut c_void,
    ) -> i32;
    fn AudioObjectGetPropertyDataSize(
        object: u32,
        address: *const Address,
        qualifier_size: u32,
        qualifier: *const c_void,
        size: *mut u32,
    ) -> i32;
    fn AudioObjectSetPropertyData(
        object: u32,
        address: *const Address,
        qualifier_size: u32,
        qualifier: *const c_void,
        size: u32,
        data: *const c_void,
    ) -> i32;
    fn AudioHardwareCreateProcessTap(description: *const AnyObject, tap: *mut u32) -> i32;
    fn AudioHardwareDestroyProcessTap(tap: u32) -> i32;
    fn AudioHardwareCreateAggregateDevice(description: *const AnyObject, device: *mut u32) -> i32;
    fn AudioHardwareDestroyAggregateDevice(device: u32) -> i32;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(r: *const c_void);
}

/// Use this instead of BlackHole (the Mac's setting).
pub static USE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The tap and the device, made once and kept while Lanes runs (apps keep the device chosen).
struct Device {
    tap: u32,
    device: u32,
}

static DEVICE: Mutex<Option<Device>> = Mutex::new(None);

/// What happened last time the device was made (for the Mac's settings).
static STATUS: Mutex<Option<Result<(), String>>> = Mutex::new(None);

pub fn status() -> Option<Result<(), String>> {
    STATUS.lock().expect("lock").clone()
}

fn get<T: Default>(object: u32, selector: u32, qualifier: Option<&[u8]>) -> Option<T> {
    let address = Address { selector, scope: SCOPE_GLOBAL, element: 0 };
    let mut out = T::default();
    let mut size = size_of::<T>() as u32;
    let (qs, q) = qualifier.map_or((0, std::ptr::null()), |q| (q.len() as u32, q.as_ptr().cast()));
    // SAFETY: a property read into a value of the property's size.
    let err = unsafe { AudioObjectGetPropertyData(object, &address, qs, q, &mut size, (&mut out as *mut T).cast()) };
    (err == 0).then_some(out)
}

/// Every tap on the Mac (any app's).
fn taps() -> Vec<u32> {
    let address = Address { selector: TAP_LIST, scope: SCOPE_GLOBAL, element: 0 };
    let mut size = 0u32;
    // SAFETY: a size query, then a read into a buffer of that size.
    unsafe {
        if AudioObjectGetPropertyDataSize(SYSTEM_OBJECT, &address, 0, std::ptr::null(), &mut size) != 0 {
            return Vec::new();
        }
        let mut out = vec![0u32; size as usize / 4];
        let mut size = (out.len() * 4) as u32;
        if AudioObjectGetPropertyData(SYSTEM_OBJECT, &address, 0, std::ptr::null(), &mut size, out.as_mut_ptr().cast())
            != 0
        {
            return Vec::new();
        }
        out.truncate(size as usize / 4);
        out
    }
}

/// A tap's name (from its description).
fn tap_name(tap: u32) -> Option<String> {
    let raw = get::<usize>(tap, TAP_DESCRIPTION, None)? as *mut AnyObject;
    if raw.is_null() {
        return None;
    }
    // SAFETY: the property is a CATapDescription we own (released below); `name` is an NSString.
    unsafe {
        let name: Option<Retained<NSString>> = msg_send![&*raw, name];
        CFRelease(raw.cast());
        name.map(|n| n.to_string())
    }
}

/// Taps named "Lanes Microphone" left over from earlier runs (Lanes was ended without cleaning
/// up, e.g. by an update): each would show as another "Lanes Microphone" in Audio MIDI Setup.
fn remove_leftover_taps() {
    for tap in taps() {
        if tap_name(tap).as_deref() == Some(NAME) {
            // SAFETY: destroying a tap; macOS refuses taps it doesn't let us touch.
            let err = unsafe { AudioHardwareDestroyProcessTap(tap) };
            lanes_core::logging::info(format!("microphone: leftover tap {tap} removed ({err})"));
        }
    }
}

/// Whether macOS lets "Lanes Microphone" be the default microphone (as it says).
fn can_be_default(device: u32) -> Option<bool> {
    let address = Address { selector: CAN_BE_DEFAULT, scope: SCOPE_INPUT, element: 0 };
    let (mut v, mut size) = (0u32, 4u32);
    // SAFETY: a u32 property read.
    let err = unsafe {
        AudioObjectGetPropertyData(device, &address, 0, std::ptr::null(), &mut size, (&mut v as *mut u32).cast())
    };
    (err == 0).then_some(v != 0)
}

/// Makes "Lanes Microphone" the Mac's default microphone (apps set to "System default" use it).
/// Err: why not (it isn't made yet, or macOS doesn't take it).
pub fn make_default() -> Result<()> {
    let device = DEVICE
        .lock()
        .expect("lock")
        .as_ref()
        .map(|d| d.device)
        .ok_or_else(|| anyhow!("\"{NAME}\" isn't there yet: it's made when the PC connects (or with Test tone)"))?;
    let address = Address { selector: DEFAULT_INPUT, scope: SCOPE_GLOBAL, element: 0 };
    // SAFETY: sets a u32 property (a device id).
    let err = unsafe {
        AudioObjectSetPropertyData(SYSTEM_OBJECT, &address, 0, std::ptr::null(), 4, (&device as *const u32).cast())
    };
    let now = get::<u32>(SYSTEM_OBJECT, DEFAULT_INPUT, None);
    lanes_core::logging::info(format!(
        "microphone: make \"{NAME}\" the default: {err}, default now {now:?} (device {device}, can be default {:?})",
        can_be_default(device)
    ));
    if now == Some(device) {
        Ok(())
    } else {
        bail!("macOS doesn't take it as the default microphone ({err}); choose \"{NAME}\" in the app instead")
    }
}

/// This process's Core Audio object (it exists once Lanes plays something).
fn own_process_object() -> Option<u32> {
    let pid = std::process::id() as i32;
    get::<u32>(SYSTEM_OBJECT, PID_TO_PROCESS, Some(&pid.to_ne_bytes())).filter(|&o| o != 0)
}

/// A device that has `uid` (e.g. left from an earlier run).
fn device_with_uid(uid: &str) -> Option<u32> {
    let s = NSString::from_str(uid);
    let ptr: *const NSString = &*s;
    get::<u32>(SYSTEM_OBJECT, UID_TO_DEVICE, Some(&(ptr as usize).to_ne_bytes())).filter(|&d| d != 0)
}

fn tap_uid(tap: u32) -> Option<String> {
    let raw = get::<usize>(tap, TAP_UID, None)? as *const NSString;
    if raw.is_null() {
        return None;
    }
    // SAFETY: the property is a CFStringRef (toll-free bridged NSString) we own.
    let s = unsafe { (*raw).to_string() };
    // SAFETY: releases the string the property read handed over.
    unsafe { CFRelease(raw.cast()) };
    Some(s)
}

/// The default output device's UID (the aggregate device's clock, as in Apple's tap sample).
fn default_output_uid() -> Option<String> {
    let device = get::<u32>(SYSTEM_OBJECT, DEFAULT_OUTPUT, None).filter(|&d| d != 0)?;
    let raw = get::<usize>(device, DEVICE_UID, None)? as *const NSString;
    if raw.is_null() {
        return None;
    }
    // SAFETY: a CFStringRef we own (released right after).
    let s = unsafe { (*raw).to_string() };
    // SAFETY: as above.
    unsafe { CFRelease(raw.cast()) };
    Some(s)
}

fn number(v: u32) -> Retained<AnyObject> {
    obj(NSNumber::numberWithUnsignedInt(v))
}

/// Any object as `AnyObject` (for dictionaries of mixed values).
fn obj<T: objc2::Message>(r: Retained<T>) -> Retained<AnyObject> {
    // SAFETY: every Objective-C object is an AnyObject.
    unsafe { Retained::cast_unchecked(r) }
}

/// Makes the tap on Lanes' own sound and the public "Lanes Microphone" device (once).
fn ensure_device() -> Result<()> {
    let mut slot = DEVICE.lock().expect("lock");
    if slot.is_some() {
        return Ok(());
    }
    let class = AnyClass::get(c"CATapDescription").ok_or_else(|| anyhow!("needs macOS 14.2 or newer"))?;
    // Lanes' process object appears once its playback runs.
    let until = Instant::now() + Duration::from_secs(3);
    let process = loop {
        if let Some(p) = own_process_object() {
            break p;
        }
        if Instant::now() > until {
            bail!("macOS doesn't list Lanes as playing sound");
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    if let Some(old) = device_with_uid(UID) {
        // SAFETY: a device of ours left over from an earlier run.
        unsafe { AudioHardwareDestroyAggregateDevice(old) };
    }
    remove_leftover_taps();
    // SAFETY: CATapDescription's initializer and setters (macOS 14.2 API) with valid objects;
    // the tap and device are destroyed again on failure.
    unsafe {
        let processes = NSArray::from_retained_slice(&[NSNumber::numberWithUnsignedInt(process)]);
        let alloc: Allocated<AnyObject> = msg_send![class, alloc];
        let desc: Option<Retained<AnyObject>> = msg_send![alloc, initStereoMixdownOfProcesses: &*processes];
        let desc = desc.ok_or_else(|| anyhow!("macOS refused the tap description"))?;
        let _: () = msg_send![&*desc, setName: &*NSString::from_str(NAME)];
        let _: () = msg_send![&*desc, setPrivate: false];
        let _: () = msg_send![&*desc, setMuteBehavior: MUTED];
        let mut tap = 0u32;
        let err = AudioHardwareCreateProcessTap(&*desc, &mut tap);
        if err != 0 || tap == 0 {
            bail!(
                "macOS refused the audio tap ({err}): allow Lanes under System Settings → Privacy & Security → \
                 Screen & System Audio Recording (System Audio Recording only)"
            );
        }
        let Some(tap_uid) = tap_uid(tap) else {
            AudioHardwareDestroyProcessTap(tap);
            bail!("the audio tap has no id");
        };
        let key = |k: &str| NSString::from_str(k);
        let sub_tap: Retained<NSDictionary<NSString, AnyObject>> = NSDictionary::from_retained_objects(
            &[&*key("uid"), &*key("drift")],
            &[obj(NSString::from_str(&tap_uid)), number(1)],
        );
        let taps = NSArray::from_retained_slice(&[obj(sub_tap)]);
        let mut keys = vec![key("name"), key("uid"), key("private"), key("stacked"), key("tapautostart"), key("taps")];
        let mut values = vec![
            obj(NSString::from_str(NAME)),
            obj(NSString::from_str(UID)),
            number(0),
            number(0),
            number(1),
            obj(taps),
        ];
        // The speakers keep the clock (Apple's sample does the same); the tap is the input.
        if let Some(out) = default_output_uid() {
            let sub: Retained<NSDictionary<NSString, AnyObject>> =
                NSDictionary::from_retained_objects(&[&*key("uid")], &[obj(NSString::from_str(&out))]);
            keys.extend([key("master"), key("subdevices")]);
            values.push(obj(NSString::from_str(&out)));
            values.push(obj(NSArray::from_retained_slice(&[obj(sub)])));
        }
        let key_refs: Vec<&NSString> = keys.iter().map(|k| &**k).collect();
        let description: Retained<NSDictionary<NSString, AnyObject>> =
            NSDictionary::from_retained_objects(&key_refs, &values);
        let mut device = 0u32;
        let ptr: *const NSDictionary<NSString, AnyObject> = &*description;
        let err = AudioHardwareCreateAggregateDevice(ptr.cast(), &mut device);
        if err != 0 || device == 0 {
            AudioHardwareDestroyProcessTap(tap);
            bail!("macOS refused the \"{NAME}\" device ({err})");
        }
        lanes_core::logging::info(format!(
            "microphone: \"{NAME}\" made (tap {tap}, device {device}, clock {:?}, can be the default microphone {:?})",
            default_output_uid(),
            can_be_default(device)
        ));
        *slot = Some(Device { tap, device });
    }
    Ok(())
}

/// How many input streams "Lanes Microphone" has (for diagnosing).
#[cfg_attr(not(test), allow(dead_code))]
fn input_streams() -> Option<u32> {
    let device = DEVICE.lock().expect("lock").as_ref()?.device;
    let address = Address { selector: fourcc(b"stm#"), scope: fourcc(b"inpt"), element: 0 };
    let mut size = 0u32;
    // SAFETY: a size query for the device's input stream list.
    let err = unsafe { AudioObjectGetPropertyDataSize(device, &address, 0, std::ptr::null(), &mut size) };
    (err == 0).then_some(size / 4)
}

/// Removes the device and the tap (when Lanes quits; apps then lose the microphone).
pub fn remove() {
    if let Some(d) = DEVICE.lock().expect("lock").take() {
        // SAFETY: made by `ensure_device`, destroyed once.
        unsafe {
            AudioHardwareDestroyAggregateDevice(d.device);
            AudioHardwareDestroyProcessTap(d.tap);
        }
    }
}

/// Plays the viewer's microphone (muted by the tap) so "Lanes Microphone" carries it.
pub struct TapMic(AudioOut, std::sync::Arc<std::sync::atomic::AtomicBool>);

impl TapMic {
    pub fn open() -> Result<Self> {
        let out = AudioOut::start(); // Lanes' own sound, which the tap takes
        let made = ensure_device();
        *STATUS.lock().expect("lock") = Some(made.as_ref().map(|_| ()).map_err(|e| format!("{e:#}")));
        made?;
        let running = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
        monitor(running.clone());
        Ok(Self(out, running))
    }
}

impl Drop for TapMic {
    fn drop(&mut self) {
        self.1.store(false, std::sync::atomic::Ordering::Relaxed);
    }
}

impl AudioSink for TapMic {
    fn play(&mut self, samples: &[i16]) {
        self.0.push(samples);
    }

    fn name(&self) -> String {
        format!("\"{NAME}\" on the Mac (test, no driver)")
    }
}

/// Three seconds of a 440 Hz tone into the chosen microphone path, to check it in an app's level
/// meter without the PC. Runs on its own thread.
pub fn test_tone(via_tap: bool) -> Result<()> {
    let mut sink: Box<dyn AudioSink> =
        if via_tap { Box::new(TapMic::open()?) } else { Box::new(super::blackhole::BlackHoleMic::open()?) };
    std::thread::spawn(move || {
        let mut phase = 0u32;
        for _ in 0..300 {
            let mut piece = Vec::with_capacity(960);
            for _ in 0..480 {
                let v = ((phase as f32 / 48_000.0 * 440.0 * std::f32::consts::TAU).sin() * 9000.0) as i16;
                piece.extend([v, v]);
                phase = phase.wrapping_add(1);
            }
            sink.play(&piece);
            std::thread::sleep(Duration::from_millis(10));
        }
        std::thread::sleep(Duration::from_millis(300));
    });
    Ok(())
}

#[repr(C)]
struct AudioBuffer {
    channels: u32,
    size: u32,
    data: *mut c_void,
}

#[repr(C)]
struct AudioBufferList {
    count: u32,
    buffers: [AudioBuffer; 4],
}

type IoProc = unsafe extern "C" fn(
    u32,
    *const c_void,
    *const AudioBufferList,
    *const c_void,
    *mut c_void,
    *const c_void,
    *mut c_void,
) -> i32;

#[link(name = "CoreAudio", kind = "framework")]
unsafe extern "C" {
    fn AudioDeviceCreateIOProcID(device: u32, proc_: IoProc, client: *mut c_void, id: *mut *mut c_void) -> i32;
    fn AudioDeviceStart(device: u32, id: *mut c_void) -> i32;
    fn AudioDeviceStop(device: u32, id: *mut c_void) -> i32;
    fn AudioDeviceDestroyIOProcID(device: u32, id: *mut c_void) -> i32;
}

/// Peak of what "Lanes Microphone" delivers to Lanes itself (f32 samples), in thousandths.
static PEAK: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
static CALLS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

unsafe extern "C" fn record(
    _device: u32,
    _now: *const c_void,
    input: *const AudioBufferList,
    _input_time: *const c_void,
    _output: *mut c_void,
    _output_time: *const c_void,
    _client: *mut c_void,
) -> i32 {
    use std::sync::atomic::Ordering;
    CALLS.fetch_add(1, Ordering::Relaxed);
    // SAFETY: Core Audio's buffer list for this call (at most 4 buffers read).
    unsafe {
        let Some(list) = input.as_ref() else { return 0 };
        for b in &list.buffers[..(list.count as usize).min(4)] {
            if b.data.is_null() {
                continue;
            }
            let samples = std::slice::from_raw_parts(b.data as *const f32, b.size as usize / 4);
            let peak = samples.iter().fold(0f32, |m, v| m.max(v.abs()));
            PEAK.fetch_max((peak * 1000.0) as u32, Ordering::Relaxed);
        }
    }
    0
}

/// Reads "Lanes Microphone" in Lanes itself and logs what arrives every 5 s while `running`:
/// tells whether the tap carries the sound at all (if it does here but not in an app, that app
/// isn't allowed to record it). Starting may wait for macOS's permission prompt: own thread.
fn monitor(running: std::sync::Arc<std::sync::atomic::AtomicBool>) {
    use std::sync::atomic::Ordering;
    std::thread::spawn(move || {
        let Some(device) = DEVICE.lock().expect("lock").as_ref().map(|d| d.device) else { return };
        let mut id: *mut c_void = std::ptr::null_mut();
        // SAFETY: our device; the IOProc only reads the buffers it's given.
        let err = unsafe { AudioDeviceCreateIOProcID(device, record, std::ptr::null_mut(), &mut id) };
        if err != 0 {
            return lanes_core::logging::warn(format!("microphone: can't read \"{NAME}\" here ({err})"));
        }
        let started = Instant::now();
        // SAFETY: the IOProc made above.
        let err = unsafe { AudioDeviceStart(device, id) };
        lanes_core::logging::info(format!(
            "microphone: reading \"{NAME}\" here: start {err} after {} ms",
            started.elapsed().as_millis()
        ));
        while running.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_secs(5));
            let (peak, calls) = (PEAK.swap(0, Ordering::Relaxed), CALLS.swap(0, Ordering::Relaxed));
            lanes_core::logging::info(format!(
                "microphone: \"{NAME}\" gives {calls} buffers, peak {:.3}",
                peak as f32 / 1000.0
            ));
        }
        // SAFETY: stops and removes the IOProc made above.
        unsafe {
            AudioDeviceStop(device, id);
            AudioDeviceDestroyIOProcID(device, id);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// On a Mac that allows Lanes "System Audio Recording": a tone played into the tap comes
    /// out of "Lanes Microphone" when its input is read (here by this process, with an IOProc as
    /// in Apple's tap sample). Informational on CI.
    #[test]
    #[ignore]
    fn lanes_microphone_carries_a_tone() {
        use std::sync::atomic::Ordering;
        let mut mic = match TapMic::open() {
            Ok(m) => m,
            Err(e) => return eprintln!("Lanes Microphone not made: {e:#}"),
        };
        eprintln!("input streams: {:?}", input_streams());
        let mut phase = 0u32;
        for _ in 0..200 {
            let piece: Vec<i16> = (0..480)
                .flat_map(|_| {
                    phase += 1;
                    let v = ((phase as f32 / 48_000.0 * 440.0 * std::f32::consts::TAU).sin() * 9000.0) as i16;
                    [v, v]
                })
                .collect();
            mic.play(&piece);
            std::thread::sleep(Duration::from_millis(10));
        }
        let (peak, calls) = (PEAK.load(Ordering::Relaxed), CALLS.load(Ordering::Relaxed));
        eprintln!("Lanes Microphone: {calls} input callbacks, peak {:.3}", peak as f32 / 1000.0);
        assert!(calls > 0, "the device delivered nothing");
        assert!(peak > 50, "silence from {NAME}");
    }
}
