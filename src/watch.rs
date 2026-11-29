use std::{
    ffi::{CString, c_void},
    path::PathBuf,
    sync::{Arc, Condvar, Mutex},
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::{Result, bail};

use crate::transport::LOGITECH_VID;

type CFTypeRef = *const c_void;
type CFAllocatorRef = *const c_void;
type CFStringRef = *const c_void;
type CFNumberRef = *const c_void;
type CFMutableDictionaryRef = *mut c_void;
type CFRunLoopRef = *const c_void;
type CFRunLoopSourceRef = *const c_void;
type IONotificationPortRef = *mut c_void;
type IOIterator = u32;
type IOObject = u32;
type IOReturn = i32;

const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;
const K_CF_NUMBER_SINT32_TYPE: isize = 3;
const K_IO_MAIN_PORT_DEFAULT: u32 = 0;

type IOServiceMatchingCallback = extern "C" fn(refcon: *mut c_void, iterator: IOIterator);

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    static kCFAllocatorDefault: CFAllocatorRef;
    static kCFRunLoopDefaultMode: CFStringRef;
    static kCFTypeDictionaryKeyCallBacks: c_void;
    static kCFTypeDictionaryValueCallBacks: c_void;

    fn CFStringCreateWithCString(
        alloc: CFAllocatorRef,
        c_str: *const i8,
        encoding: u32,
    ) -> CFStringRef;
    fn CFNumberCreate(
        allocator: CFAllocatorRef,
        the_type: isize,
        value_ptr: *const c_void,
    ) -> CFNumberRef;
    fn CFDictionaryCreate(
        allocator: CFAllocatorRef,
        keys: *const CFTypeRef,
        values: *const CFTypeRef,
        num_values: isize,
        key_callbacks: *const c_void,
        value_callbacks: *const c_void,
    ) -> CFTypeRef;
    fn CFDictionarySetValue(
        dict: CFMutableDictionaryRef,
        key: CFTypeRef,
        value: CFTypeRef,
    );
    fn CFRelease(cf: CFTypeRef);
    fn CFRunLoopGetCurrent() -> CFRunLoopRef;
    fn CFRunLoopAddSource(rl: CFRunLoopRef, source: CFRunLoopSourceRef, mode: CFStringRef);
    fn CFRunLoopRun();
}

#[link(name = "IOKit", kind = "framework")]
unsafe extern "C" {
    fn IONotificationPortCreate(main_port: u32) -> IONotificationPortRef;
    fn IONotificationPortGetRunLoopSource(notify: IONotificationPortRef) -> CFRunLoopSourceRef;
    fn IOServiceMatching(name: *const i8) -> CFMutableDictionaryRef;
    fn IOServiceAddMatchingNotification(
        notify_port: IONotificationPortRef,
        notification_type: *const i8,
        matching: CFMutableDictionaryRef,
        callback: IOServiceMatchingCallback,
        refcon: *mut c_void,
        notification: *mut IOIterator,
    ) -> IOReturn;
    fn IOIteratorNext(iterator: IOIterator) -> IOObject;
    fn IOObjectRelease(object: IOObject) -> IOReturn;
}

struct TriggerState {
    generation: Mutex<u64>,
    cvar: Condvar,
}

impl TriggerState {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            generation: Mutex::new(0),
            cvar: Condvar::new(),
        })
    }

    fn bump(&self) {
        if let Ok(mut g) = self.generation.lock() {
            *g = g.wrapping_add(1);
            self.cvar.notify_one();
        }
    }
}

fn drain_iterator(iterator: IOIterator) -> usize {
    let mut count = 0usize;
    unsafe {
        loop {
            let service = IOIteratorNext(iterator);
            if service == 0 {
                break;
            }
            IOObjectRelease(service);
            count += 1;
        }
    }
    count
}

extern "C" fn on_usb_device_matched(refcon: *mut c_void, iterator: IOIterator) {
    let count = drain_iterator(iterator);
    if count > 0 && !refcon.is_null() {
        let state = unsafe { &*(refcon as *const TriggerState) };
        state.bump();
    }
}

fn timestamp_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Runs a zero-CPU-idle native macOS IOKit `IOServiceAddMatchingNotification` loop watching
/// `IOUSBHostDevice` arrivals for Logitech (`idVendor == 0x046d`). Does not require Input
/// Monitoring permissions and fires immediately whenever a KVM / USB switch reconnects
/// POWERPLAY or Litra Glow.
pub fn run_hotplug_watcher<F>(debounce_ms: u64, on_trigger: F) -> Result<()>
where
    F: Fn() -> bool + Send + 'static,
{
    let state = TriggerState::new();
    let worker_state = Arc::clone(&state);
    let debounce = Duration::from_millis(debounce_ms);

    thread::spawn(move || {
        let mut last_applied = 0u64;
        loop {
            let mut generation = {
                let mut guard = match worker_state.generation.lock() {
                    Ok(g) => g,
                    Err(p) => p.into_inner(),
                };
                while *guard == last_applied {
                    guard = match worker_state.cvar.wait(guard) {
                        Ok(g) => g,
                        Err(p) => p.into_inner(),
                    };
                }
                *guard
            };

            // Wait for USB hub + POWERPLAY + Litra Glow arrival burst to settle.
            loop {
                thread::sleep(debounce);
                let current = *worker_state
                    .generation
                    .lock()
                    .unwrap_or_else(|p| p.into_inner());
                if current == generation {
                    break;
                }
                generation = current;
            }

            last_applied = generation;
            println!(
                "[{}] Logitech USB device arrived — applying config...",
                timestamp_secs()
            );
            let all_ok = on_trigger();
            if !all_ok {
                // Wireless mouse link can take ~1-2s to wake after receiver reconnect; retry once.
                thread::sleep(Duration::from_millis(1500));
                println!(
                    "[{}] Retrying apply after wireless settle...",
                    timestamp_secs()
                );
                let _ = on_trigger();
            }
        }
    });

    unsafe {
        let notify_port = IONotificationPortCreate(K_IO_MAIN_PORT_DEFAULT);
        if notify_port.is_null() {
            bail!("IONotificationPortCreate returned null");
        }
        let run_loop_source = IONotificationPortGetRunLoopSource(notify_port);
        if run_loop_source.is_null() {
            bail!("IONotificationPortGetRunLoopSource returned null");
        }
        CFRunLoopAddSource(CFRunLoopGetCurrent(), run_loop_source, kCFRunLoopDefaultMode);

        let class_name = CString::new("IOUSBHostDevice")?;
        let matching = IOServiceMatching(class_name.as_ptr());
        if matching.is_null() {
            bail!("IOServiceMatching(IOUSBHostDevice) returned null");
        }

        let prop_match_key_cstr = CString::new("IOPropertyMatch")?;
        let prop_match_key = CFStringCreateWithCString(
            kCFAllocatorDefault,
            prop_match_key_cstr.as_ptr(),
            K_CF_STRING_ENCODING_UTF8,
        );
        let key_cstr = CString::new("idVendor")?;
        let key = CFStringCreateWithCString(
            kCFAllocatorDefault,
            key_cstr.as_ptr(),
            K_CF_STRING_ENCODING_UTF8,
        );
        let vid: i32 = i32::from(LOGITECH_VID);
        let val = CFNumberCreate(
            kCFAllocatorDefault,
            K_CF_NUMBER_SINT32_TYPE,
            (&raw const vid).cast::<c_void>(),
        );
        let keys = [key];
        let vals = [val];
        let prop_dict = CFDictionaryCreate(
            kCFAllocatorDefault,
            keys.as_ptr(),
            vals.as_ptr(),
            1,
            &raw const kCFTypeDictionaryKeyCallBacks,
            &raw const kCFTypeDictionaryValueCallBacks,
        );
        CFDictionarySetValue(matching, prop_match_key, prop_dict);
        CFRelease(prop_dict);
        CFRelease(val);
        CFRelease(key);
        CFRelease(prop_match_key);

        let notif_type = CString::new("IOServiceFirstMatch")?;
        let mut iterator: IOIterator = 0;

        // Keep `state` alive for the lifetime of the run loop.
        let ctx_ptr = Arc::into_raw(Arc::clone(&state)) as *mut c_void;
        // Note: IOServiceAddMatchingNotification consumes one reference to `matching`.
        let kr = IOServiceAddMatchingNotification(
            notify_port,
            notif_type.as_ptr(),
            matching,
            on_usb_device_matched,
            ctx_ptr,
            &raw mut iterator,
        );
        if kr != 0 {
            bail!(
                "IOServiceAddMatchingNotification failed with IOReturn 0x{:08x}",
                kr
            );
        }

        // Arm the notification by draining already-attached devices; trigger once if any exist.
        let initial = drain_iterator(iterator);
        if initial > 0 {
            state.bump();
        }

        println!(
            "[{}] Watching IOUSBHostDevice arrivals for Logitech (0x{:04x}, initial={}, debounce={}ms)...",
            timestamp_secs(),
            LOGITECH_VID,
            initial,
            debounce_ms
        );
        CFRunLoopRun();
    }

    Ok(())
}

/// Helper to keep config path ownership ergonomic for callers.
pub fn watch_with_config<F>(config_path: Option<PathBuf>, debounce_ms: u64, apply_fn: F) -> Result<()>
where
    F: Fn(Option<&std::path::Path>) -> bool + Send + 'static,
{
    run_hotplug_watcher(debounce_ms, move || apply_fn(config_path.as_deref()))
}
