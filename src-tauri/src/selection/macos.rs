use crate::selection::{normalize_selected_text, SelectionControl, SelectionPayload, SelectionSignal};
use objc2::runtime::AnyObject;
use std::collections::VecDeque;
use std::ffi::{c_char, c_void, CStr};
use std::io::Write;
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

type CFTypeRef = *const c_void;
type CFStringRef = *const c_void;
type CFArrayRef = *const c_void;
type CFDictionaryRef = *const c_void;
type CFNumberRef = *const c_void;
type CFRunLoopRef = *const c_void;
type CFRunLoopSourceRef = *const c_void;
type CFMachPortRef = *const c_void;
type AXUIElementRef = *const c_void;
type CGEventRef = *const c_void;
type CGEventSourceRef = *const c_void;
type CGEventTapProxy = *const c_void;
type CGEventMask = u64;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct CGPoint {
    x: f64,
    y: f64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct CGSize {
    width: f64,
    height: f64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct CGRect {
    origin: CGPoint,
    size: CGSize,
}

const K_CG_HID_EVENT_TAP: u32 = 0;
const K_CG_HEAD_INSERT_EVENT_TAP: u32 = 0;
const K_CG_EVENT_TAP_OPTION_LISTEN_ONLY: u32 = 1;
const K_CG_EVENT_LEFT_MOUSE_DOWN: u32 = 1;
const K_CG_EVENT_LEFT_MOUSE_UP: u32 = 2;
const K_CG_EVENT_RIGHT_MOUSE_DOWN: u32 = 3;
const K_CG_EVENT_SCROLL_WHEEL: u32 = 22;
const K_CG_EVENT_KEY_DOWN: u32 = 10;
/// CGEventField::kCGKeyboardEventKeycode
const K_CG_KEYBOARD_EVENT_KEYCODE: u32 = 9;
/// CGEventField::kCGEventSourceUserData
const K_CG_EVENT_SOURCE_USER_DATA: u32 = 42;
/// Tag stamped onto PickBar's synthetic Cmd+C / Cmd+V events so the HID tap can
/// distinguish PickBar's probe from the user's own physical Cmd+C / Ctrl+C.
const PICKBAR_SYNTHETIC_EVENT_TAG: i64 = 0x5049_434B_4241_5231;
/// kVK_ANSI_C
const K_VK_ANSI_C: i64 = 8;
/// kVK_Escape
const K_VK_ESCAPE: i64 = 0x35;
const K_CG_EVENT_TAP_DISABLED_BY_TIMEOUT: u32 = 0xFFFF_FFFE;
const K_CG_EVENT_TAP_DISABLED_BY_USER_INPUT: u32 = 0xFFFF_FFFF;
const K_CG_EVENT_FLAG_MASK_SHIFT: u64 = 0x0002_0000;
const K_CG_EVENT_FLAG_MASK_CONTROL: u64 = 0x0004_0000;
const K_CG_EVENT_FLAG_MASK_ALTERNATE: u64 = 0x0008_0000;
const K_CG_EVENT_FLAG_MASK_COMMAND: u64 = 0x0010_0000;
/// CGEventSourceStateID::kCGEventSourceStatePrivate (-1)
const K_CG_EVENT_SOURCE_STATE_PRIVATE: i32 = -1;
/// CGEventSourceStateID::kCGEventSourceStateHIDSystemState (1)
const K_CG_EVENT_SOURCE_STATE_HID_SYSTEM_STATE: i32 = 1;
const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;
const K_CF_NUMBER_SINT32_TYPE: i32 = 3;
const K_CG_WINDOW_LIST_OPTION_ON_SCREEN_ONLY: u32 = 1 << 0;
const K_CG_WINDOW_LIST_EXCLUDE_DESKTOP_ELEMENTS: u32 = 1 << 4;

/// Safety budget for multi-UTI NSPasteboard snapshotting (matches Windows 32 MB guard).
const MAX_CLIPBOARD_SNAPSHOT_BYTES: usize = 32 * 1024 * 1024;
const MAX_POISONED_AX_ENTRIES: usize = 16;

static TAP_RUNLOOP: AtomicUsize = AtomicUsize::new(0);
static STOP_TAP: AtomicBool = AtomicBool::new(false);
static PERMISSION_ALERT_OPEN: AtomicBool = AtomicBool::new(false);
static EVENT_GEN: AtomicU64 = AtomicU64::new(0);
static USER_MANUAL_COPY_GEN: AtomicU64 = AtomicU64::new(0);

#[link(name = "ApplicationServices", kind = "framework")]
extern "C" {
    static kAXTrustedCheckOptionPrompt: CFStringRef;
    fn AXIsProcessTrusted() -> bool;
    fn AXIsProcessTrustedWithOptions(options: CFDictionaryRef) -> u8;
    fn AXUIElementCreateSystemWide() -> AXUIElementRef;
    fn AXUIElementCopyElementAtPosition(
        application: AXUIElementRef,
        x: f32,
        y: f32,
        element: *mut AXUIElementRef,
    ) -> i32;
    fn AXUIElementCopyAttributeValue(
        element: AXUIElementRef,
        attribute: CFStringRef,
        value: *mut CFTypeRef,
    ) -> i32;
    fn AXUIElementCopyParameterizedAttributeValue(
        element: AXUIElementRef,
        attribute: CFStringRef,
        parameter: CFTypeRef,
        value: *mut CFTypeRef,
    ) -> i32;
    fn AXValueGetValue(value: CFTypeRef, the_type: u32, value_ptr: *mut c_void) -> bool;
}

/// AXValueType::kAXValueTypeCGPoint
const K_AX_VALUE_CGPOINT_TYPE: u32 = 1;
/// AXValueType::kAXValueTypeCGSize
const K_AX_VALUE_CGSIZE_TYPE: u32 = 2;
/// AXValueType::kAXValueTypeCGRect
const K_AX_VALUE_CGRECT_TYPE: u32 = 3;
/// AXValueType::kAXValueTypeCFRange
const K_AX_VALUE_CFRANGE_TYPE: u32 = 4;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct CFRange {
    location: isize,
    length: isize,
}

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGEventTapCreate(
        tap: u32,
        place: u32,
        options: u32,
        events_of_interest: CGEventMask,
        callback: extern "C" fn(CGEventTapProxy, u32, CGEventRef, *mut c_void) -> CGEventRef,
        user_info: *mut c_void,
    ) -> CFMachPortRef;
    fn CGEventTapEnable(tap: CFMachPortRef, enable: bool);
    fn CGEventGetLocation(event: CGEventRef) -> CGPoint;
    fn CGEventGetFlags(event: CGEventRef) -> u64;
    fn CGEventGetIntegerValueField(event: CGEventRef, field: u32) -> i64;
    fn CGEventSetIntegerValueField(event: CGEventRef, field: u32, value: i64);
    fn CGEventCreate(source: *const c_void) -> CGEventRef;
    fn CGEventSourceCreate(state_id: i32) -> CGEventSourceRef;
    fn CGEventSourceFlagsState(state_id: i32) -> u64;
    fn CGEventCreateKeyboardEvent(
        source: *const c_void,
        virtual_key: u16,
        key_down: bool,
    ) -> CGEventRef;
    fn CGEventSetFlags(event: CGEventRef, flags: u64);
    fn CGEventPost(tap: u32, event: CGEventRef);
    fn CGWindowListCopyWindowInfo(option: u32, relative_to_window: u32) -> CFArrayRef;
    fn CGRectMakeWithDictionaryRepresentation(dict: CFDictionaryRef, rect: *mut CGRect) -> bool;
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    static kCFBooleanTrue: CFTypeRef;
    static kCFTypeDictionaryKeyCallBacks: c_void;
    static kCFTypeDictionaryValueCallBacks: c_void;
    fn CFRelease(cf: CFTypeRef);
    fn CFGetTypeID(cf: CFTypeRef) -> usize;
    fn CFBooleanGetTypeID() -> usize;
    fn CFBooleanGetValue(boolean: CFTypeRef) -> u8;
    fn CFArrayGetCount(the_array: CFArrayRef) -> isize;
    fn CFArrayGetValueAtIndex(the_array: CFArrayRef, idx: isize) -> *const c_void;
    fn CFDictionaryCreate(
        allocator: *const c_void,
        keys: *const *const c_void,
        values: *const *const c_void,
        num_values: isize,
        key_callbacks: *const c_void,
        value_callbacks: *const c_void,
    ) -> CFDictionaryRef;
    fn CFDictionaryGetValue(the_dict: CFDictionaryRef, key: *const c_void) -> *const c_void;
    fn CFNumberGetValue(number: CFNumberRef, the_type: i32, value_ptr: *mut c_void) -> bool;
    fn CFStringCreateWithCString(
        alloc: *const c_void,
        c_str: *const c_char,
        encoding: u32,
    ) -> CFStringRef;
    fn CFStringCreateWithBytes(
        alloc: *const c_void,
        bytes: *const u8,
        num_bytes: isize,
        encoding: u32,
        is_external_representation: u8,
    ) -> CFStringRef;
    fn CFStringGetCStringPtr(the_string: CFStringRef, encoding: u32) -> *const c_char;
    fn CFStringGetLength(the_string: CFStringRef) -> isize;
    fn CFStringGetMaximumSizeForEncoding(length: isize, encoding: u32) -> isize;
    fn CFStringGetCString(
        the_string: CFStringRef,
        buffer: *mut c_char,
        buffer_size: isize,
        encoding: u32,
    ) -> bool;
    fn CFMachPortCreateRunLoopSource(
        allocator: *const c_void,
        port: CFMachPortRef,
        order: isize,
    ) -> CFRunLoopSourceRef;
    fn CFRunLoopGetCurrent() -> CFRunLoopRef;
    fn CFRunLoopAddSource(rl: CFRunLoopRef, source: CFRunLoopSourceRef, mode: CFStringRef);
    fn CFRunLoopRun();
    fn CFRunLoopStop(rl: CFRunLoopRef);
    static kCFRunLoopCommonModes: CFStringRef;
}

enum MacHookAction {
    SelectionCandidate {
        x: i32,
        y: i32,
        down_x: i32,
        down_y: i32,
        gen_id: u64,
    },
    OutsideClick,
    /// Wheel / trackpad scroll outside PickBar (dismisses toolbar only).
    ScrollOutside,
    /// Escape key pressed while the OCR overlay may be active.
    Escape,
}

struct TapContext {
    tx: mpsc::Sender<MacHookAction>,
    tap: CFMachPortRef,
    down_pos: Option<(f64, f64)>,
    down_time: Option<Instant>,
    down_in_self: bool,
    last_up_pos: Option<(f64, f64)>,
    last_up_time: Option<Instant>,
}

pub fn is_accessibility_trusted() -> bool {
    unsafe { AXIsProcessTrusted() }
}

/// Trigger macOS's official system TCC Accessibility prompt (`AXIsProcessTrustedWithOptions`)
/// so the native `“PickBar”想要使用辅助功能特性控制这台电脑` dialog pops up automatically.
pub fn prompt_accessibility_permission() -> bool {
    unsafe {
        let keys: [*const c_void; 1] = [kAXTrustedCheckOptionPrompt];
        let vals: [*const c_void; 1] = [kCFBooleanTrue];
        let opts = CFDictionaryCreate(
            ptr::null(),
            keys.as_ptr(),
            vals.as_ptr(),
            1,
            &kCFTypeDictionaryKeyCallBacks as *const c_void,
            &kCFTypeDictionaryValueCallBacks as *const c_void,
        );
        if !opts.is_null() {
            let trusted = AXIsProcessTrustedWithOptions(opts) != 0;
            CFRelease(opts);
            trusted
        } else {
            AXIsProcessTrusted()
        }
    }
}

/// Check whether macOS `tccd` is currently displaying a native system permission modal
/// (`UniversalAccessAuthWarn`, `UserNotificationCenter`, `CoreServicesUIAgent`, or `SecurityAgent`).
/// Note: `kCGWindowOwnerName` is always readable without Screen Recording permission.
pub fn is_system_tcc_dialog_visible() -> bool {
    unsafe {
        let arr = CGWindowListCopyWindowInfo(
            K_CG_WINDOW_LIST_OPTION_ON_SCREEN_ONLY | K_CG_WINDOW_LIST_EXCLUDE_DESKTOP_ELEMENTS,
            0,
        );
        if arr.is_null() {
            return false;
        }
        let k_owner = make_cf_string(b"kCGWindowOwnerName\0");
        let k_bounds = make_cf_string(b"kCGWindowBounds\0");
        let count = CFArrayGetCount(arr);
        let mut visible = false;

        for i in 0..count {
            let dict = CFArrayGetValueAtIndex(arr, i) as CFDictionaryRef;
            if dict.is_null() {
                continue;
            }
            let owner_val = CFDictionaryGetValue(dict, k_owner as *const c_void) as CFStringRef;
            let Some(owner) = cf_string_to_rust(owner_val) else {
                continue;
            };
            if !matches!(
                owner.as_str(),
                "UniversalAccessAuthWarn"
                    | "UserNotificationCenter"
                    | "CoreServicesUIAgent"
                    | "SecurityAgent"
            ) {
                continue;
            }
            let bounds_val =
                CFDictionaryGetValue(dict, k_bounds as *const c_void) as CFDictionaryRef;
            if !bounds_val.is_null() {
                let mut rect = CGRect::default();
                if CGRectMakeWithDictionaryRepresentation(bounds_val, &mut rect)
                    && rect.size.width >= 80.0
                    && rect.size.height >= 60.0
                {
                    visible = true;
                    break;
                }
            }
        }

        if !k_owner.is_null() {
            CFRelease(k_owner);
        }
        if !k_bounds.is_null() {
            CFRelease(k_bounds);
        }
        CFRelease(arr);
        visible
    }
}

/// Present a native AppKit `NSAlert` permission dialog on the main thread when macOS `tccd`
/// suppresses a repeated system popup (e.g., after a local rebuild with a stale signature
/// or a prior denial), jumping directly to the corresponding System Settings Privacy pane.
pub fn show_native_permission_alert_on_main_thread(
    title: &str,
    message: &str,
    settings_pane_url: &str,
) {
    if PERMISSION_ALERT_OPEN
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return;
    }

    let should_open_settings = unsafe {
        let pool: *mut AnyObject = objc2::msg_send![objc2::class!(NSAutoreleasePool), new];
        let ns_app: *mut AnyObject =
            objc2::msg_send![objc2::class!(NSApplication), sharedApplication];
        if !ns_app.is_null() {
            let _: () = objc2::msg_send![ns_app, activateIgnoringOtherApps: true];
        }

        let alert: *mut AnyObject = objc2::msg_send![objc2::class!(NSAlert), new];
        let mut open_clicked = false;
        if !alert.is_null() {
            let cf_title = make_cf_string_from_str(title);
            let cf_msg = make_cf_string_from_str(message);
            let cf_btn_open = make_cf_string_from_str("打开系统设置");
            let cf_btn_later = make_cf_string_from_str("稍后");

            if !cf_title.is_null() {
                let _: () = objc2::msg_send![alert, setMessageText: cf_title as *mut AnyObject];
            }
            if !cf_msg.is_null() {
                let _: () = objc2::msg_send![alert, setInformativeText: cf_msg as *mut AnyObject];
            }
            if !cf_btn_open.is_null() {
                let _: *mut AnyObject =
                    objc2::msg_send![alert, addButtonWithTitle: cf_btn_open as *mut AnyObject];
            }
            if !cf_btn_later.is_null() {
                let _: *mut AnyObject =
                    objc2::msg_send![alert, addButtonWithTitle: cf_btn_later as *mut AnyObject];
            }

            // NSAlertFirstButtonReturn == 1000
            let resp: isize = objc2::msg_send![alert, runModal];
            open_clicked = resp == 1000;

            if !cf_btn_later.is_null() {
                CFRelease(cf_btn_later);
            }
            if !cf_btn_open.is_null() {
                CFRelease(cf_btn_open);
            }
            if !cf_msg.is_null() {
                CFRelease(cf_msg);
            }
            if !cf_title.is_null() {
                CFRelease(cf_title);
            }
            let _: () = objc2::msg_send![alert, release];
        }
        if !pool.is_null() {
            let _: () = objc2::msg_send![pool, drain];
        }
        open_clicked
    };

    PERMISSION_ALERT_OPEN.store(false, Ordering::SeqCst);
    if should_open_settings {
        let _ = std::process::Command::new("open")
            .arg(settings_pane_url)
            .spawn();
    }
}

/// Append a sanitized lifecycle event to a local debug log. Never records the
/// selected text itself, only which stage of the selection pipeline was reached.
///
/// Opt-in: the selection event tap sees every mouse-up, so logging by default
/// would add a filesystem write to the normal input path. Set
/// `PICKBAR_DEBUG_SELECTION=1` when troubleshooting permissions or selection.
pub(crate) fn debug_log(msg: &str) {
    if std::env::var_os("PICKBAR_DEBUG_SELECTION").is_none() {
        return;
    }
    let Ok(home) = std::env::var("HOME") else { return };
    let path = std::path::Path::new(&home)
        .join("Library/Application Support/com.pickbar.desktop/selection-debug.log");
    if let Ok(meta) = std::fs::metadata(&path) {
        if meta.len() > 200_000 {
            let _ = std::fs::remove_file(&path);
        }
    }
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(f, "{} {}", ts, msg);
    }
}

fn make_cf_string(cstr_with_nul: &[u8]) -> CFStringRef {
    unsafe {
        CFStringCreateWithCString(
            ptr::null(),
            cstr_with_nul.as_ptr() as *const c_char,
            K_CF_STRING_ENCODING_UTF8,
        )
    }
}

fn make_cf_string_from_str(s: &str) -> CFStringRef {
    unsafe {
        CFStringCreateWithBytes(
            ptr::null(),
            s.as_ptr(),
            s.len() as isize,
            K_CF_STRING_ENCODING_UTF8,
            0,
        )
    }
}

/// Inspect topmost visible on-screen window under `(x, y)` to check whether it belongs to PickBar.
fn is_point_in_own_process(x: f64, y: f64) -> bool {
    unsafe {
        let arr = CGWindowListCopyWindowInfo(
            K_CG_WINDOW_LIST_OPTION_ON_SCREEN_ONLY | K_CG_WINDOW_LIST_EXCLUDE_DESKTOP_ELEMENTS,
            0,
        );
        if arr.is_null() {
            return false;
        }
        let k_pid = make_cf_string(b"kCGWindowOwnerPID\0");
        let k_bounds = make_cf_string(b"kCGWindowBounds\0");
        let k_alpha = make_cf_string(b"kCGWindowAlpha\0");
        let own_pid = std::process::id() as i32;

        let count = CFArrayGetCount(arr);
        let mut hit_own = false;
        for i in 0..count {
            let dict = CFArrayGetValueAtIndex(arr, i) as CFDictionaryRef;
            if dict.is_null() {
                continue;
            }
            let bounds_val = CFDictionaryGetValue(dict, k_bounds as *const c_void) as CFDictionaryRef;
            if bounds_val.is_null() {
                continue;
            }
            let mut rect = CGRect::default();
            if !CGRectMakeWithDictionaryRepresentation(bounds_val, &mut rect) {
                continue;
            }
            if rect.size.width <= 1.0 || rect.size.height <= 1.0 {
                continue;
            }
            // Skip invisible overlays
            let alpha_val = CFDictionaryGetValue(dict, k_alpha as *const c_void) as CFNumberRef;
            if !alpha_val.is_null() {
                let mut alpha_i: i32 = 1;
                if CFNumberGetValue(
                    alpha_val,
                    K_CF_NUMBER_SINT32_TYPE,
                    &mut alpha_i as *mut i32 as *mut c_void,
                ) && alpha_i == 0
                {
                    continue;
                }
            }
            let inside = x >= rect.origin.x
                && x <= rect.origin.x + rect.size.width
                && y >= rect.origin.y
                && y <= rect.origin.y + rect.size.height;
            if inside {
                let pid_val = CFDictionaryGetValue(dict, k_pid as *const c_void) as CFNumberRef;
                if !pid_val.is_null() {
                    let mut pid: i32 = 0;
                    if CFNumberGetValue(
                        pid_val,
                        K_CF_NUMBER_SINT32_TYPE,
                        &mut pid as *mut i32 as *mut c_void,
                    ) {
                        hit_own = pid == own_pid;
                    }
                }
                break;
            }
        }

        if !k_pid.is_null() {
            CFRelease(k_pid);
        }
        if !k_bounds.is_null() {
            CFRelease(k_bounds);
        }
        if !k_alpha.is_null() {
            CFRelease(k_alpha);
        }
        CFRelease(arr);
        hit_own
    }
}

extern "C" fn event_tap_callback(
    _proxy: CGEventTapProxy,
    event_type: u32,
    event: CGEventRef,
    user_info: *mut c_void,
) -> CGEventRef {
    if user_info.is_null() {
        return event;
    }
    let ctx = unsafe { &mut *(user_info as *mut TapContext) };

    // macOS silently disables a HID event tap when its callback takes too long
    // (or on user-input events). Without re-enabling it the selection listener
    // dies permanently after the first slowdown while still reporting "OK".
    if event_type == K_CG_EVENT_TAP_DISABLED_BY_TIMEOUT
        || event_type == K_CG_EVENT_TAP_DISABLED_BY_USER_INPUT
    {
        debug_log("event tap disabled -> re-enable");
        if !ctx.tap.is_null() {
            unsafe { CGEventTapEnable(ctx.tap, true) };
        }
        return event;
    }

    let loc = unsafe { CGEventGetLocation(event) };

    match event_type {
        K_CG_EVENT_LEFT_MOUSE_DOWN => {
            let in_self = is_point_in_own_process(loc.x, loc.y);
            ctx.down_in_self = in_self;
            ctx.down_pos = Some((loc.x, loc.y));
            ctx.down_time = Some(Instant::now());
            if !in_self {
                EVENT_GEN.fetch_add(1, Ordering::SeqCst);
                let _ = ctx.tx.send(MacHookAction::OutsideClick);
            }
        }
        K_CG_EVENT_LEFT_MOUSE_UP => {
            let was_in_self = ctx.down_in_self;
            let down = ctx.down_pos.take();
            let down_time = ctx.down_time.take();
            ctx.down_in_self = false;

            let now = Instant::now();
            let held_ms = down_time
                .map(|t| now.duration_since(t).as_millis() as u64)
                .unwrap_or(0);
            let is_drag = down
                .map(|(dx, dy)| (loc.x - dx).hypot(loc.y - dy) >= 12.0 && held_ms >= 65)
                .unwrap_or(false);
            let is_dbl = match (ctx.last_up_pos, ctx.last_up_time) {
                (Some((px, py)), Some(pt)) => {
                    now.duration_since(pt).as_millis() <= 420
                        && (loc.x - px).hypot(loc.y - py) <= 6.0
                }
                _ => false,
            };
            ctx.last_up_pos = Some((loc.x, loc.y));
            ctx.last_up_time = Some(now);
            debug_log(&format!(
                "mouse up was_in_self={} drag={} dbl={} at=({}, {})",
                was_in_self,
                is_drag,
                is_dbl,
                loc.x.round() as i32,
                loc.y.round() as i32
            ));
            if !was_in_self && !is_point_in_own_process(loc.x, loc.y) && (is_drag || is_dbl) {
                let (down_x, down_y) = down
                    .map(|(dx, dy)| (dx.round() as i32, dy.round() as i32))
                    .unwrap_or((loc.x.round() as i32, loc.y.round() as i32));
                let gen_id = EVENT_GEN.fetch_add(1, Ordering::SeqCst) + 1;
                debug_log("mouse candidate -> worker");
                let _ = ctx.tx.send(MacHookAction::SelectionCandidate {
                    x: loc.x.round() as i32,
                    y: loc.y.round() as i32,
                    down_x,
                    down_y,
                    gen_id,
                });
            }
        }
        K_CG_EVENT_RIGHT_MOUSE_DOWN => {
            if !is_point_in_own_process(loc.x, loc.y) {
                EVENT_GEN.fetch_add(1, Ordering::SeqCst);
                let _ = ctx.tx.send(MacHookAction::OutsideClick);
            }
        }
        K_CG_EVENT_SCROLL_WHEEL => {
            // Scrolling other apps must not dismiss the translation result
            // popup; only the floating selection toolbar is hidden.
            if !is_point_in_own_process(loc.x, loc.y) {
                EVENT_GEN.fetch_add(1, Ordering::SeqCst);
                let _ = ctx.tx.send(MacHookAction::ScrollOutside);
            }
        }
        // Carbon's RegisterEventHotKey does not reliably deliver modifier-less
        // hotkeys (Escape) through the global-shortcut plugin. We already have a
        // listen-only HID event tap, so detect Escape here and let the app cancel
        // the capture overlay. No-op when nothing is being captured.
        K_CG_EVENT_KEY_DOWN => {
            let user_data =
                unsafe { CGEventGetIntegerValueField(event, K_CG_EVENT_SOURCE_USER_DATA) };
            if user_data != PICKBAR_SYNTHETIC_EVENT_TAG {
                let keycode =
                    unsafe { CGEventGetIntegerValueField(event, K_CG_KEYBOARD_EVENT_KEYCODE) };
                if keycode == K_VK_ESCAPE {
                    let _ = ctx.tx.send(MacHookAction::Escape);
                } else if keycode == K_VK_ANSI_C {
                    let flags = unsafe { CGEventGetFlags(event) };
                    if (flags & (K_CG_EVENT_FLAG_MASK_COMMAND | K_CG_EVENT_FLAG_MASK_CONTROL)) != 0
                    {
                        USER_MANUAL_COPY_GEN.fetch_add(1, Ordering::SeqCst);
                        EVENT_GEN.fetch_add(1, Ordering::SeqCst);
                    }
                }
            }
        }
        _ => {}
    }

    event
}

pub fn start_listener(
    control: Arc<SelectionControl>,
    on_signal: Arc<dyn Fn(SelectionSignal) + Send + Sync + 'static>,
) {
    STOP_TAP.store(false, Ordering::SeqCst);
    let (tx, rx) = mpsc::channel::<MacHookAction>();
    debug_log(&format!(
        "start_listener trusted={} enabled={}",
        is_accessibility_trusted(),
        control.enabled.load(Ordering::SeqCst)
    ));

    // Thread 1: CGEventTap loop (polls automatically until Accessibility is granted,
    // so toggling permission ON in System Settings takes effect immediately without restart)
    thread::Builder::new()
        .name("pickbar-macos-tap".to_string())
        .spawn(move || unsafe {
            let ctx = Box::into_raw(Box::new(TapContext {
                tx,
                tap: ptr::null(),
                down_pos: None,
                down_time: None,
                down_in_self: false,
                last_up_pos: None,
                last_up_time: None,
            }));
            let mouse_mask: CGEventMask = (1u64 << K_CG_EVENT_LEFT_MOUSE_DOWN)
                | (1u64 << K_CG_EVENT_LEFT_MOUSE_UP)
                | (1u64 << K_CG_EVENT_RIGHT_MOUSE_DOWN)
                | (1u64 << K_CG_EVENT_SCROLL_WHEEL);
            let mask: CGEventMask = mouse_mask | (1u64 << K_CG_EVENT_KEY_DOWN);

            let mut tap: CFMachPortRef = ptr::null();
            let mut logged_wait = false;
            while !STOP_TAP.load(Ordering::SeqCst) {
                tap = CGEventTapCreate(
                    K_CG_HID_EVENT_TAP,
                    K_CG_HEAD_INSERT_EVENT_TAP,
                    K_CG_EVENT_TAP_OPTION_LISTEN_ONLY,
                    mask,
                    event_tap_callback,
                    ctx as *mut c_void,
                );
                if tap.is_null() {
                    tap = CGEventTapCreate(
                        K_CG_HID_EVENT_TAP,
                        K_CG_HEAD_INSERT_EVENT_TAP,
                        K_CG_EVENT_TAP_OPTION_LISTEN_ONLY,
                        mouse_mask,
                        event_tap_callback,
                        ctx as *mut c_void,
                    );
                }
                if !tap.is_null() {
                    break;
                }
                if !logged_wait {
                    debug_log("waiting for permission to attach CGEventTap");
                    logged_wait = true;
                }
                thread::sleep(Duration::from_millis(1200));
            }

            if tap.is_null() || STOP_TAP.load(Ordering::SeqCst) {
                if !tap.is_null() {
                    CFRelease(tap);
                }
                drop(Box::from_raw(ctx));
                return;
            }

            (*ctx).tap = tap;
            debug_log("CGEventTapCreate OK");
            let source = CFMachPortCreateRunLoopSource(ptr::null(), tap, 0);
            if !source.is_null() {
                let rl = CFRunLoopGetCurrent();
                TAP_RUNLOOP.store(rl as usize, Ordering::SeqCst);
                CFRunLoopAddSource(rl, source, kCFRunLoopCommonModes);
                CGEventTapEnable(tap, true);
                CFRunLoopRun();
                TAP_RUNLOOP.store(0, Ordering::SeqCst);
                CFRelease(source);
            }
            CFRelease(tap);
            drop(Box::from_raw(ctx));
        })
        .ok();

    // Thread 2: Selection worker
    thread::Builder::new()
        .name("pickbar-macos-worker".to_string())
        .spawn(move || {
            while let Ok(action) = rx.recv() {
                match action {
                    MacHookAction::OutsideClick => {
                        on_signal(SelectionSignal::OutsideClick);
                    }
                    MacHookAction::ScrollOutside => {
                        on_signal(SelectionSignal::ScrollOutside);
                    }
                    MacHookAction::Escape => {
                        debug_log("escape key -> cancel capture signal");
                        on_signal(SelectionSignal::Escape);
                    }
                    MacHookAction::SelectionCandidate {
                        x,
                        y,
                        down_x,
                        down_y,
                        gen_id,
                    } => {
                        if !control.enabled.load(Ordering::SeqCst) {
                            debug_log("candidate skipped: selection disabled");
                            continue;
                        }
                        if !is_accessibility_trusted() {
                            debug_log("candidate skipped: missing Accessibility permission");
                            continue;
                        }
                        thread::sleep(Duration::from_millis(55));
                        if EVENT_GEN.load(Ordering::SeqCst) != gen_id {
                            debug_log("candidate aborted: superseded by newer input");
                            continue;
                        }
                        let app_name = read_focused_app_name().unwrap_or_default();
                        if is_app_excluded(&app_name, &control.excluded_apps.lock().unwrap()) {
                            debug_log(&format!("candidate skipped: excluded app `{}`", app_name));
                            continue;
                        }
                        let selected = read_selected_text_macos(Some(((down_x, down_y), (x, y))));
                        if EVENT_GEN.load(Ordering::SeqCst) != gen_id {
                            debug_log("candidate result dropped: superseded during capture");
                            continue;
                        }
                        debug_log(&format!(
                            "read_selected_text {} app=`{}`",
                            if selected.is_some() { "OK" } else { "EMPTY" },
                            app_name
                        ));
                        if let Some((text, editable)) = selected {
                            if let Some(clean) = normalize_selected_text(&text) {
                                debug_log("emit Selected signal");
                                on_signal(SelectionSignal::Selected(SelectionPayload {
                                    text: clean,
                                    x,
                                    y,
                                    editable,
                                    app_name,
                                }));
                            }
                        }
                    }
                }
            }
        })
        .ok();
}

pub fn stop_listener() {
    STOP_TAP.store(true, Ordering::SeqCst);
    let rl = TAP_RUNLOOP.swap(0, Ordering::SeqCst);
    if rl != 0 {
        unsafe {
            CFRunLoopStop(rl as CFRunLoopRef);
        }
    }
}

fn is_app_excluded(app_name: &str, excluded: &[String]) -> bool {
    let lower = app_name.trim().to_lowercase();
    if lower.is_empty() {
        return false;
    }
    excluded.iter().any(|ex| {
        let stem = ex
            .trim()
            .to_lowercase()
            .trim_end_matches(".exe")
            .trim_end_matches(".app")
            .to_string();
        !stem.is_empty() && (lower == stem || lower.contains(&stem))
    })
}

pub fn capture_selection_now() -> Option<SelectionPayload> {
    let loc = unsafe {
        let ev = CGEventCreate(ptr::null());
        if ev.is_null() {
            CGPoint { x: 400.0, y: 300.0 }
        } else {
            let p = CGEventGetLocation(ev);
            CFRelease(ev);
            p
        }
    };
    let app_name = read_focused_app_name().unwrap_or_default();
    let cx = loc.x.round() as i32;
    let cy = loc.y.round() as i32;
    let (text, editable) = read_selected_text_macos(None)?;
    let clean = normalize_selected_text(&text)?;
    Some(SelectionPayload {
        text: clean,
        x: cx,
        y: cy,
        editable,
        app_name,
    })
}

fn cf_string_to_rust(cf_str: CFStringRef) -> Option<String> {
    if cf_str.is_null() {
        return None;
    }
    unsafe {
        let fast = CFStringGetCStringPtr(cf_str, K_CF_STRING_ENCODING_UTF8);
        if !fast.is_null() {
            return CStr::from_ptr(fast).to_str().ok().map(|s| s.to_string());
        }
        let len = CFStringGetLength(cf_str);
        let max_size = CFStringGetMaximumSizeForEncoding(len, K_CF_STRING_ENCODING_UTF8) + 1;
        let mut buf = vec![0u8; max_size as usize];
        if CFStringGetCString(
            cf_str,
            buf.as_mut_ptr() as *mut c_char,
            max_size,
            K_CF_STRING_ENCODING_UTF8,
        ) {
            return CStr::from_ptr(buf.as_ptr() as *const c_char)
                .to_str()
                .ok()
                .map(|s| s.to_string());
        }
        None
    }
}

fn read_focused_app_name() -> Option<String> {
    unsafe {
        if !AXIsProcessTrusted() {
            return None;
        }
        let sys = AXUIElementCreateSystemWide();
        if sys.is_null() {
            return None;
        }
        let attr_app = make_cf_string(b"AXFocusedApplication\0");
        let mut focused_app: CFTypeRef = ptr::null();
        let err1 = AXUIElementCopyAttributeValue(sys, attr_app, &mut focused_app);
        CFRelease(attr_app);
        CFRelease(sys);
        if err1 != 0 || focused_app.is_null() {
            return None;
        }
        let attr_title = make_cf_string(b"AXTitle\0");
        let mut title_val: CFTypeRef = ptr::null();
        let err2 = AXUIElementCopyAttributeValue(focused_app, attr_title, &mut title_val);
        CFRelease(attr_title);
        CFRelease(focused_app);
        if err2 != 0 || title_val.is_null() {
            return None;
        }
        let out = cf_string_to_rust(title_val);
        CFRelease(title_val);
        out
    }
}

#[derive(Clone, Debug)]
struct AxSelection {
    text: String,
    editable: bool,
    /// Screen rect (AX top-left coordinates) of the selected range, queried via
    /// Cocoa `AXBoundsForRange` or WebKit/Chromium `AXBoundsForTextMarkerRange`.
    bounds: Option<CGRect>,
    /// Screen rect (`AXPosition` + `AXSize`) of the AX element itself, when valid.
    element_frame: Option<CGRect>,
    /// True when the AX element reports a collapsed (<2x2 pt) frame, typical of
    /// hidden IME / CodeMirror / KaTeX math backing `<textarea>` focus traps.
    element_collapsed: bool,
}

unsafe fn read_ax_bool_attr(element: AXUIElementRef, attr_cstr: &[u8]) -> Option<bool> {
    let attr = make_cf_string(attr_cstr);
    let mut val: CFTypeRef = ptr::null();
    let err = AXUIElementCopyAttributeValue(element, attr, &mut val);
    CFRelease(attr);
    if err != 0 || val.is_null() {
        return None;
    }
    let out = if CFGetTypeID(val) == CFBooleanGetTypeID() {
        Some(CFBooleanGetValue(val) != 0)
    } else {
        None
    };
    CFRelease(val);
    out
}

unsafe fn read_ax_role_editable(element: AXUIElementRef) -> bool {
    let mut editable = false;
    let attr_role = make_cf_string(b"AXRole\0");
    let mut role_val: CFTypeRef = ptr::null();
    if AXUIElementCopyAttributeValue(element, attr_role, &mut role_val) == 0 && !role_val.is_null()
    {
        if let Some(role) = cf_string_to_rust(role_val) {
            if matches!(
                role.as_str(),
                "AXTextField" | "AXTextArea" | "AXComboBox" | "AXSearchField"
            ) {
                editable = true;
            }
        }
        CFRelease(role_val);
    }
    CFRelease(attr_role);

    if let Some(explicit_editable) = read_ax_bool_attr(element, b"AXEditable\0") {
        editable = explicit_editable;
    }
    editable
}

unsafe fn read_ax_element_geometry(element: AXUIElementRef) -> (Option<CGRect>, bool) {
    let attr_pos = make_cf_string(b"AXPosition\0");
    let attr_size = make_cf_string(b"AXSize\0");
    let mut pos_val: CFTypeRef = ptr::null();
    let mut size_val: CFTypeRef = ptr::null();

    let pos_ok = AXUIElementCopyAttributeValue(element, attr_pos, &mut pos_val) == 0
        && !pos_val.is_null();
    let size_ok = AXUIElementCopyAttributeValue(element, attr_size, &mut size_val) == 0
        && !size_val.is_null();

    CFRelease(attr_pos);
    CFRelease(attr_size);

    let mut pt = CGPoint::default();
    let mut sz = CGSize::default();
    let got_pos = pos_ok
        && AXValueGetValue(
            pos_val,
            K_AX_VALUE_CGPOINT_TYPE,
            &mut pt as *mut CGPoint as *mut c_void,
        );
    let got_size = size_ok
        && AXValueGetValue(
            size_val,
            K_AX_VALUE_CGSIZE_TYPE,
            &mut sz as *mut CGSize as *mut c_void,
        );

    if !pos_val.is_null() {
        CFRelease(pos_val);
    }
    if !size_val.is_null() {
        CFRelease(size_val);
    }

    if !got_size || !sz.width.is_finite() || !sz.height.is_finite() {
        return (None, false);
    }
    if sz.width < 2.0 || sz.height < 2.0 {
        return (None, true);
    }
    if !got_pos {
        return (None, false);
    }
    let rect = CGRect {
        origin: pt,
        size: sz,
    };
    (sanitize_element_frame(rect), false)
}

unsafe fn read_ax_selection_bounds(element: AXUIElementRef) -> Option<CGRect> {
    // 1. Standard Cocoa path: AXSelectedTextRange (CFRange) -> AXBoundsForRange
    let attr_range = make_cf_string(b"AXSelectedTextRange\0");
    let mut range_val: CFTypeRef = ptr::null();
    let mut bounds: Option<CGRect> = None;
    if AXUIElementCopyAttributeValue(element, attr_range, &mut range_val) == 0
        && !range_val.is_null()
    {
        let mut range = CFRange::default();
        if AXValueGetValue(
            range_val,
            K_AX_VALUE_CFRANGE_TYPE,
            &mut range as *mut CFRange as *mut c_void,
        ) && range.length > 0
        {
            let attr_bounds = make_cf_string(b"AXBoundsForRange\0");
            let mut bounds_val: CFTypeRef = ptr::null();
            if AXUIElementCopyParameterizedAttributeValue(
                element,
                attr_bounds,
                range_val,
                &mut bounds_val,
            ) == 0
                && !bounds_val.is_null()
            {
                let mut rect = CGRect::default();
                if AXValueGetValue(
                    bounds_val,
                    K_AX_VALUE_CGRECT_TYPE,
                    &mut rect as *mut CGRect as *mut c_void,
                ) {
                    bounds = sanitize_bounds(rect);
                }
                CFRelease(bounds_val);
            }
            CFRelease(attr_bounds);
        }
        CFRelease(range_val);
    }
    CFRelease(attr_range);

    if bounds.is_some() {
        return bounds;
    }

    // 2. WebKit / Chromium / Electron rich-DOM & contenteditable path:
    //    AXSelectedTextMarkerRange -> AXBoundsForTextMarkerRange
    let attr_marker_range = make_cf_string(b"AXSelectedTextMarkerRange\0");
    let mut marker_range_val: CFTypeRef = ptr::null();
    if AXUIElementCopyAttributeValue(element, attr_marker_range, &mut marker_range_val) == 0
        && !marker_range_val.is_null()
    {
        let attr_marker_bounds = make_cf_string(b"AXBoundsForTextMarkerRange\0");
        let mut bounds_val: CFTypeRef = ptr::null();
        if AXUIElementCopyParameterizedAttributeValue(
            element,
            attr_marker_bounds,
            marker_range_val,
            &mut bounds_val,
        ) == 0
            && !bounds_val.is_null()
        {
            let mut rect = CGRect::default();
            if AXValueGetValue(
                bounds_val,
                K_AX_VALUE_CGRECT_TYPE,
                &mut rect as *mut CGRect as *mut c_void,
            ) {
                bounds = sanitize_bounds(rect);
            }
            CFRelease(bounds_val);
        }
        CFRelease(attr_marker_bounds);
        CFRelease(marker_range_val);
    }
    CFRelease(attr_marker_range);

    bounds
}

unsafe fn extract_ax_selection_from_element(element: AXUIElementRef) -> Option<AxSelection> {
    let editable = read_ax_role_editable(element);
    let (element_frame, element_collapsed) = read_ax_element_geometry(element);

    let attr_sel = make_cf_string(b"AXSelectedText\0");
    let mut sel_val: CFTypeRef = ptr::null();
    let err = AXUIElementCopyAttributeValue(element, attr_sel, &mut sel_val);
    CFRelease(attr_sel);
    if err != 0 || sel_val.is_null() {
        return None;
    }
    let text = cf_string_to_rust(sel_val);
    CFRelease(sel_val);
    let text = text?;
    let bounds = read_ax_selection_bounds(element);

    Some(AxSelection {
        text,
        editable: editable && !element_collapsed,
        bounds,
        element_frame,
        element_collapsed,
    })
}

fn read_via_ax_focused() -> Option<AxSelection> {
    unsafe {
        if !AXIsProcessTrusted() {
            return None;
        }
        let sys = AXUIElementCreateSystemWide();
        if sys.is_null() {
            return None;
        }
        let attr_focused = make_cf_string(b"AXFocusedUIElement\0");
        let mut focused: CFTypeRef = ptr::null();
        let err = AXUIElementCopyAttributeValue(sys, attr_focused, &mut focused);
        CFRelease(attr_focused);
        CFRelease(sys);
        if err != 0 || focused.is_null() {
            return None;
        }
        let out = extract_ax_selection_from_element(focused);
        CFRelease(focused);
        out
    }
}

/// Hit-test the accessibility hierarchy directly under `(x, y)` (walking up at
/// most 5 parent nodes). Useful when `AXFocusedUIElement` is stuck on a hidden
/// math/editor `<textarea>` elsewhere in the document.
fn read_via_ax_at_point(x: i32, y: i32) -> Option<AxSelection> {
    unsafe {
        if !AXIsProcessTrusted() {
            return None;
        }
        let sys = AXUIElementCreateSystemWide();
        if sys.is_null() {
            return None;
        }
        let mut current: AXUIElementRef = ptr::null();
        let err = AXUIElementCopyElementAtPosition(sys, x as f32, y as f32, &mut current);
        CFRelease(sys);
        if err != 0 || current.is_null() {
            return None;
        }

        let attr_parent = make_cf_string(b"AXParent\0");
        let mut found: Option<AxSelection> = None;
        for _ in 0..5 {
            if let Some(sel) = extract_ax_selection_from_element(current) {
                if !sel.text.trim().is_empty() && !sel.element_collapsed {
                    found = Some(sel);
                    break;
                }
            }
            let mut parent: CFTypeRef = ptr::null();
            let perr = AXUIElementCopyAttributeValue(current, attr_parent, &mut parent);
            CFRelease(current);
            if perr != 0 || parent.is_null() {
                current = ptr::null();
                break;
            }
            current = parent;
        }
        if !current.is_null() {
            CFRelease(current);
        }
        CFRelease(attr_parent);
        found
    }
}

/// Determine whether the UI element directly under cursor `(x, y)` is genuinely
/// an editable input control (so `原位替换` is not falsely shown when an unrelated
/// hidden/offscreen `<textarea>` happens to hold focus).
fn is_editable_element_at_point(x: i32, y: i32) -> bool {
    unsafe {
        if !AXIsProcessTrusted() {
            return false;
        }
        let sys = AXUIElementCreateSystemWide();
        if sys.is_null() {
            return false;
        }
        let mut current: AXUIElementRef = ptr::null();
        let err = AXUIElementCopyElementAtPosition(sys, x as f32, y as f32, &mut current);
        CFRelease(sys);
        if err != 0 || current.is_null() {
            return false;
        }

        let attr_parent = make_cf_string(b"AXParent\0");
        let mut result = false;
        for _ in 0..4 {
            // Explicit AXEditable=false on a child node (e.g. non-editable block
            // inside a larger editor) immediately vetoes in-place replacement.
            if let Some(explicit) = read_ax_bool_attr(current, b"AXEditable\0") {
                let (frame, collapsed) = read_ax_element_geometry(current);
                if !collapsed
                    && frame
                        .map(|f| point_near_rect(x as f64, y as f64, f, 24.0))
                        .unwrap_or(true)
                {
                    result = explicit;
                }
                break;
            }
            if read_ax_role_editable(current) {
                let (frame, collapsed) = read_ax_element_geometry(current);
                if !collapsed
                    && frame
                        .map(|f| point_near_rect(x as f64, y as f64, f, 24.0))
                        .unwrap_or(true)
                {
                    result = true;
                    break;
                }
            }
            let mut parent: CFTypeRef = ptr::null();
            let perr = AXUIElementCopyAttributeValue(current, attr_parent, &mut parent);
            CFRelease(current);
            if perr != 0 || parent.is_null() {
                current = ptr::null();
                break;
            }
            current = parent;
        }
        if !current.is_null() {
            CFRelease(current);
        }
        CFRelease(attr_parent);
        result
    }
}

fn sanitize_bounds(rect: CGRect) -> Option<CGRect> {
    let ok = rect.origin.x.is_finite()
        && rect.origin.y.is_finite()
        && rect.size.width.is_finite()
        && rect.size.height.is_finite()
        && rect.size.width >= 1.0
        && rect.size.height >= 1.0
        && rect.size.width < 20_000.0
        && rect.size.height < 20_000.0
        && rect.origin.x.abs() < 20_000.0
        && rect.origin.y.abs() < 20_000.0;
    if ok {
        Some(rect)
    } else {
        None
    }
}

fn sanitize_element_frame(rect: CGRect) -> Option<CGRect> {
    let ok = rect.origin.x.is_finite()
        && rect.origin.y.is_finite()
        && rect.size.width.is_finite()
        && rect.size.height.is_finite()
        && rect.size.width >= 2.0
        && rect.size.height >= 2.0
        && rect.size.width < 30_000.0
        && rect.size.height < 30_000.0
        && rect.origin.x.abs() < 30_000.0
        && rect.origin.y.abs() < 30_000.0;
    if ok {
        Some(rect)
    } else {
        None
    }
}

fn point_near_rect(px: f64, py: f64, rect: CGRect, tol: f64) -> bool {
    px >= rect.origin.x - tol
        && px <= rect.origin.x + rect.size.width + tol
        && py >= rect.origin.y - tol
        && py <= rect.origin.y + rect.size.height + tol
}

fn element_frame_touches_drag(down: (i32, i32), up: (i32, i32), frame: CGRect) -> bool {
    let tol = 28.0;
    point_near_rect(down.0 as f64, down.1 as f64, frame, tol)
        || point_near_rect(up.0 as f64, up.1 as f64, frame, tol)
}

/// Does the AX selection rect plausibly correspond to the drag that just
/// finished? `down`/`up` are the global cursor positions where the drag
/// started and ended.
///
/// Apps backed by WebKit (WKWebView) or Chromium update their accessibility
/// tree asynchronously, and hybrid Markdown/math editors can leave focus on an
/// earlier formula widget. A fresh AX selection must touch at least one drag
/// endpoint, encompass the drag's vertical midpoint, and have a vertical extent
/// compatible with the drag span.
fn ax_selection_matches_drag(down: (i32, i32), up: (i32, i32), rect: CGRect) -> bool {
    let h_tol = 12.0;
    let v_tol = 5.0;
    let inside = |px: f64, py: f64| {
        px >= rect.origin.x - h_tol
            && px <= rect.origin.x + rect.size.width + h_tol
            && py >= rect.origin.y - v_tol
            && py <= rect.origin.y + rect.size.height + v_tol
    };
    let (dx, dy) = (down.0 as f64, down.1 as f64);
    let (ux, uy) = (up.0 as f64, up.1 as f64);
    if !inside(dx, dy) && !inside(ux, uy) {
        return false;
    }
    let mid_y = (dy + uy) * 0.5;
    if mid_y < rect.origin.y - v_tol || mid_y > rect.origin.y + rect.size.height + v_tol {
        return false;
    }
    let drag_span = (dy - uy).abs();
    rect.size.height <= drag_span + 56.0
}

#[derive(Default)]
struct AxHistory {
    /// Most recent raw `AXSelectedText` seen by PickBar.
    last_ax_text: Option<String>,
    /// Most recent selection text actually delivered to PickBar UI.
    last_delivered_text: Option<String>,
    /// `AXSelectedText` strings proven stale (contradicted by `Cmd+C` or rejected
    /// by element/selection geometry). Kept in a ring buffer so a permanently stuck
    /// math-block `<textarea>` cannot alternate back in after a successful `Cmd+C`.
    poisoned_ax_texts: VecDeque<String>,
}

impl AxHistory {
    fn is_poisoned(&self, text: &str) -> bool {
        let key = text.trim();
        !key.is_empty() && self.poisoned_ax_texts.iter().any(|p| p == key)
    }

    fn is_suspicious(&self, text: &str, check_repeats: bool) -> bool {
        let key = text.trim();
        if key.is_empty() {
            return true;
        }
        if self.is_poisoned(key) {
            return true;
        }
        if check_repeats {
            if self.last_ax_text.as_deref() == Some(key) {
                return true;
            }
            if self.last_delivered_text.as_deref() == Some(key) {
                return true;
            }
        }
        false
    }

    fn poison(&mut self, text: &str) {
        let key = text.trim();
        if key.is_empty() {
            return;
        }
        self.last_ax_text = Some(key.to_string());
        if let Some(pos) = self.poisoned_ax_texts.iter().position(|p| p == key) {
            self.poisoned_ax_texts.remove(pos);
        }
        if self.poisoned_ax_texts.len() >= MAX_POISONED_AX_ENTRIES {
            self.poisoned_ax_texts.pop_front();
        }
        self.poisoned_ax_texts.push_back(key.to_string());
    }

    fn record_verified_ax(&mut self, text: &str) {
        let key = text.trim();
        if key.is_empty() {
            return;
        }
        if let Some(pos) = self.poisoned_ax_texts.iter().position(|p| p == key) {
            self.poisoned_ax_texts.remove(pos);
        }
        self.last_ax_text = Some(key.to_string());
        self.last_delivered_text = Some(key.to_string());
    }

    fn record_clipboard_delivery(&mut self, delivered: &str, contradicted_ax: Option<&str>) {
        if let Some(ax_txt) = contradicted_ax {
            if ax_txt.trim() != delivered.trim() {
                self.poison(ax_txt);
            } else {
                self.record_verified_ax(delivered);
                return;
            }
        }
        let clean = delivered.trim();
        if !clean.is_empty() {
            self.last_delivered_text = Some(clean.to_string());
        }
    }
}

static AX_HISTORY: Mutex<AxHistory> = Mutex::new(AxHistory {
    last_ax_text: None,
    last_delivered_text: None,
    poisoned_ax_texts: VecDeque::new(),
});

/// Pure decision helper (unit-tested below): can `sel` be trusted immediately
/// without probing the live selection via `Cmd+C`?
///
/// Crucially, `sel.bounds == None` is NEVER trusted without `Cmd+C`: WebKit/Chromium
/// `contenteditable` editors and collapsed math `<textarea>` nodes often omit
/// `CFRange` bounds while holding a stale selection from an earlier block.
fn can_trust_ax_without_clipboard(
    sel: &AxSelection,
    drag_anchors: Option<((i32, i32), (i32, i32))>,
    history: &AxHistory,
) -> bool {
    if sel.text.trim().is_empty() || sel.element_collapsed {
        return false;
    }
    match drag_anchors {
        Some((down, up)) => {
            if let Some(frame) = sel.element_frame {
                if !element_frame_touches_drag(down, up, frame) {
                    return false;
                }
            }
            let Some(bounds) = sel.bounds else {
                return false;
            };
            if !ax_selection_matches_drag(down, up, bounds) {
                return false;
            }
            !history.is_suspicious(&sel.text, true)
        }
        None => {
            // Manual shortcut: no drag endpoints to compare against, so still
            // require non-null selection bounds and non-poisoned AX text.
            sel.bounds.is_some() && !history.is_suspicious(&sel.text, false)
        }
    }
}

fn is_ax_element_plausible_for_drag(
    sel: &AxSelection,
    drag_anchors: Option<((i32, i32), (i32, i32))>,
) -> bool {
    if sel.element_collapsed {
        return false;
    }
    if let (Some((down, up)), Some(frame)) = (drag_anchors, sel.element_frame) {
        if !element_frame_touches_drag(down, up, frame) {
            return false;
        }
    }
    if let (Some((down, up)), Some(bounds)) = (drag_anchors, sel.bounds) {
        if !ax_selection_matches_drag(down, up, bounds) {
            return false;
        }
    }
    true
}

fn read_best_ax_candidate(
    drag_anchors: Option<((i32, i32), (i32, i32))>,
) -> Option<AxSelection> {
    let focused = read_via_ax_focused();
    if let Some(ref sel) = focused {
        if !sel.text.trim().is_empty() && is_ax_element_plausible_for_drag(sel, drag_anchors) {
            return focused;
        }
    }
    if let Some((_, up)) = drag_anchors {
        if let Some(hit) = read_via_ax_at_point(up.0, up.1) {
            if !hit.text.trim().is_empty() && is_ax_element_plausible_for_drag(&hit, drag_anchors) {
                // Poison the contradicted focused element if it held a different stale string
                if let Some(ref bad_focused) = focused {
                    if !bad_focused.text.trim().is_empty()
                        && bad_focused.text.trim() != hit.text.trim()
                    {
                        if let Ok(mut hist) = AX_HISTORY.lock() {
                            hist.poison(&bad_focused.text);
                        }
                    }
                }
                return Some(hit);
            }
        }
    }
    focused
}

fn read_selected_text_macos(
    drag_anchors: Option<((i32, i32), (i32, i32))>,
) -> Option<(String, bool)> {
    if let Some(sel) = read_best_ax_candidate(drag_anchors) {
        if !sel.text.trim().is_empty() {
            let trust_immediately = AX_HISTORY
                .lock()
                .map(|h| can_trust_ax_without_clipboard(&sel, drag_anchors, &h))
                .unwrap_or(false);
            if trust_immediately {
                if let Ok(mut hist) = AX_HISTORY.lock() {
                    hist.record_verified_ax(&sel.text);
                }
                return Some((sel.text, sel.editable));
            }

            let ax_plausible = is_ax_element_plausible_for_drag(&sel, drag_anchors);
            if !ax_plausible {
                if let Ok(mut hist) = AX_HISTORY.lock() {
                    hist.poison(&sel.text);
                }
            }

            // 1) Ground-truth live selection probe via Cmd+C (zero-sentinel
            //    NSPasteboard.changeCount check — never reads old clipboard data).
            if let Some(live) = read_via_clipboard() {
                let same_as_ax = live.trim() == sel.text.trim();
                let editable = if same_as_ax && ax_plausible {
                    sel.editable
                } else {
                    drag_anchors
                        .map(|(_, up)| is_editable_element_at_point(up.0, up.1))
                        .unwrap_or(false)
                };
                if let Ok(mut hist) = AX_HISTORY.lock() {
                    hist.record_clipboard_delivery(&live, Some(&sel.text));
                }
                return Some((live, editable));
            }

            // 2) Cmd+C did not produce new pasteboard data (either the user dragged
            //    across non-selectable space, or this native control blocks Cmd+C).
            //    Wait briefly for delayed AX tree publication, then accept ONLY a
            //    genuinely fresh, non-poisoned, geometrically plausible AX selection.
            thread::sleep(Duration::from_millis(110));
            if let Some(recheck) = read_best_ax_candidate(drag_anchors) {
                let recheck_clean = recheck.text.trim();
                if !recheck_clean.is_empty()
                    && is_ax_element_plausible_for_drag(&recheck, drag_anchors)
                {
                    let accept_recheck = AX_HISTORY
                        .lock()
                        .map(|mut hist| {
                            if hist.is_suspicious(recheck_clean, true) {
                                return false;
                            }
                            let has_verified_bounds = match (drag_anchors, recheck.bounds) {
                                (Some((down, up)), Some(rect)) => {
                                    ax_selection_matches_drag(down, up, rect)
                                }
                                (None, Some(_)) => true,
                                _ => false,
                            };
                            let updated_since_first_read = recheck_clean != sel.text.trim();
                            if has_verified_bounds || updated_since_first_read || ax_plausible {
                                hist.record_verified_ax(&recheck.text);
                                true
                            } else {
                                false
                            }
                        })
                        .unwrap_or(false);
                    if accept_recheck {
                        return Some((recheck.text, recheck.editable));
                    }
                }
            }
            return None;
        }
    }

    let copied = read_via_clipboard()?;
    if let Ok(mut hist) = AX_HISTORY.lock() {
        hist.record_clipboard_delivery(&copied, None);
    }
    let editable = drag_anchors
        .map(|(_, up)| is_editable_element_at_point(up.0, up.1))
        .unwrap_or(false);
    Some((copied, editable))
}

fn is_non_cmd_modifier_down() -> bool {
    let flags = unsafe { CGEventSourceFlagsState(K_CG_EVENT_SOURCE_STATE_HID_SYSTEM_STATE) };
    let mask =
        K_CG_EVENT_FLAG_MASK_SHIFT | K_CG_EVENT_FLAG_MASK_CONTROL | K_CG_EVENT_FLAG_MASK_ALTERNATE;
    (flags & mask) != 0
}

fn send_cmd_key(keycode: u16) {
    unsafe {
        // Private event source prevents residual physical Shift/Option/Control
        // state from turning synthetic Cmd+C into Cmd+Shift+C (DevTools).
        let src = CGEventSourceCreate(K_CG_EVENT_SOURCE_STATE_PRIVATE);
        let down = CGEventCreateKeyboardEvent(src, keycode, true);
        let up = CGEventCreateKeyboardEvent(src, keycode, false);
        if !down.is_null() {
            CGEventSetFlags(down, K_CG_EVENT_FLAG_MASK_COMMAND);
            CGEventSetIntegerValueField(
                down,
                K_CG_EVENT_SOURCE_USER_DATA,
                PICKBAR_SYNTHETIC_EVENT_TAG,
            );
            CGEventPost(K_CG_HID_EVENT_TAP, down);
            CFRelease(down);
        }
        if !up.is_null() {
            CGEventSetFlags(up, K_CG_EVENT_FLAG_MASK_COMMAND);
            CGEventSetIntegerValueField(
                up,
                K_CG_EVENT_SOURCE_USER_DATA,
                PICKBAR_SYNTHETIC_EVENT_TAG,
            );
            CGEventPost(K_CG_HID_EVENT_TAP, up);
            CFRelease(up);
        }
        if !src.is_null() {
            CFRelease(src);
        }
    }
}

struct MacPasteboardSnapshot {
    items: Vec<Vec<(String, Vec<u8>)>>,
    aborted_huge: bool,
}

unsafe fn snapshot_macos_pasteboard(pb: *mut AnyObject) -> MacPasteboardSnapshot {
    let mut saved_items: Vec<Vec<(String, Vec<u8>)>> = Vec::new();
    let mut total_bytes = 0usize;
    let mut aborted_huge = false;

    let items_arr: *mut AnyObject = objc2::msg_send![pb, pasteboardItems];
    if !items_arr.is_null() {
        let item_count: usize = objc2::msg_send![items_arr, count];
        'outer: for i in 0..item_count {
            let item: *mut AnyObject = objc2::msg_send![items_arr, objectAtIndex: i];
            if item.is_null() {
                continue;
            }
            let types_arr: *mut AnyObject = objc2::msg_send![item, types];
            if types_arr.is_null() {
                continue;
            }
            let type_count: usize = objc2::msg_send![types_arr, count];
            let mut reps: Vec<(String, Vec<u8>)> = Vec::new();
            for j in 0..type_count {
                let ty_obj: *mut AnyObject = objc2::msg_send![types_arr, objectAtIndex: j];
                if ty_obj.is_null() {
                    continue;
                }
                let Some(uti) = cf_string_to_rust(ty_obj as CFStringRef) else {
                    continue;
                };
                let data_obj: *mut AnyObject = objc2::msg_send![item, dataForType: ty_obj];
                if data_obj.is_null() {
                    continue;
                }
                let len: usize = objc2::msg_send![data_obj, length];
                if total_bytes.saturating_add(len) > MAX_CLIPBOARD_SNAPSHOT_BYTES {
                    aborted_huge = true;
                    break 'outer;
                }
                let bytes_vec = if len == 0 {
                    Vec::new()
                } else {
                    let ptr_void: *const c_void = objc2::msg_send![data_obj, bytes];
                    if ptr_void.is_null() {
                        continue;
                    }
                    std::slice::from_raw_parts(ptr_void as *const u8, len).to_vec()
                };
                total_bytes += bytes_vec.len();
                reps.push((uti, bytes_vec));
            }
            if !reps.is_empty() {
                saved_items.push(reps);
            }
        }
    }

    MacPasteboardSnapshot {
        items: saved_items,
        aborted_huge,
    }
}

unsafe fn restore_macos_pasteboard(pb: *mut AnyObject, snap: MacPasteboardSnapshot) {
    if snap.aborted_huge {
        return;
    }
    let _: isize = objc2::msg_send![pb, clearContents];
    if snap.items.is_empty() {
        return;
    }

    let out_arr: *mut AnyObject =
        objc2::msg_send![objc2::class!(NSMutableArray), arrayWithCapacity: snap.items.len()];
    if out_arr.is_null() {
        return;
    }

    for reps in snap.items {
        let new_item_raw: *mut AnyObject = objc2::msg_send![objc2::class!(NSPasteboardItem), new];
        if new_item_raw.is_null() {
            continue;
        }
        let new_item: *mut AnyObject = objc2::msg_send![new_item_raw, autorelease];
        let mut wrote_any = false;
        for (uti, bytes) in reps {
            let cf_uti = make_cf_string_from_str(&uti);
            if cf_uti.is_null() {
                continue;
            }
            let ns_data: *mut AnyObject = objc2::msg_send![
                objc2::class!(NSData),
                dataWithBytes: bytes.as_ptr() as *const c_void,
                length: bytes.len()
            ];
            if !ns_data.is_null() {
                let ok: bool =
                    objc2::msg_send![new_item, setData: ns_data, forType: cf_uti as *mut AnyObject];
                if ok {
                    wrote_any = true;
                }
            }
            CFRelease(cf_uti);
        }
        if wrote_any {
            let _: () = objc2::msg_send![out_arr, addObject: new_item];
        }
    }

    let count: usize = objc2::msg_send![out_arr, count];
    if count > 0 {
        let _: bool = objc2::msg_send![pb, writeObjects: out_arr];
    }
}

/// Zero-sentinel, multi-UTI preserving `Cmd+C` probe backed by `NSPasteboard.changeCount`.
///
/// Why `changeCount` instead of writing a sentinel string:
/// 1. If `Cmd+C` copies nothing, `changeCount` stays unchanged: PickBar returns `None`
///    immediately, never misreads an older formula/text sitting on the user's clipboard,
///    and never touches the clipboard or triggers Raycast/Maccy clipboard history entries.
/// 2. Full `NSPasteboardItem` UTI snapshotting preserves copied Finder files (`public.file-url`),
///    images, HTML, RTF, PDF, and plain text identically.
fn read_via_clipboard() -> Option<String> {
    // Wait briefly if the user is releasing Shift/Option/Control (e.g. Shift+Click selection).
    for _ in 0..8 {
        if !is_non_cmd_modifier_down() {
            break;
        }
        thread::sleep(Duration::from_millis(15));
    }
    if is_non_cmd_modifier_down() {
        return None;
    }

    unsafe {
        let pool: *mut AnyObject = objc2::msg_send![objc2::class!(NSAutoreleasePool), new];
        let result = (|| -> Option<String> {
            let pb: *mut AnyObject =
                objc2::msg_send![objc2::class!(NSPasteboard), generalPasteboard];
            if pb.is_null() {
                return None;
            }

            let manual_copy_before = USER_MANUAL_COPY_GEN.load(Ordering::SeqCst);
            let snap = snapshot_macos_pasteboard(pb);
            if snap.aborted_huge {
                return None;
            }

            let initial_count: isize = objc2::msg_send![pb, changeCount];
            send_cmd_key(8); // 'C'

            let mut changed = false;
            for _ in 0..15 {
                thread::sleep(Duration::from_millis(12));
                let now_count: isize = objc2::msg_send![pb, changeCount];
                if now_count != initial_count {
                    changed = true;
                    break;
                }
            }

            if !changed {
                return None;
            }

            let cf_utf8 = make_cf_string(b"public.utf8-plain-text\0");
            let mut captured: Option<String> = None;
            if !cf_utf8.is_null() {
                let ns_str: *mut AnyObject =
                    objc2::msg_send![pb, stringForType: cf_utf8 as *mut AnyObject];
                if !ns_str.is_null() {
                    captured = cf_string_to_rust(ns_str as CFStringRef);
                }
                CFRelease(cf_utf8);
            }

            // Never restore the old clipboard snapshot if the user manually pressed
            // Cmd+C / Ctrl+C while PickBar's selection probe was in flight.
            if USER_MANUAL_COPY_GEN.load(Ordering::SeqCst) == manual_copy_before {
                restore_macos_pasteboard(pb, snap);
            }
            captured.filter(|s| !s.trim().is_empty())
        })();

        if !pool.is_null() {
            let _: () = objc2::msg_send![pool, drain];
        }
        result
    }
}

pub fn paste_replacement(text: &str) -> Result<(), String> {
    let snap = unsafe {
        let pool: *mut AnyObject = objc2::msg_send![objc2::class!(NSAutoreleasePool), new];
        let pb: *mut AnyObject = objc2::msg_send![objc2::class!(NSPasteboard), generalPasteboard];
        if pb.is_null() {
            if !pool.is_null() {
                let _: () = objc2::msg_send![pool, drain];
            }
            return Err("无法访问系统剪贴板".to_string());
        }
        let s = snapshot_macos_pasteboard(pb);
        let _: isize = objc2::msg_send![pb, clearContents];
        let cf_utf8 = make_cf_string(b"public.utf8-plain-text\0");
        let cf_val = make_cf_string_from_str(text);
        let ok = if !cf_utf8.is_null() && !cf_val.is_null() {
            let wrote: bool = objc2::msg_send![
                pb,
                setString: cf_val as *mut AnyObject,
                forType: cf_utf8 as *mut AnyObject
            ];
            wrote
        } else {
            false
        };
        if !cf_val.is_null() {
            CFRelease(cf_val);
        }
        if !cf_utf8.is_null() {
            CFRelease(cf_utf8);
        }
        if !pool.is_null() {
            let _: () = objc2::msg_send![pool, drain];
        }
        if !ok {
            return Err("写入剪贴板失败".to_string());
        }
        s
    };

    thread::sleep(Duration::from_millis(80));
    send_cmd_key(9); // 'V'

    thread::spawn(move || {
        thread::sleep(Duration::from_millis(240));
        unsafe {
            let pool: *mut AnyObject = objc2::msg_send![objc2::class!(NSAutoreleasePool), new];
            let pb: *mut AnyObject =
                objc2::msg_send![objc2::class!(NSPasteboard), generalPasteboard];
            if !pb.is_null() {
                restore_macos_pasteboard(pb, snap);
            }
            if !pool.is_null() {
                let _: () = objc2::msg_send![pool, drain];
            }
        }
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: f64, y: f64, w: f64, h: f64) -> CGRect {
        CGRect {
            origin: CGPoint { x, y },
            size: CGSize {
                width: w,
                height: h,
            },
        }
    }

    fn mock_ax(
        text: &str,
        bounds: Option<CGRect>,
        element_frame: Option<CGRect>,
        element_collapsed: bool,
    ) -> AxSelection {
        AxSelection {
            text: text.to_string(),
            editable: !element_collapsed,
            bounds,
            element_frame,
            element_collapsed,
        }
    }

    #[test]
    fn fresh_single_line_selection_matches_drag() {
        let bounds = rect(100.0, 200.0, 180.0, 22.0);
        // Drag left-to-right within the line.
        assert!(ax_selection_matches_drag((105, 211), (275, 211), bounds));
        // Drag that ends in the right margin past the text.
        assert!(ax_selection_matches_drag((105, 211), (400, 211), bounds));
        // Drag that starts in the left margin.
        assert!(ax_selection_matches_drag((40, 211), (275, 211), bounds));
    }

    #[test]
    fn stale_selection_on_adjacent_line_is_rejected() {
        // AX still reports the previous selection on the line below.
        let stale = rect(100.0, 228.0, 260.0, 22.0);
        assert!(!ax_selection_matches_drag((105, 211), (275, 211), stale));
    }

    #[test]
    fn stale_multi_line_selection_is_rejected_for_single_line_drag() {
        // AX still reports a two-line selection below the line being dragged.
        let stale = rect(100.0, 200.0, 260.0, 60.0);
        assert!(!ax_selection_matches_drag((105, 211), (275, 211), stale));
        // A taller stale selection that happens to touch the drag point is
        // rejected by the vertical-extent check.
        let tall_stale = rect(100.0, 205.0, 260.0, 120.0);
        assert!(!ax_selection_matches_drag((105, 211), (275, 211), tall_stale));
        // A compact two-line stale selection that only touches `down` while the
        // user drags downward to select a new paragraph is rejected by midpoint check.
        let two_line_above = rect(100.0, 200.0, 260.0, 44.0);
        assert!(!ax_selection_matches_drag(
            (105, 240),
            (250, 290),
            two_line_above
        ));
    }

    #[test]
    fn fresh_multi_line_drag_matches() {
        let bounds = rect(100.0, 200.0, 260.0, 66.0);
        assert!(ax_selection_matches_drag((105, 211), (250, 266), bounds));
    }

    #[test]
    fn ax_without_bounds_never_bypasses_clipboard_verification() {
        let hist = AxHistory::default();
        let formula = "$$ \\mathrm{Soft}(a,\\theta)=\\mathrm{sign}(a)\\cdot\\max(|a|-\\theta,0) $$";
        // Rich contenteditable / math block without CFRange bounds must NOT be
        // trusted blindly on either mouse drag or manual shortcut.
        let sel_no_bounds = mock_ax(formula, None, Some(rect(0.0, 0.0, 1200.0, 800.0)), false);
        assert!(!can_trust_ax_without_clipboard(
            &sel_no_bounds,
            Some(((120, 210), (420, 240))),
            &hist
        ));
        assert!(!can_trust_ax_without_clipboard(&sel_no_bounds, None, &hist));

        // Once verified bounds match the drag, zero-clipboard fast path succeeds.
        let sel_with_bounds = mock_ax(
            "第一，CFD 的关键是同时处理故障解耦",
            Some(rect(115.0, 204.0, 310.0, 42.0)),
            Some(rect(0.0, 0.0, 1200.0, 800.0)),
            false,
        );
        assert!(can_trust_ax_without_clipboard(
            &sel_with_bounds,
            Some(((120, 210), (420, 240))),
            &hist
        ));
    }

    #[test]
    fn collapsed_or_out_of_frame_element_is_rejected() {
        let hist = AxHistory::default();
        let bounds = Some(rect(100.0, 200.0, 180.0, 22.0));
        // 0x0 hidden math / IME backing textarea trap
        let collapsed = mock_ax("$$ x^2 $$", bounds, None, true);
        assert!(!can_trust_ax_without_clipboard(
            &collapsed,
            Some(((105, 211), (275, 211))),
            &hist
        ));
        assert!(!is_ax_element_plausible_for_drag(
            &collapsed,
            Some(((105, 211), (275, 211)))
        ));

        // Distant focused formula box at y=40..80 while user drags at y=310
        let distant = mock_ax(
            "$$ x^2 $$",
            Some(rect(100.0, 300.0, 180.0, 22.0)),
            Some(rect(100.0, 40.0, 300.0, 40.0)),
            false,
        );
        assert!(!can_trust_ax_without_clipboard(
            &distant,
            Some(((105, 311), (275, 311))),
            &hist
        ));
    }

    #[test]
    fn poisoned_ax_formula_never_recurs_across_alternating_selections() {
        let mut hist = AxHistory::default();
        let formula = "$$ \\mathrm{Soft}(a,\\theta)=\\mathrm{sign}(a)\\cdot\\max(|a|-\\theta,0) $$";
        let bounds = Some(rect(100.0, 200.0, 220.0, 24.0));
        let frame = Some(rect(0.0, 0.0, 1200.0, 800.0));

        // Selection 1: AX reports stuck `formula`, Cmd+C contradicts it with `paragraph_1`.
        hist.record_clipboard_delivery("第一段划词内容", Some(formula));
        assert!(hist.is_poisoned(formula));

        // Selection 2: Cmd+C delivers `paragraph_2` (overwriting last_delivered_text).
        hist.record_clipboard_delivery("第二段划词内容", Some(formula));

        // Selection 3: Even though `last_delivered_text` is now `第二段划词内容` (!= formula),
        // `formula` stays poisoned and can never slip back through AX fast-path or fallback.
        let stuck_ax = mock_ax(formula, bounds, frame, false);
        assert!(!can_trust_ax_without_clipboard(
            &stuck_ax,
            Some(((105, 211), (275, 211))),
            &hist
        ));
        assert!(!can_trust_ax_without_clipboard(&stuck_ax, None, &hist));

        // If the user genuinely selects that formula later (confirmed by Cmd+C matching AX),
        // it is cleanly un-poisoned.
        hist.record_clipboard_delivery(formula, Some(formula));
        assert!(!hist.is_poisoned(formula));
    }

    #[test]
    fn cf_string_roundtrips_latex_and_cjk() {
        let sample = "$$ \\mathrm{Soft}(a,\\theta)=\\mathrm{sign}(a)\\cdot\\max(|a|-\\theta,0) $$ 第一，CFD 故障解耦";
        let cf = make_cf_string_from_str(sample);
        assert!(!cf.is_null());
        let back = cf_string_to_rust(cf);
        unsafe { CFRelease(cf) };
        assert_eq!(back.as_deref(), Some(sample));
    }

    #[test]
    fn builds_ax_trusted_prompt_options_dictionary() {
        unsafe {
            assert!(!kAXTrustedCheckOptionPrompt.is_null());
            assert!(!kCFBooleanTrue.is_null());
            let keys: [*const c_void; 1] = [kAXTrustedCheckOptionPrompt];
            let vals: [*const c_void; 1] = [kCFBooleanTrue];
            let opts = CFDictionaryCreate(
                ptr::null(),
                keys.as_ptr(),
                vals.as_ptr(),
                1,
                &kCFTypeDictionaryKeyCallBacks as *const c_void,
                &kCFTypeDictionaryValueCallBacks as *const c_void,
            );
            assert!(!opts.is_null());
            let got = CFDictionaryGetValue(opts, kAXTrustedCheckOptionPrompt);
            assert_eq!(got, kCFBooleanTrue);
            CFRelease(opts);
        }
    }
}
