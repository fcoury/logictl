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
type CFDictionaryRef = *const c_void;
type CFRunLoopRef = *const c_void;
type IOHIDManagerRef = *mut c_void;
type IOHIDDeviceRef = *mut c_void;
type IOReturn = i32;

const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;
const K_CF_NUMBER_SINT32_TYPE: isize = 3;
const K_IO_HID_OPTIONS_TYPE_NONE: u32 = 0;

type IOHIDDeviceCallback = extern "C" fn(
    context: *mut c_void,
    result: IOReturn,
    sender: *mut c_void,
    device: IOHIDDeviceRef,
);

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
    ) -> CFDictionaryRef;
    fn CFRelease(cf: CFTypeRef);
    fn CFRunLoopGetCurrent() -> CFRunLoopRef;
    fn CFRunLoopRun();
}

#[link(name = "IOKit", kind = "framework")]
unsafe extern "C" {
    fn IOHIDManagerCreate(allocator: CFAllocatorRef, options: u32) -> IOHIDManagerRef;
    fn IOHIDManagerSetDeviceMatching(manager: IOHIDManagerRef, matching: CFDictionaryRef);
    fn IOHIDManagerRegisterDeviceMatchingCallback(
        manager: IOHIDManagerRef,
        callback: IOHIDDeviceCallback,
        context: *mut c_void,
    );
    fn IOHIDManagerScheduleWithRunLoop(
        manager: IOHIDManagerRef,
        run_loop: CFRunLoopRef,
        run_loop_mode: CFStringRef,
    );
    fn IOHIDManagerOpen(manager: IOHIDManagerRef, options: u32) -> IOReturn;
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

extern "C" fn on_logitech_hid_matched(
    context: *mut c_void,
    _result: IOReturn,
    _sender: *mut c_void,
    _device: IOHIDDeviceRef,
) {
    if !context.is_null() {
        let state = unsafe { &*(context as *const TriggerState) };
        state.bump();
    }
}

fn timestamp_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Runs a zero-CPU-idle native macOS IOKit `IOHIDManager` event loop that watches for
/// Logitech (`0x046d`) USB HID device arrivals (such as KVM / USB switch reconnects)
/// and invokes `on_trigger` after a quiet debounce window.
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

            // Wait for the burst of HID interface arrivals (e.g. 9 interfaces across
            // POWERPLAY + Litra Glow on a KVM switch) to finish settling.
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
            println!("[{}] Logitech USB device arrived — applying config...", timestamp_secs());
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

    // Build IOHIDManager matching dictionary: { "VendorID": 0x046d }
    unsafe {
        let manager = IOHIDManagerCreate(kCFAllocatorDefault, K_IO_HID_OPTIONS_TYPE_NONE);
        if manager.is_null() {
            bail!("IOHIDManagerCreate returned null");
        }

        let key_cstr = CString::new("VendorID")?;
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
        let dict = CFDictionaryCreate(
            kCFAllocatorDefault,
            keys.as_ptr(),
            vals.as_ptr(),
            1,
            &raw const kCFTypeDictionaryKeyCallBacks,
            &raw const kCFTypeDictionaryValueCallBacks,
        );

        IOHIDManagerSetDeviceMatching(manager, dict);
        CFRelease(dict);
        CFRelease(val);
        CFRelease(key);

        // Keep `state` alive for the lifetime of the run loop.
        let ctx_ptr = Arc::into_raw(state) as *mut c_void;
        IOHIDManagerRegisterDeviceMatchingCallback(manager, on_logitech_hid_matched, ctx_ptr);
        IOHIDManagerScheduleWithRunLoop(manager, CFRunLoopGetCurrent(), kCFRunLoopDefaultMode);

        let open_res = IOHIDManagerOpen(manager, K_IO_HID_OPTIONS_TYPE_NONE);
        if open_res != 0 {
            bail!("IOHIDManagerOpen failed with IOReturn 0x{:08x}", open_res);
        }

        println!(
            "[{}] Watching for Logitech (0x{:04x}) USB arrivals (debounce {}ms)...",
            timestamp_secs(),
            LOGITECH_VID,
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
