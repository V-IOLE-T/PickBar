use crate::selection::{normalize_selected_text, SelectionControl, SelectionPayload, SelectionSignal};
use objc2::runtime::AnyObject;
use std::collections::VecDeque;
use std::ffi::{c_char, c_void, CStr};
use std::io::Write;
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicIsize, AtomicU64, AtomicUsize, Ordering};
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
const K_CG_SESSION_EVENT_TAP: u32 = 1;
const K_CG_HEAD_INSERT_EVENT_TAP: u32 = 0;
const K_CG_EVENT_TAP_OPTION_DEFAULT: u32 = 0;
const K_CG_EVENT_TAP_OPTION_LISTEN_ONLY: u32 = 1;
const K_CG_EVENT_LEFT_MOUSE_DOWN: u32 = 1;
const K_CG_EVENT_LEFT_MOUSE_UP: u32 = 2;
const K_CG_EVENT_RIGHT_MOUSE_DOWN: u32 = 3;
const K_CG_EVENT_SCROLL_WHEEL: u32 = 22;
const K_CG_EVENT_KEY_DOWN: u32 = 10;
/// CGEventField::kCGKeyboardEventKeycode
const K_CG_KEYBOARD_EVENT_KEYCODE: u32 = 9;
/// CGEventField::kCGEventSourceUnixProcessID (0 for physical HID hardware, >0 for synthetic CGEventPost)
const K_CG_EVENT_SOURCE_UNIX_PROCESS_ID: u32 = 41;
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
const K_CF_NUMBER_FLOAT64_TYPE: i32 = 6;
const K_CG_WINDOW_LIST_OPTION_ON_SCREEN_ONLY: u32 = 1 << 0;
const K_CG_WINDOW_LIST_EXCLUDE_DESKTOP_ELEMENTS: u32 = 1 << 4;

/// Safety budget for multi-UTI NSPasteboard snapshotting (matches Windows 32 MB guard).
const MAX_CLIPBOARD_SNAPSHOT_BYTES: usize = 32 * 1024 * 1024;
const MAX_POISONED_AX_ENTRIES: usize = 16;
const MAX_ACTIVATED_AX_PIDS: usize = 32;
const MAX_AX_CONTAINER_VALUE_BYTES: usize = 1_048_576;

static TAP_RUNLOOP: AtomicUsize = AtomicUsize::new(0);
static STOP_TAP: AtomicBool = AtomicBool::new(false);
static PERMISSION_ALERT_OPEN: AtomicBool = AtomicBool::new(false);
static EVENT_GEN: AtomicU64 = AtomicU64::new(0);
static USER_MANUAL_COPY_GEN: AtomicU64 = AtomicU64::new(0);
static USER_CMD_C_GEN: AtomicU64 = AtomicU64::new(0);
static USER_CTRL_C_GEN: AtomicU64 = AtomicU64::new(0);
static LAST_OUTSIDE_CLICK_PID: AtomicI32 = AtomicI32::new(0);
static LAST_SELECTION_PID: AtomicI32 = AtomicI32::new(0);
static ACTIVE_SELECTION_LIVE: AtomicBool = AtomicBool::new(false);
static SELECTION_DONE_PB_COUNT: AtomicIsize = AtomicIsize::new(-1);
static ACTIVATED_AX_PIDS: Mutex<VecDeque<i32>> = Mutex::new(VecDeque::new());

#[derive(Clone, Debug)]
struct ActiveMouseSelection {
    text: String,
    app_name: String,
    captured_at: Instant,
}

static ACTIVE_MOUSE_SELECTION: Mutex<Option<ActiveMouseSelection>> = Mutex::new(None);

#[link(name = "ApplicationServices", kind = "framework")]
extern "C" {
    static kAXTrustedCheckOptionPrompt: CFStringRef;
    fn AXIsProcessTrusted() -> bool;
    fn AXIsProcessTrustedWithOptions(options: CFDictionaryRef) -> u8;
    fn AXUIElementCreateSystemWide() -> AXUIElementRef;
    fn AXUIElementCreateApplication(pid: i32) -> AXUIElementRef;
    fn AXUIElementGetPid(element: AXUIElementRef, pid: *mut i32) -> i32;
    fn AXUIElementSetAttributeValue(
        element: AXUIElementRef,
        attribute: CFStringRef,
        value: CFTypeRef,
    ) -> i32;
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
    fn CGEventSourceKeyState(state_id: i32, key: u16) -> bool;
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
    fn CFStringGetTypeID() -> usize;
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
        cmd_c_gen_at_up: u64,
        ctrl_c_gen_at_up: u64,
        down_floating_window_id: Option<u32>,
        window_owners: Vec<String>,
    },
    OutsideClick {
        x: i32,
        y: i32,
    },
    /// Wheel / trackpad scroll outside PickBar (dismisses toolbar only).
    ScrollOutside,
    /// Escape key pressed while the OCR overlay may be active.
    Escape,
    /// Physical Cmd+C or Ctrl+C pressed by the user.
    ManualCopy {
        is_ctrl_only: bool,
    },
}

struct TapContext {
    tx: mpsc::Sender<MacHookAction>,
    tap: CFMachPortRef,
    down_pos: Option<(f64, f64)>,
    down_time: Option<Instant>,
    down_in_self: bool,
    down_in_screenshot_overlay: bool,
    down_floating_window_id: Option<u32>,
    down_window_owners: Vec<String>,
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

pub fn external_pid_at_last_outside_click() -> Option<i32> {
    let pid = LAST_OUTSIDE_CLICK_PID.load(Ordering::SeqCst);
    if pid > 0 {
        Some(pid)
    } else {
        None
    }
}

pub fn last_selection_source_pid() -> Option<i32> {
    let pid = LAST_SELECTION_PID.load(Ordering::SeqCst);
    if pid > 0 {
        Some(pid)
    } else {
        None
    }
}

/// Identify known macOS screenshot / region-capture overlay process names (`kCGWindowOwnerName`)
/// so area-selection drags (such as CleanShot X `F1`, macOS `screencaptureui`, Shottr, Snipaste,
/// Xnip, PixPin, Flameshot, iShot) are never treated as text selections or probed with `Cmd+C`.
fn is_known_screenshot_overlay_owner(owner: &str) -> bool {
    let lower = owner.trim().to_lowercase();
    if lower.is_empty() {
        return false;
    }
    [
        "cleanshot",
        "screencaptureui",
        "screenshot",
        "截屏",
        "shottr",
        "snipaste",
        "xnip",
        "pixpin",
        "flameshot",
        "ishot",
    ]
    .iter()
    .any(|kw| lower == *kw || lower.contains(kw))
}

#[derive(Clone, Debug, Default)]
struct PointWindowHit {
    in_self: bool,
    layer0_pid: Option<i32>,
    in_screenshot_overlay: bool,
    top_floating_window_id: Option<u32>,
    window_owners: Vec<String>,
}

/// Inspect visible on-screen windows under `(x, y)` to check whether the click lands on PickBar,
/// detect active screenshot-capture overlays (`layer > 0`), and identify the topmost normal-layer
/// (`layer == 0`) external process PID under `(x, y)`.
///
/// Important: third-party macOS utilities (notch HUDs, cursor/keyboard overlays, screen dimmers)
/// frequently keep full-screen or floating windows above `NSStatusWindowLevel` (`layer > 0`).
/// Never `break` early on a foreign `layer != 0` window before checking `pid == own_pid`,
/// otherwise clicks on PickBar's floating `toolbar` would be misclassified as `OutsideClick`.
fn inspect_point_window_owner(x: f64, y: f64) -> PointWindowHit {
    unsafe {
        let arr = CGWindowListCopyWindowInfo(
            K_CG_WINDOW_LIST_OPTION_ON_SCREEN_ONLY | K_CG_WINDOW_LIST_EXCLUDE_DESKTOP_ELEMENTS,
            0,
        );
        if arr.is_null() {
            return PointWindowHit::default();
        }
        let k_pid = make_cf_string(b"kCGWindowOwnerPID\0");
        let k_owner = make_cf_string(b"kCGWindowOwnerName\0");
        let k_number = make_cf_string(b"kCGWindowNumber\0");
        let k_bounds = make_cf_string(b"kCGWindowBounds\0");
        let k_alpha = make_cf_string(b"kCGWindowAlpha\0");
        let k_layer = make_cf_string(b"kCGWindowLayer\0");
        let own_pid = std::process::id() as i32;

        let count = CFArrayGetCount(arr);
        let mut hit = PointWindowHit::default();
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
            let alpha_val = CFDictionaryGetValue(dict, k_alpha as *const c_void) as CFNumberRef;
            if !alpha_val.is_null() {
                let mut alpha_f: f64 = 1.0;
                if CFNumberGetValue(
                    alpha_val,
                    K_CF_NUMBER_FLOAT64_TYPE,
                    &mut alpha_f as *mut f64 as *mut c_void,
                ) && alpha_f <= 0.01
                {
                    continue;
                }
            }

            let mut pid: i32 = 0;
            let pid_val = CFDictionaryGetValue(dict, k_pid as *const c_void) as CFNumberRef;
            if !pid_val.is_null() {
                let _ = CFNumberGetValue(
                    pid_val,
                    K_CF_NUMBER_SINT32_TYPE,
                    &mut pid as *mut i32 as *mut c_void,
                );
            }

            let pad = if pid == own_pid { 2.0 } else { 0.0 };
            let inside = x >= rect.origin.x - pad
                && x <= rect.origin.x + rect.size.width + pad
                && y >= rect.origin.y - pad
                && y <= rect.origin.y + rect.size.height + pad;
            if !inside {
                continue;
            }

            if pid == own_pid {
                hit.in_self = true;
                break;
            }

            let mut layer: i32 = 0;
            let layer_val = CFDictionaryGetValue(dict, k_layer as *const c_void) as CFNumberRef;
            if !layer_val.is_null() {
                let _ = CFNumberGetValue(
                    layer_val,
                    K_CF_NUMBER_SINT32_TYPE,
                    &mut layer as *mut i32 as *mut c_void,
                );
            }

            let owner_val = CFDictionaryGetValue(dict, k_owner as *const c_void) as CFStringRef;
            if let Some(owner_name) = cf_string_to_rust(owner_val).filter(|s| !s.trim().is_empty()) {
                if layer > 0 && is_known_screenshot_overlay_owner(&owner_name) {
                    hit.in_screenshot_overlay = true;
                }
                if hit.window_owners.len() < 4
                    && !hit.window_owners.iter().any(|existing| existing == &owner_name)
                {
                    hit.window_owners.push(owner_name);
                }
            }

            if layer > 0
                && hit.top_floating_window_id.is_none()
                && rect.size.width >= 80.0
                && rect.size.height >= 80.0
            {
                let mut win_num: i32 = 0;
                let num_val = CFDictionaryGetValue(dict, k_number as *const c_void) as CFNumberRef;
                if !num_val.is_null() {
                    let _ = CFNumberGetValue(
                        num_val,
                        K_CF_NUMBER_SINT32_TYPE,
                        &mut win_num as *mut i32 as *mut c_void,
                    );
                    if win_num > 0 {
                        hit.top_floating_window_id = Some(win_num as u32);
                    }
                }
            }

            // Only a normal-level (`layer == 0`) foreground app window can occlude
            // PickBar's normal-level Settings window; floating overlays (`layer != 0`)
            // from third-party utilities must not shadow PickBar's floating toolbar/result.
            if layer == 0 {
                hit.in_self = false;
                if pid > 0 {
                    hit.layer0_pid = Some(pid);
                }
                break;
            }
        }

        if !k_layer.is_null() {
            CFRelease(k_layer);
        }
        if !k_number.is_null() {
            CFRelease(k_number);
        }
        if !k_owner.is_null() {
            CFRelease(k_owner);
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
        hit
    }
}

/// Check whether a floating (`layer > 0`) `CGWindowNumber` recorded at `mouseDown`
/// is still visible on screen after `mouseUp`.
///
/// Persistent desktop dimmers (`HazeOver`, `MonitorControl`) and interactive floating
/// panels (`iTerm2` Hotkey Window, `Raycast`, `Spotlight`) remain on screen after a drag,
/// whereas transient screenshot-capture overlays (`CleanShot X`, `screencaptureui`,
/// `WeChat`/`Feishu`/`QQ` screenshot) close as soon as `mouseUp` finishes the capture.
fn is_cg_window_still_on_screen(window_id: u32) -> bool {
    if window_id == 0 {
        return false;
    }
    unsafe {
        let arr = CGWindowListCopyWindowInfo(
            K_CG_WINDOW_LIST_OPTION_ON_SCREEN_ONLY | K_CG_WINDOW_LIST_EXCLUDE_DESKTOP_ELEMENTS,
            0,
        );
        if arr.is_null() {
            return true;
        }
        let k_number = make_cf_string(b"kCGWindowNumber\0");
        let k_bounds = make_cf_string(b"kCGWindowBounds\0");
        let k_alpha = make_cf_string(b"kCGWindowAlpha\0");
        let count = CFArrayGetCount(arr);
        let mut alive = false;

        for i in 0..count {
            let dict = CFArrayGetValueAtIndex(arr, i) as CFDictionaryRef;
            if dict.is_null() {
                continue;
            }
            let mut win_num: i32 = 0;
            let num_val = CFDictionaryGetValue(dict, k_number as *const c_void) as CFNumberRef;
            if num_val.is_null()
                || !CFNumberGetValue(
                    num_val,
                    K_CF_NUMBER_SINT32_TYPE,
                    &mut win_num as *mut i32 as *mut c_void,
                )
                || (win_num as u32) != window_id
            {
                continue;
            }
            let bounds_val =
                CFDictionaryGetValue(dict, k_bounds as *const c_void) as CFDictionaryRef;
            let mut rect = CGRect::default();
            if bounds_val.is_null()
                || !CGRectMakeWithDictionaryRepresentation(bounds_val, &mut rect)
                || rect.size.width <= 1.0
                || rect.size.height <= 1.0
            {
                break;
            }
            let mut alpha_f: f64 = 1.0;
            let alpha_val = CFDictionaryGetValue(dict, k_alpha as *const c_void) as CFNumberRef;
            if !alpha_val.is_null() {
                let _ = CFNumberGetValue(
                    alpha_val,
                    K_CF_NUMBER_FLOAT64_TYPE,
                    &mut alpha_f as *mut f64 as *mut c_void,
                );
            }
            alive = alpha_f > 0.01;
            break;
        }

        if !k_alpha.is_null() {
            CFRelease(k_alpha);
        }
        if !k_bounds.is_null() {
            CFRelease(k_bounds);
        }
        if !k_number.is_null() {
            CFRelease(k_number);
        }
        CFRelease(arr);
        alive
    }
}

/// Resolve the real interactive external process PID at `(x, y)` via Accessibility
/// hit-testing (`AXUIElementCopyElementAtPosition`).
///
/// Unlike raw `CGWindowListCopyWindowInfo`, WindowServer's AX hit-test automatically
/// skips mouse-transparent (`ignoresMouseEvents = YES`) screen dimmers/HUDs while
/// accurately hitting `layer > 0` interactive floating windows (such as iTerm2's F12
/// Hotkey Window, Raycast, or Spotlight) instead of falling through to `layer == 0`.
fn resolve_clickable_external_pid_at_point(x: i32, y: i32) -> Option<i32> {
    unsafe {
        if !AXIsProcessTrusted() {
            return None;
        }
        let sys = AXUIElementCreateSystemWide();
        if sys.is_null() {
            return None;
        }
        let mut elem: AXUIElementRef = ptr::null();
        let err = AXUIElementCopyElementAtPosition(sys, x as f32, y as f32, &mut elem);
        CFRelease(sys);
        if err != 0 || elem.is_null() {
            return None;
        }
        let mut pid: i32 = 0;
        let ok = AXUIElementGetPid(elem, &mut pid) == 0;
        CFRelease(elem);
        let own_pid = std::process::id() as i32;
        if ok && pid > 0 && pid != own_pid {
            Some(pid)
        } else {
            None
        }
    }
}

fn is_point_in_own_process(x: f64, y: f64) -> bool {
    inspect_point_window_owner(x, y).in_self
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
            let hit = inspect_point_window_owner(loc.x, loc.y);
            ctx.down_in_self = hit.in_self;
            ctx.down_in_screenshot_overlay = hit.in_screenshot_overlay;
            ctx.down_floating_window_id = hit.top_floating_window_id;
            ctx.down_window_owners = hit.window_owners;
            ctx.down_pos = Some((loc.x, loc.y));
            ctx.down_time = Some(Instant::now());
            if !hit.in_self {
                ACTIVE_SELECTION_LIVE.store(false, Ordering::SeqCst);
                LAST_OUTSIDE_CLICK_PID.store(hit.layer0_pid.unwrap_or(0), Ordering::SeqCst);
                EVENT_GEN.fetch_add(1, Ordering::SeqCst);
                let _ = ctx.tx.send(MacHookAction::OutsideClick {
                    x: loc.x.round() as i32,
                    y: loc.y.round() as i32,
                });
            }
        }
        K_CG_EVENT_LEFT_MOUSE_UP => {
            let was_in_self = ctx.down_in_self;
            let was_in_screenshot_overlay = ctx.down_in_screenshot_overlay;
            let down_floating_win = ctx.down_floating_window_id.take();
            let mut owners = std::mem::take(&mut ctx.down_window_owners);
            let down = ctx.down_pos.take();
            let down_time = ctx.down_time.take();
            ctx.down_in_self = false;
            ctx.down_in_screenshot_overlay = false;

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
            let up_hit = inspect_point_window_owner(loc.x, loc.y);
            debug_log(&format!(
                "mouse up was_in_self={} drag={} dbl={} screenshot_ov={} at=({}, {})",
                was_in_self,
                is_drag,
                is_dbl,
                was_in_screenshot_overlay || up_hit.in_screenshot_overlay,
                loc.x.round() as i32,
                loc.y.round() as i32
            ));
            if was_in_screenshot_overlay || up_hit.in_screenshot_overlay {
                debug_log("mouse up skipped: screenshot overlay active");
            } else if !was_in_self && !up_hit.in_self && (is_drag || is_dbl) {
                for name in up_hit.window_owners {
                    if owners.len() < 6 && !owners.iter().any(|e| e == &name) {
                        owners.push(name);
                    }
                }
                let (down_x, down_y) = down
                    .map(|(dx, dy)| (dx.round() as i32, dy.round() as i32))
                    .unwrap_or((loc.x.round() as i32, loc.y.round() as i32));
                let gen_id = EVENT_GEN.fetch_add(1, Ordering::SeqCst) + 1;
                let cmd_c_gen_at_up = USER_CMD_C_GEN.load(Ordering::SeqCst);
                let ctrl_c_gen_at_up = USER_CTRL_C_GEN.load(Ordering::SeqCst);
                debug_log("mouse candidate -> worker");
                let _ = ctx.tx.send(MacHookAction::SelectionCandidate {
                    x: loc.x.round() as i32,
                    y: loc.y.round() as i32,
                    down_x,
                    down_y,
                    gen_id,
                    cmd_c_gen_at_up,
                    ctrl_c_gen_at_up,
                    down_floating_window_id: if is_drag { down_floating_win } else { None },
                    window_owners: owners,
                });
            }
        }
        K_CG_EVENT_RIGHT_MOUSE_DOWN => {
            let hit = inspect_point_window_owner(loc.x, loc.y);
            if !hit.in_self {
                ACTIVE_SELECTION_LIVE.store(false, Ordering::SeqCst);
                LAST_OUTSIDE_CLICK_PID.store(hit.layer0_pid.unwrap_or(0), Ordering::SeqCst);
                EVENT_GEN.fetch_add(1, Ordering::SeqCst);
                let _ = ctx.tx.send(MacHookAction::OutsideClick {
                    x: loc.x.round() as i32,
                    y: loc.y.round() as i32,
                });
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
        K_CG_EVENT_KEY_DOWN => {
            let user_data =
                unsafe { CGEventGetIntegerValueField(event, K_CG_EVENT_SOURCE_USER_DATA) };
            if user_data != PICKBAR_SYNTHETIC_EVENT_TAG {
                let keycode =
                    unsafe { CGEventGetIntegerValueField(event, K_CG_KEYBOARD_EVENT_KEYCODE) };
                let source_pid = unsafe {
                    CGEventGetIntegerValueField(event, K_CG_EVENT_SOURCE_UNIX_PROCESS_ID)
                };
                if keycode == K_VK_ESCAPE {
                    ACTIVE_SELECTION_LIVE.store(false, Ordering::SeqCst);
                    let _ = ctx.tx.send(MacHookAction::Escape);
                } else if is_physical_keyboard_event(source_pid, user_data) {
                    // Only genuine physical hardware keystrokes (`kCGEventSourceUnixProcessID == 0`)
                    // count as manual user Cmd+C / Ctrl+C or selection-invalidating typing.
                    // Synthetic Cmd+C events posted by other selection tools (PopClip, Bob,
                    // Easydict, Doubao Desktop, Cherry Studio, Pot) carry `source_pid > 0` and
                    // must NEVER spoof `USER_CMD_C_GEN` or trigger `ManualCopy` healing.
                    if keycode == K_VK_ANSI_C {
                        let flags = unsafe { CGEventGetFlags(event) };
                        let has_cmd_or_ctrl =
                            (flags & (K_CG_EVENT_FLAG_MASK_COMMAND | K_CG_EVENT_FLAG_MASK_CONTROL))
                                != 0;
                        let has_shift_or_alt =
                            (flags & (K_CG_EVENT_FLAG_MASK_SHIFT | K_CG_EVENT_FLAG_MASK_ALTERNATE))
                                != 0;
                        if has_cmd_or_ctrl && !has_shift_or_alt {
                            USER_MANUAL_COPY_GEN.fetch_add(1, Ordering::SeqCst);
                            let is_ctrl_only = (flags & K_CG_EVENT_FLAG_MASK_COMMAND) == 0;
                            if is_ctrl_only {
                                USER_CTRL_C_GEN.fetch_add(1, Ordering::SeqCst);
                            } else {
                                USER_CMD_C_GEN.fetch_add(1, Ordering::SeqCst);
                            }
                            let _ = ctx.tx.send(MacHookAction::ManualCopy { is_ctrl_only });
                        } else {
                            ACTIVE_SELECTION_LIVE.store(false, Ordering::SeqCst);
                        }
                    } else if !matches!(keycode, 54..=63) {
                        // Any non-modifier physical keystroke (Cmd+A, arrows, typing) invalidates
                        // the mouse selection so subsequent copies are never overwritten.
                        ACTIVE_SELECTION_LIVE.store(false, Ordering::SeqCst);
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
    // so toggling permission ON in System Settings takes effect immediately without restart).
    // Uses `K_CG_EVENT_TAP_OPTION_DEFAULT` (0) first because `ListenOnly` (1) requires
    // separate `Input Monitoring` permission for `K_CG_EVENT_KEY_DOWN`, whereas `Default`
    // works directly under `Accessibility` (`AXIsProcessTrusted()`) so Cmd+C / Ctrl+C
    // detection is always active.
    thread::Builder::new()
        .name("pickbar-macos-tap".to_string())
        .spawn(move || unsafe {
            let ctx = Box::into_raw(Box::new(TapContext {
                tx,
                tap: ptr::null(),
                down_pos: None,
                down_time: None,
                down_in_self: false,
                down_in_screenshot_overlay: false,
                down_floating_window_id: None,
                down_window_owners: Vec::new(),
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
                for &(opts, ev_mask) in &[
                    (K_CG_EVENT_TAP_OPTION_DEFAULT, mask),
                    (K_CG_EVENT_TAP_OPTION_LISTEN_ONLY, mask),
                    (K_CG_EVENT_TAP_OPTION_DEFAULT, mouse_mask),
                    (K_CG_EVENT_TAP_OPTION_LISTEN_ONLY, mouse_mask),
                ] {
                    tap = CGEventTapCreate(
                        K_CG_HID_EVENT_TAP,
                        K_CG_HEAD_INSERT_EVENT_TAP,
                        opts,
                        ev_mask,
                        event_tap_callback,
                        ctx as *mut c_void,
                    );
                    if !tap.is_null() {
                        break;
                    }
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
                    MacHookAction::OutsideClick { x, y } => {
                        ACTIVE_SELECTION_LIVE.store(false, Ordering::SeqCst);
                        if let Some(real_pid) = resolve_clickable_external_pid_at_point(x, y) {
                            LAST_OUTSIDE_CLICK_PID.store(real_pid, Ordering::SeqCst);
                        } else if LAST_OUTSIDE_CLICK_PID.load(Ordering::SeqCst) <= 0 {
                            if let Some(front_pid) = frontmost_external_app_pid() {
                                LAST_OUTSIDE_CLICK_PID.store(front_pid, Ordering::SeqCst);
                            }
                        }
                        on_signal(SelectionSignal::OutsideClick);
                    }
                    MacHookAction::ScrollOutside => {
                        on_signal(SelectionSignal::ScrollOutside);
                    }
                    MacHookAction::Escape => {
                        ACTIVE_SELECTION_LIVE.store(false, Ordering::SeqCst);
                        debug_log("escape key -> cancel capture signal");
                        on_signal(SelectionSignal::Escape);
                    }
                    MacHookAction::ManualCopy { is_ctrl_only } => {
                        heal_manual_copy_if_needed(is_ctrl_only);
                    }
                    MacHookAction::SelectionCandidate {
                        x,
                        y,
                        down_x,
                        down_y,
                        gen_id,
                        cmd_c_gen_at_up,
                        ctrl_c_gen_at_up,
                        down_floating_window_id,
                        window_owners,
                    } => {
                        if !control.enabled.load(Ordering::SeqCst) {
                            debug_log("candidate skipped: selection disabled");
                            continue;
                        }
                        if !is_accessibility_trusted() {
                            debug_log("candidate skipped: missing Accessibility permission");
                            continue;
                        }
                        let pre_pasteboard = read_pre_candidate_pasteboard();
                        let pb_before_candidate = pre_pasteboard.change_count;
                        thread::sleep(Duration::from_millis(45));
                        if EVENT_GEN.load(Ordering::SeqCst) != gen_id {
                            debug_log("candidate aborted: superseded by newer input");
                            continue;
                        }
                        if let Some(wid) = down_floating_window_id {
                            if !is_cg_window_still_on_screen(wid) {
                                debug_log(&format!(
                                    "candidate skipped: floating overlay window {} closed on mouseUp",
                                    wid
                                ));
                                continue;
                            }
                        }
                        let focused_title = read_focused_app_name().unwrap_or_default();
                        let (front_name, front_bundle) = frontmost_app_name_and_bundle();
                        let app_name = if !focused_title.trim().is_empty() {
                            focused_title.clone()
                        } else {
                            front_name.clone().unwrap_or_default()
                        };
                        {
                            let excluded = control.excluded_apps.lock().unwrap();
                            let mut candidates: Vec<&str> = Vec::with_capacity(4 + window_owners.len());
                            if !focused_title.is_empty() {
                                candidates.push(focused_title.as_str());
                            }
                            if let Some(ref n) = front_name {
                                candidates.push(n.as_str());
                            }
                            if let Some(ref b) = front_bundle {
                                candidates.push(b.as_str());
                            }
                            for owner in &window_owners {
                                candidates.push(owner.as_str());
                            }
                            if is_any_app_identifier_excluded(&candidates, &excluded) {
                                debug_log(&format!(
                                    "candidate skipped: excluded app `{}`",
                                    app_name
                                ));
                                continue;
                            }
                        }
                        let selected = read_selected_text_macos(
                            Some(((down_x, down_y), (x, y))),
                            Some(&pre_pasteboard),
                            Some(gen_id),
                            &app_name,
                            cmd_c_gen_at_up,
                            ctrl_c_gen_at_up,
                        );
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
                                // If the user already pressed Ctrl+C or Cmd+C right after
                                // `mouseUp` while `SelectionCandidate` was completing, ensure
                                // NSPasteboard immediately holds `clean` (not a hijacked formula
                                // or an empty Ctrl+C no-op).
                                sync_pasteboard_if_manual_copy_occurred_since_up(
                                    &clean,
                                    &app_name,
                                    pb_before_candidate,
                                    cmd_c_gen_at_up,
                                    ctrl_c_gen_at_up,
                                );
                                SELECTION_DONE_PB_COUNT
                                    .store(read_current_pasteboard_change_count(), Ordering::SeqCst);
                                if let Ok(mut slot) = ACTIVE_MOUSE_SELECTION.lock() {
                                    *slot = Some(ActiveMouseSelection {
                                        text: clean.clone(),
                                        app_name: app_name.clone(),
                                        captured_at: Instant::now(),
                                    });
                                }
                                ACTIVE_SELECTION_LIVE.store(true, Ordering::SeqCst);
                                if let Some(src_pid) = frontmost_external_app_pid()
                                    .or_else(external_pid_at_last_outside_click)
                                {
                                    LAST_SELECTION_PID.store(src_pid, Ordering::SeqCst);
                                }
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

fn is_any_app_identifier_excluded(candidates: &[&str], excluded: &[String]) -> bool {
    if excluded.is_empty() {
        return false;
    }
    candidates.iter().any(|name| is_app_excluded(name, excluded))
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
    let cmd_c_gen = USER_CMD_C_GEN.load(Ordering::SeqCst);
    let ctrl_c_gen = USER_CTRL_C_GEN.load(Ordering::SeqCst);
    let (text, editable) =
        read_selected_text_macos(None, None, None, &app_name, cmd_c_gen, ctrl_c_gen)?;
    let clean = normalize_selected_text(&text)?;
    if let Some(src_pid) = frontmost_external_app_pid().or_else(external_pid_at_last_outside_click) {
        LAST_SELECTION_PID.store(src_pid, Ordering::SeqCst);
    }
    Some(SelectionPayload {
        text: clean,
        x: cx,
        y: cy,
        editable,
        app_name,
    })
}

fn is_physical_keyboard_event(source_pid: i64, user_data: i64) -> bool {
    user_data != PICKBAR_SYNTHETIC_EVENT_TAG && source_pid == 0
}

fn cf_string_to_rust(cf_str: CFStringRef) -> Option<String> {
    if cf_str.is_null() {
        return None;
    }
    unsafe {
        if CFGetTypeID(cf_str) != CFStringGetTypeID() {
            return None;
        }
        let fast = CFStringGetCStringPtr(cf_str, K_CF_STRING_ENCODING_UTF8);
        if !fast.is_null() {
            return CStr::from_ptr(fast).to_str().ok().map(|s| s.to_string());
        }
        let len = CFStringGetLength(cf_str);
        if len < 0 {
            return None;
        }
        let max_size = CFStringGetMaximumSizeForEncoding(len, K_CF_STRING_ENCODING_UTF8) + 1;
        if max_size <= 0 {
            return None;
        }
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

/// Enable `AXManualAccessibility = kCFBooleanTrue` once per external app PID so
/// Electron / Chromium editors (`agentero`, Obsidian, VS Code, Cursor) expose their
/// full `AXWebArea` DOM tree and `AXSelectedTextMarkerRange` without activating VoiceOver.
/// Returns `true` when `pid` was newly activated on this call.
unsafe fn ensure_ax_manual_accessibility_on_app(app_element: AXUIElementRef, pid: i32) -> bool {
    if app_element.is_null() || pid <= 0 || pid == (std::process::id() as i32) {
        return false;
    }
    let already_seen = ACTIVATED_AX_PIDS
        .lock()
        .map(|mut q| {
            if q.contains(&pid) {
                true
            } else {
                if q.len() >= MAX_ACTIVATED_AX_PIDS {
                    q.pop_front();
                }
                q.push_back(pid);
                false
            }
        })
        .unwrap_or(true);
    if already_seen {
        return false;
    }
    let attr_manual = make_cf_string(b"AXManualAccessibility\0");
    if !attr_manual.is_null() {
        let _ = AXUIElementSetAttributeValue(app_element, attr_manual, kCFBooleanTrue);
        CFRelease(attr_manual);
    }
    true
}

fn read_focused_app_name() -> Option<String> {
    unsafe {
        if !AXIsProcessTrusted() {
            return None;
        }
        let mut newly_activated = false;
        if let Some(ext_pid) = external_pid_at_last_outside_click() {
            let ext_app = AXUIElementCreateApplication(ext_pid);
            if !ext_app.is_null() {
                if ensure_ax_manual_accessibility_on_app(ext_app, ext_pid) {
                    newly_activated = true;
                }
                CFRelease(ext_app);
            }
        }

        let sys = AXUIElementCreateSystemWide();
        if sys.is_null() {
            if newly_activated {
                thread::sleep(Duration::from_millis(35));
            }
            return None;
        }
        let attr_app = make_cf_string(b"AXFocusedApplication\0");
        let mut focused_app: CFTypeRef = ptr::null();
        let err1 = AXUIElementCopyAttributeValue(sys, attr_app, &mut focused_app);
        CFRelease(attr_app);
        CFRelease(sys);
        if err1 != 0 || focused_app.is_null() {
            if newly_activated {
                thread::sleep(Duration::from_millis(35));
            }
            return None;
        }
        let mut focused_pid: i32 = 0;
        if AXUIElementGetPid(focused_app, &mut focused_pid) == 0 && focused_pid > 0 {
            if ensure_ax_manual_accessibility_on_app(focused_app, focused_pid) {
                newly_activated = true;
            }
        }
        let attr_title = make_cf_string(b"AXTitle\0");
        let mut title_val: CFTypeRef = ptr::null();
        let err2 = AXUIElementCopyAttributeValue(focused_app, attr_title, &mut title_val);
        CFRelease(attr_title);
        CFRelease(focused_app);
        if newly_activated {
            // Give Chromium/Electron one frame to populate its `AXWebArea` tree on
            // the very first drag after PickBar attaches to this PID.
            thread::sleep(Duration::from_millis(35));
        }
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
    raw_text: String,
    editable: bool,
    role: String,
    from_marker_range: bool,
    leaf_verified: bool,
    container_value: Option<String>,
    /// Screen rect (AX top-left coordinates) of the selected range, queried via
    /// `AXBoundsForTextMarkerRange` (preferred) or Cocoa `AXBoundsForRange`.
    bounds: Option<CGRect>,
    /// Screen rect (`AXPosition` + `AXSize`) of the AX element itself, when valid.
    element_frame: Option<CGRect>,
    /// True when the AX element reports a collapsed (<2x2 pt) frame, typical of
    /// hidden IME / CodeMirror / KaTeX math backing `<textarea>` focus traps.
    element_collapsed: bool,
}

/// Strip invisible embedded-widget / ProseMirror cursor-guard characters (`U+FFFC`
/// Object Replacement Character and `U+FEFF` Zero-Width No-Break Space) that Blink
/// and ProseMirror insert around KaTeX math blocks.
fn clean_ax_extracted_text(s: &str) -> String {
    if !s.contains('\u{fffc}') && !s.contains('\u{feff}') {
        return s.to_string();
    }
    s.chars()
        .filter(|&c| c != '\u{fffc}' && c != '\u{feff}')
        .collect()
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

unsafe fn read_ax_string_attr(element: AXUIElementRef, attr_cstr: &[u8]) -> Option<String> {
    let attr = make_cf_string(attr_cstr);
    let mut val: CFTypeRef = ptr::null();
    let err = AXUIElementCopyAttributeValue(element, attr, &mut val);
    CFRelease(attr);
    if err != 0 || val.is_null() {
        return None;
    }
    let out = cf_string_to_rust(val);
    CFRelease(val);
    out
}

unsafe fn read_ax_role_and_editable(element: AXUIElementRef) -> (String, bool) {
    let role = read_ax_string_attr(element, b"AXRole\0").unwrap_or_default();
    let mut editable = matches!(
        role.as_str(),
        "AXTextField" | "AXTextArea" | "AXComboBox" | "AXSearchField"
    );
    if let Some(explicit_editable) = read_ax_bool_attr(element, b"AXEditable\0") {
        editable = explicit_editable;
    }
    (role, editable)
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
    let mut bounds: Option<CGRect> = None;

    // 1. WebKit / Chromium / Electron DOM marker path FIRST:
    //    `AXSelectedTextMarkerRange` -> `AXBoundsForTextMarkerRange` uses direct
    //    leaf `(node_id, offset)` markers without Blink `CFRange` UTF-16 offset drift.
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

    if bounds.is_some() {
        return bounds;
    }

    // 2. Native AppKit / Cocoa fallback: `AXSelectedTextRange` (CFRange) -> `AXBoundsForRange`
    let attr_range = make_cf_string(b"AXSelectedTextRange\0");
    let mut range_val: CFTypeRef = ptr::null();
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

    bounds
}

unsafe fn read_ax_marker_range_string(element: AXUIElementRef) -> Option<String> {
    let attr_marker_range = make_cf_string(b"AXSelectedTextMarkerRange\0");
    let mut marker_range_val: CFTypeRef = ptr::null();
    let mut out: Option<String> = None;
    if AXUIElementCopyAttributeValue(element, attr_marker_range, &mut marker_range_val) == 0
        && !marker_range_val.is_null()
    {
        let attr_str_for_range = make_cf_string(b"AXStringForTextMarkerRange\0");
        let mut str_val: CFTypeRef = ptr::null();
        if AXUIElementCopyParameterizedAttributeValue(
            element,
            attr_str_for_range,
            marker_range_val,
            &mut str_val,
        ) == 0
            && !str_val.is_null()
        {
            out = cf_string_to_rust(str_val);
            CFRelease(str_val);
        }
        CFRelease(attr_str_for_range);
        CFRelease(marker_range_val);
    }
    CFRelease(attr_marker_range);
    out.filter(|s| !clean_ax_extracted_text(s).trim().is_empty())
}

unsafe fn extract_ax_selection_from_element(element: AXUIElementRef) -> Option<AxSelection> {
    let (role, editable) = read_ax_role_and_editable(element);
    let (element_frame, element_collapsed) = read_ax_element_geometry(element);

    // CRITICAL: Always query `AXSelectedTextMarkerRange` -> `AXStringForTextMarkerRange`
    // FIRST. On Chromium `<div contenteditable="true">` (`AXRole = AXTextArea`, e.g.
    // `agentero` ProseMirror + KaTeX), legacy `AXSelectedText` slices `[AXValue
    // substringWithRange: AXSelectedTextRange]`, whose `CFRange.location` shifts by +N
    // UTF-16 code units across earlier KaTeX widgets while `AXSelectedTextMarkerRange`
    // anchors directly to the leaf DOM text nodes.
    let (raw_text, from_marker_range) = if let Some(marker_str) = read_ax_marker_range_string(element)
    {
        (marker_str, true)
    } else {
        let legacy = read_ax_string_attr(element, b"AXSelectedText\0")
            .filter(|v| !clean_ax_extracted_text(v).trim().is_empty())?;
        (legacy, false)
    };

    let text = clean_ax_extracted_text(&raw_text);
    if text.trim().is_empty() {
        return None;
    }

    let container_value = if !element_collapsed
        && matches!(role.as_str(), "AXTextArea" | "AXTextField")
    {
        read_ax_string_attr(element, b"AXValue\0")
            .filter(|v| !v.is_empty() && v.len() <= MAX_AX_CONTAINER_VALUE_BYTES)
    } else {
        None
    };

    let bounds = read_ax_selection_bounds(element);

    Some(AxSelection {
        text,
        raw_text,
        editable: editable && !element_collapsed,
        role,
        from_marker_range,
        leaf_verified: false,
        container_value,
        bounds,
        element_frame,
        element_collapsed,
    })
}

fn ax_candidate_rank(sel: &AxSelection) -> (bool, bool, bool) {
    (
        sel.bounds.is_some(),
        sel.role == "AXWebArea",
        sel.from_marker_range,
    )
}

/// Walk up to `max_levels` `AXParent` nodes starting from `start_element` (consuming
/// ownership of `start_element`), returning `(best_non_collapsed, level0_raw)`.
///
/// Never stops prematurely on an inner `<div contenteditable="true">` (`AXTextArea`)
/// so enclosing `AXWebArea` roots in Electron/Chromium editors are always reached,
/// while preserving `editable = true` and `container_value` from inner `AXTextArea` nodes.
unsafe fn walk_ax_ancestors_for_selection(
    mut current: AXUIElementRef,
    max_levels: usize,
) -> (Option<AxSelection>, Option<AxSelection>) {
    if current.is_null() {
        return (None, None);
    }
    let attr_parent = make_cf_string(b"AXParent\0");
    let mut best: Option<AxSelection> = None;
    let mut immediate_level0: Option<AxSelection> = None;
    let mut saw_editable = false;
    let mut nearest_container_value: Option<String> = None;

    for level in 0..max_levels {
        let (_, node_editable) = read_ax_role_and_editable(current);
        let (_, node_collapsed) = read_ax_element_geometry(current);
        if node_editable && !node_collapsed {
            saw_editable = true;
        }

        if let Some(mut sel) = extract_ax_selection_from_element(current) {
            if level == 0 {
                immediate_level0 = Some(sel.clone());
            }
            if !sel.element_collapsed && !sel.text.trim().is_empty() {
                if sel.editable {
                    saw_editable = true;
                } else if saw_editable {
                    sel.editable = true;
                }
                if sel.container_value.is_some() {
                    nearest_container_value = sel.container_value.clone();
                } else if nearest_container_value.is_some() {
                    sel.container_value = nearest_container_value.clone();
                }

                let is_top_web_area =
                    sel.role == "AXWebArea" && sel.bounds.is_some() && sel.from_marker_range;
                let replace = match best {
                    None => true,
                    Some(ref prev) => ax_candidate_rank(&sel) >= ax_candidate_rank(prev),
                };
                if replace {
                    best = Some(sel);
                }
                if is_top_web_area {
                    break;
                }
            }
        } else if !node_collapsed && nearest_container_value.is_none() {
            let (role, _) = read_ax_role_and_editable(current);
            if matches!(role.as_str(), "AXTextArea" | "AXTextField") {
                nearest_container_value = read_ax_string_attr(current, b"AXValue\0")
                    .filter(|v| !v.is_empty() && v.len() <= MAX_AX_CONTAINER_VALUE_BYTES);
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

    if let Some(ref mut b) = best {
        if saw_editable {
            b.editable = true;
        }
        if b.container_value.is_none() {
            b.container_value = nearest_container_value;
        }
    }
    (best, immediate_level0)
}

fn read_via_ax_focused_with_raw() -> (Option<AxSelection>, Option<AxSelection>) {
    unsafe {
        if !AXIsProcessTrusted() {
            return (None, None);
        }
        let sys = AXUIElementCreateSystemWide();
        if sys.is_null() {
            return (None, None);
        }
        let attr_focused = make_cf_string(b"AXFocusedUIElement\0");
        let mut current: CFTypeRef = ptr::null();
        let err = AXUIElementCopyAttributeValue(sys, attr_focused, &mut current);
        CFRelease(attr_focused);
        CFRelease(sys);
        if err != 0 || current.is_null() {
            return (None, None);
        }
        walk_ax_ancestors_for_selection(current, 14)
    }
}

/// Hit-test the accessibility hierarchy directly under `(x, y)` (walking up to
/// 14 parent nodes so deep inline spans reach their enclosing `AXWebArea` root).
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
        walk_ax_ancestors_for_selection(current, 14).0
    }
}

/// Read the `AXValue` of the leaf `AXStaticText` node on screen line `y` near `x`.
/// If `(x, y)` lands in blank left/right paragraph margin whitespace, probes inward
/// along `dir` (`+1` rightward for selection start, `-1` leftward for selection end)
/// on the exact same vertical line `y`.
fn read_leaf_static_text_near_point(
    x: i32,
    y: i32,
    dir: i32,
    frame_opt: Option<CGRect>,
) -> Option<String> {
    unsafe {
        if !AXIsProcessTrusted() {
            return None;
        }
        let sys = AXUIElementCreateSystemWide();
        if sys.is_null() {
            return None;
        }
        let step = if dir >= 0 { 1 } else { -1 };
        let offsets = [
            0,
            18 * step,
            48 * step,
            96 * step,
            180 * step,
            300 * step,
            -12 * step,
        ];
        let mut found: Option<String> = None;

        for dx in offsets {
            let px = x + dx;
            if let Some(frame) = frame_opt {
                if dx != 0
                    && ((px as f64) < frame.origin.x + 4.0
                        || (px as f64) > frame.origin.x + frame.size.width - 4.0)
                {
                    continue;
                }
            }
            let mut elem: AXUIElementRef = ptr::null();
            let err = AXUIElementCopyElementAtPosition(sys, px as f32, y as f32, &mut elem);
            if err != 0 || elem.is_null() {
                continue;
            }
            let role = read_ax_string_attr(elem, b"AXRole\0").unwrap_or_default();
            if role == "AXStaticText" {
                if let Some(val) = read_ax_string_attr(elem, b"AXValue\0") {
                    let clean = clean_ax_extracted_text(&val);
                    if !clean.trim().is_empty() {
                        found = Some(val);
                        CFRelease(elem);
                        break;
                    }
                }
            }
            CFRelease(elem);
        }

        CFRelease(sys);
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
        for _ in 0..5 {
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
            let (_, role_editable) = read_ax_role_and_editable(current);
            if role_editable {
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
    let h_tol = 24.0;
    let v_tol = 9.0;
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
    let max_height = if drag_span <= 12.0 {
        drag_span + 56.0
    } else {
        drag_span * 1.25 + 68.0
    };
    rect.size.height <= max_height
}

/// Check whether `sel` plausibly starts inside `start_leaf`:
/// either `sel` is wholly contained inside `start_leaf`, starts with `>= 4` non-ws
/// characters found inside `start_leaf`, or crosses out of the right end of `start_leaf`
/// (so a non-empty prefix of `sel` matches a suffix of `start_leaf`).
fn has_leading_overlap(sel: &str, start_leaf: &str) -> bool {
    let s = collapse_non_ws(&clean_ax_extracted_text(sel));
    let l = collapse_non_ws(&clean_ax_extracted_text(start_leaf));
    if s.is_empty() || l.is_empty() {
        return true;
    }
    if l.contains(&s) || s.starts_with(&l) {
        return true;
    }
    let s_chars: Vec<char> = s.chars().collect();
    let l_chars: Vec<char> = l.chars().collect();
    let probe_len = s_chars.len().min(l_chars.len()).min(4);
    if probe_len > 0 {
        let probe: String = s_chars[..probe_len].iter().collect();
        if l.contains(&probe) {
            return true;
        }
    }
    let min_cross = if l_chars.len() >= 2 { 2 } else { 1 };
    let max_cross = s_chars.len().min(l_chars.len()).min(16);
    for k in min_cross..=max_cross {
        if s_chars[..k] == l_chars[l_chars.len() - k..] {
            return true;
        }
    }
    false
}

/// Symmetrical check for whether `sel` plausibly ends inside `end_leaf`.
fn has_trailing_overlap(sel: &str, end_leaf: &str) -> bool {
    let s = collapse_non_ws(&clean_ax_extracted_text(sel));
    let l = collapse_non_ws(&clean_ax_extracted_text(end_leaf));
    if s.is_empty() || l.is_empty() {
        return true;
    }
    if l.contains(&s) || s.ends_with(&l) {
        return true;
    }
    let s_chars: Vec<char> = s.chars().collect();
    let l_chars: Vec<char> = l.chars().collect();
    let probe_len = s_chars.len().min(l_chars.len()).min(4);
    if probe_len > 0 {
        let probe: String = s_chars[s_chars.len() - probe_len..].iter().collect();
        if l.contains(&probe) {
            return true;
        }
    }
    let min_cross = if l_chars.len() >= 2 { 2 } else { 1 };
    let max_cross = s_chars.len().min(l_chars.len()).min(16);
    for k in min_cross..=max_cross {
        if s_chars[s_chars.len() - k..] == l_chars[..k] {
            return true;
        }
    }
    false
}

fn leaves_confirm_selection(
    sel: &str,
    start_leaf: Option<&str>,
    end_leaf: Option<&str>,
) -> bool {
    let has_any = start_leaf.map(|s| !s.trim().is_empty()).unwrap_or(false)
        || end_leaf.map(|s| !s.trim().is_empty()).unwrap_or(false);
    if !has_any {
        return false;
    }
    let start_ok = start_leaf
        .filter(|s| !s.trim().is_empty())
        .map(|sl| has_leading_overlap(sel, sl))
        .unwrap_or(true);
    let end_ok = end_leaf
        .filter(|s| !s.trim().is_empty())
        .map(|el| has_trailing_overlap(sel, el))
        .unwrap_or(true);
    start_ok && end_ok
}

fn is_widget_or_line_break_char(c: char) -> bool {
    matches!(c, '\n' | '\r' | '\u{feff}' | '\u{fffc}')
}

fn untrimmed_boundary_matches_leaf(cand: &str, leaf: &str, check_start: bool) -> bool {
    let cand_chars: Vec<char> = cand.chars().collect();
    if cand_chars.is_empty() {
        return false;
    }
    if check_start {
        if is_widget_or_line_break_char(cand_chars[0]) && !leaf.starts_with(cand_chars[0]) {
            return false;
        }
        let n = cand_chars.len().min(4);
        let probe: String = cand_chars[..n].iter().collect();
        if leaf.contains(&probe) {
            return true;
        }
        has_leading_overlap(cand, leaf)
    } else {
        let last = cand_chars[cand_chars.len() - 1];
        if is_widget_or_line_break_char(last) && !leaf.ends_with(last) {
            return false;
        }
        let n = cand_chars.len().min(4);
        let probe: String = cand_chars[cand_chars.len() - n..].iter().collect();
        if leaf.contains(&probe) {
            return true;
        }
        has_trailing_overlap(cand, leaf)
    }
}

/// Repair any Chromium `CFRange` UTF-16 offset drift (`+K` or `-K` code units inside
/// `container_value`) when `raw_selected` spills outside the leaf `AXStaticText` nodes
/// hit at the drag start/end coordinates.
///
/// Operates in raw UTF-16 space BEFORE stripping `U+FEFF` / `U+FFFC` so exact UTF-16
/// selection length `L` is preserved (`+18` missing prefix == `+18` trailing spillover).
fn repair_shifted_ax_text_with_leaves(
    raw_selected: &str,
    container_value: Option<&str>,
    start_leaf: Option<&str>,
    end_leaf: Option<&str>,
) -> String {
    let cleaned = clean_ax_extracted_text(raw_selected);
    if cleaned.trim().is_empty() {
        return cleaned;
    }
    let sl_opt = start_leaf.filter(|s| !s.trim().is_empty());
    let el_opt = end_leaf.filter(|s| !s.trim().is_empty());
    if sl_opt.is_none() && el_opt.is_none() {
        return cleaned;
    }

    let start_ok = sl_opt
        .map(|sl| has_leading_overlap(&cleaned, sl))
        .unwrap_or(true);
    let end_ok = el_opt
        .map(|el| has_trailing_overlap(&cleaned, el))
        .unwrap_or(true);
    if start_ok && end_ok {
        return cleaned;
    }

    let Some(container) = container_value.filter(|c| !c.is_empty()) else {
        return cleaned;
    };
    let container_u16: Vec<u16> = container.encode_utf16().collect();
    let raw_u16: Vec<u16> = raw_selected.encode_utf16().collect();
    let len = raw_u16.len();
    if len == 0 || len > container_u16.len() {
        return cleaned;
    }

    let max_shift: usize = 256;
    let mut raw_positions: Vec<usize> = Vec::new();
    for pos in 0..=(container_u16.len() - len) {
        if container_u16[pos..pos + len] == raw_u16[..] {
            raw_positions.push(pos);
            if raw_positions.len() >= 4 {
                break;
            }
        }
    }

    let candidate_matches = |cand: &str| -> bool {
        let s_match = sl_opt
            .map(|sl| untrimmed_boundary_matches_leaf(cand, sl, true))
            .unwrap_or(true);
        let e_match = el_opt
            .map(|el| untrimmed_boundary_matches_leaf(cand, el, false))
            .unwrap_or(true);
        s_match && e_match
    };

    for raw_pos in raw_positions {
        // 1. Forward shift (`+k`): `raw_selected` spilled past `end_leaf` -> shift backward (`raw_pos - k`).
        if !end_ok || !start_ok {
            let max_back = raw_pos.min(max_shift);
            let mut first_valid: Option<String> = None;
            for k in 1..=max_back {
                let cand_start = raw_pos - k;
                let Ok(cand) = String::from_utf16(&container_u16[cand_start..cand_start + len])
                else {
                    continue;
                };
                if !candidate_matches(&cand) {
                    continue;
                }
                let at_block_or_span_start = cand_start == 0
                    || matches!(
                        container_u16[cand_start - 1],
                        0x000A | 0x000D | 0xFEFF | 0xFFFC
                    )
                    || sl_opt
                        .map(|sl| {
                            let prefix: String = cand.chars().take(4).collect();
                            !prefix.is_empty() && sl.starts_with(&prefix)
                        })
                        .unwrap_or(false);
                if at_block_or_span_start {
                    return clean_ax_extracted_text(&cand);
                }
                if first_valid.is_none() {
                    first_valid = Some(cand);
                }
            }
            if let Some(best_cand) = first_valid {
                return clean_ax_extracted_text(&best_cand);
            }
        }

        // 2. Backward shift (`-k`): `raw_selected` started before `start_leaf` -> shift forward (`raw_pos + k`).
        if !start_ok {
            let max_fwd = (container_u16.len() - len - raw_pos).min(max_shift);
            for k in 1..=max_fwd {
                let cand_start = raw_pos + k;
                let Ok(cand) = String::from_utf16(&container_u16[cand_start..cand_start + len])
                else {
                    continue;
                };
                if candidate_matches(&cand) {
                    return clean_ax_extracted_text(&cand);
                }
            }
        }
    }

    cleaned
}

fn ordered_drag_endpoints(down: (i32, i32), up: (i32, i32)) -> ((i32, i32), (i32, i32)) {
    if (down.1 - up.1).abs() > 8 {
        if down.1 < up.1 {
            (down, up)
        } else {
            (up, down)
        }
    } else if down.0 <= up.0 {
        (down, up)
    } else {
        (up, down)
    }
}

#[derive(Default)]
struct AxHistory {
    /// Most recent raw `AXSelectedText` seen by PickBar.
    last_ax_text: Option<String>,
    /// Most recent selection text actually delivered to PickBar UI.
    last_delivered_text: Option<String>,
    /// `AXSelectedText` / hijacked clipboard strings proven stale (contradicted by
    /// verified bounds / drag leaves or rejected by element/selection geometry).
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
/// bounds while holding a stale selection from an earlier block.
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
            if sel.from_marker_range && sel.leaf_verified {
                return !history.is_poisoned(&sel.text);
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

/// Stricter geometry verification: requires concrete `AXBoundsForRange` or
/// `AXBoundsForTextMarkerRange` matching the drag endpoints. Elements with
/// `bounds == None` (typical of stuck CodeMirror/KaTeX math `<textarea>` focus
/// traps) NEVER pass this check.
fn has_verified_ax_bounds(
    sel: &AxSelection,
    drag_anchors: Option<((i32, i32), (i32, i32))>,
) -> bool {
    if !is_ax_element_plausible_for_drag(sel, drag_anchors) {
        return false;
    }
    match (drag_anchors, sel.bounds) {
        (Some((down, up)), Some(rect)) => ax_selection_matches_drag(down, up, rect),
        (None, Some(_)) => true,
        _ => false,
    }
}

/// Pure decision helper (unit-tested below): can a delayed AX `recheck` be accepted
/// after `Cmd+C` produced zero pasteboard change?
///
/// Never accepts an unchanging, bounds-less `AXSelectedText` on a mouse drag — that
/// was how a stuck formula widget (`bounds == None`) leaked through when `Cmd+C` failed.
fn should_accept_ax_fallback_after_empty_clipboard(
    initial_ax_text: &str,
    recheck: &AxSelection,
    drag_anchors: Option<((i32, i32), (i32, i32))>,
    history: &AxHistory,
) -> bool {
    let clean = recheck.text.trim();
    if clean.is_empty() || !is_ax_element_plausible_for_drag(recheck, drag_anchors) {
        return false;
    }
    if history.is_suspicious(clean, true) {
        return false;
    }
    let verified_bounds = has_verified_ax_bounds(recheck, drag_anchors);
    let updated_since_first_read = clean != initial_ax_text.trim();
    match drag_anchors {
        Some(_) => verified_bounds || updated_since_first_read,
        None => true,
    }
}

/// Reconcile a non-empty clipboard probe `copied` against an `AxSelection` candidate
/// and optional drag-endpoint leaf text.
///
/// Protects against `agentero` / ProseMirror+KaTeX hidden `<textarea>` focus traps
/// where synthetic `Cmd+C` copies an earlier math formula (`$$\n\mathrm{Soft}...\n$$`)
/// even though the user dragged across an unrelated prose paragraph.
fn reconcile_clipboard_and_ax_selection(
    copied: &str,
    ax_opt: Option<&AxSelection>,
    drag_anchors: Option<((i32, i32), (i32, i32))>,
    drag_leaf_probe: Option<&str>,
    fallback_editable: bool,
    history: &mut AxHistory,
) -> Option<(String, bool, bool)> {
    if let Some(ax_sel) = ax_opt {
        let same_content = collapse_non_ws(copied) == collapse_non_ws(&ax_sel.text)
            || shares_selection_content(&ax_sel.text, copied);
        let ax_verified =
            has_verified_ax_bounds(ax_sel, drag_anchors) && !history.is_poisoned(&ax_sel.text);
        if !same_content && (history.is_poisoned(copied) || ax_verified) {
            history.poison(copied);
            if ax_verified || (drag_anchors.is_none() && !history.is_poisoned(&ax_sel.text)) {
                history.record_verified_ax(&ax_sel.text);
                return Some((ax_sel.text.clone(), ax_sel.editable, true));
            }
            return None;
        }

        let contradicted = if !same_content {
            Some(ax_sel.text.as_str())
        } else {
            Some(copied)
        };
        history.record_clipboard_delivery(copied, contradicted);
        let editable = if ax_verified {
            ax_sel.editable
        } else {
            fallback_editable
        };
        return Some((copied.to_string(), editable, false));
    }

    // No AX selection candidate: if `copied` is an already-poisoned stuck focus-trap
    // formula AND the leaf text directly under the drag does not share content with
    // `copied`, refuse to pollute `ACTIVE_MOUSE_SELECTION` with the stuck formula.
    if drag_anchors.is_some() && history.is_poisoned(copied) {
        if let Some(leaf) = drag_leaf_probe.filter(|s| !s.trim().is_empty()) {
            if !shares_selection_content(leaf, copied) {
                return None;
            }
        }
    }

    history.record_clipboard_delivery(copied, None);
    Some((copied.to_string(), fallback_editable, false))
}

fn verify_and_repair_ax_candidate_for_drag(
    mut sel: AxSelection,
    drag_anchors: Option<((i32, i32), (i32, i32))>,
) -> AxSelection {
    if let Some((down, up)) = drag_anchors {
        let (start_pt, end_pt) = ordered_drag_endpoints(down, up);
        let start_leaf =
            read_leaf_static_text_near_point(start_pt.0, start_pt.1, 1, sel.element_frame);
        let end_leaf =
            read_leaf_static_text_near_point(end_pt.0, end_pt.1, -1, sel.element_frame);
        let repaired = repair_shifted_ax_text_with_leaves(
            &sel.raw_text,
            sel.container_value.as_deref(),
            start_leaf.as_deref(),
            end_leaf.as_deref(),
        );
        sel.leaf_verified =
            leaves_confirm_selection(&repaired, start_leaf.as_deref(), end_leaf.as_deref());
        sel.text = repaired;
    }
    sel
}

fn read_best_ax_candidate(
    drag_anchors: Option<((i32, i32), (i32, i32))>,
) -> Option<AxSelection> {
    let (focused, focused_immediate) = read_via_ax_focused_with_raw();

    // If the immediate `AXFocusedUIElement` is a collapsed (<2x2 pt) or distant
    // hidden `<textarea>` (e.g. `agentero`'s stuck KaTeX math widget), poison its
    // stale selection immediately so neither AX fallback nor hijacked `Cmd+C` can
    // leak that formula into PickBar or the user's clipboard.
    if let Some(ref raw_focus) = focused_immediate {
        if !raw_focus.text.trim().is_empty()
            && (raw_focus.element_collapsed
                || (drag_anchors.is_some()
                    && (!is_ax_element_plausible_for_drag(raw_focus, drag_anchors)
                        || raw_focus.bounds.is_none())))
        {
            let focus_differs_from_best = focused
                .as_ref()
                .map(|b| collapse_non_ws(&b.text) != collapse_non_ws(&raw_focus.text))
                .unwrap_or(raw_focus.element_collapsed || !is_ax_element_plausible_for_drag(raw_focus, drag_anchors));
            if focus_differs_from_best {
                if let Ok(mut hist) = AX_HISTORY.lock() {
                    hist.poison(&raw_focus.text);
                }
            }
        }
    }

    if let Some(ref sel) = focused {
        // Short-circuit on `focused` only when it already reached a verified-bounds
        // element (`AXWebArea` or verified native control) matching the drag.
        if !sel.text.trim().is_empty()
            && has_verified_ax_bounds(sel, drag_anchors)
            && (sel.role == "AXWebArea" || sel.from_marker_range || drag_anchors.is_none())
        {
            return Some(verify_and_repair_ax_candidate_for_drag(
                sel.clone(),
                drag_anchors,
            ));
        }
    }

    if let Some((down, up)) = drag_anchors {
        // Probe `up` first, then `down` (multi-paragraph drags frequently end in the
        // blank right margin past the last character while `down` sits directly on text).
        let mut point_hit = read_via_ax_at_point(up.0, up.1);
        let up_verified = point_hit
            .as_ref()
            .map(|h| !h.text.trim().is_empty() && has_verified_ax_bounds(h, drag_anchors))
            .unwrap_or(false);
        if !up_verified && (down.0 != up.0 || down.1 != up.1) {
            if let Some(down_hit) = read_via_ax_at_point(down.0, down.1) {
                if !down_hit.text.trim().is_empty()
                    && (has_verified_ax_bounds(&down_hit, drag_anchors) || point_hit.is_none())
                {
                    point_hit = Some(down_hit);
                }
            }
        }

        if let Some(hit) = point_hit {
            if !hit.text.trim().is_empty() && is_ax_element_plausible_for_drag(&hit, drag_anchors) {
                let focused_poisoned_or_unverified = focused
                    .as_ref()
                    .map(|f| {
                        f.text.trim().is_empty()
                            || !has_verified_ax_bounds(f, drag_anchors)
                            || (hit.role == "AXWebArea" && f.role != "AXWebArea")
                            || AX_HISTORY
                                .lock()
                                .map(|h| h.is_poisoned(&f.text))
                                .unwrap_or(false)
                    })
                    .unwrap_or(true);
                if has_verified_ax_bounds(&hit, drag_anchors) || focused_poisoned_or_unverified {
                    if let Some(ref bad_focused) = focused {
                        if !bad_focused.text.trim().is_empty()
                            && collapse_non_ws(&bad_focused.text) != collapse_non_ws(&hit.text)
                        {
                            if let Ok(mut hist) = AX_HISTORY.lock() {
                                hist.poison(&bad_focused.text);
                            }
                        }
                    }
                    return Some(verify_and_repair_ax_candidate_for_drag(hit, drag_anchors));
                }
            }
        }
    }

    focused.map(|sel| verify_and_repair_ax_candidate_for_drag(sel, drag_anchors))
}

/// Check whether `(x, y)` sits directly on a non-text chrome control (scrollbar,
/// slider, splitter, menu bar, or resize thumb) where synthetic `Cmd+C` should be skipped.
fn is_non_text_ui_control_at_point(x: i32, y: i32) -> bool {
    unsafe {
        if !AXIsProcessTrusted() {
            return false;
        }
        let sys = AXUIElementCreateSystemWide();
        if sys.is_null() {
            return false;
        }
        let mut elem: AXUIElementRef = ptr::null();
        let err = AXUIElementCopyElementAtPosition(sys, x as f32, y as f32, &mut elem);
        CFRelease(sys);
        if err != 0 || elem.is_null() {
            return false;
        }
        let role = read_ax_string_attr(elem, b"AXRole\0").unwrap_or_default();
        CFRelease(elem);
        matches!(
            role.as_str(),
            "AXScrollBar"
                | "AXValueIndicator"
                | "AXSlider"
                | "AXSplitter"
                | "AXMenuBar"
                | "AXMenuBarItem"
                | "AXMenu"
                | "AXMenuItem"
                | "AXGrowArea"
        )
    }
}

/// Hybrid macOS selection reader:
/// 1. Reads the verified `AXWebArea` / Cocoa selection via `AXSelectedTextMarkerRange`
///    -> `AXStringForTextMarkerRange` + `AXBoundsForTextMarkerRange` (with coordinate-anchored
///    leaf `AXStaticText` verification & UTF-16 drift repair). When verified bounds match
///    the drag, returns directly in <5ms with ZERO synthetic `Cmd+C` (so stuck math
///    `<textarea>` focus traps in `agentero` never fire and clipboard HUDs stay quiet).
/// 2. When `AX` lacks verified bounds (e.g. canvas/PDF/custom controls), probes `Cmd+C` via
///    `read_via_clipboard` and reconciles against `AX` + `AX_HISTORY` so hijacked formulas
///    are filtered out and poisoned.
fn read_selected_text_macos(
    drag_anchors: Option<((i32, i32), (i32, i32))>,
    pre_pasteboard: Option<&PreCandidatePasteboard>,
    gen_id: Option<u64>,
    focused_app_name: &str,
    cmd_c_gen_at_up: u64,
    ctrl_c_gen_at_up: u64,
) -> Option<(String, bool)> {
    if let Some((_, up)) = drag_anchors {
        if is_non_text_ui_control_at_point(up.0, up.1) {
            return None;
        }
    }

    let ax_opt = read_best_ax_candidate(drag_anchors);
    if let Some(ref sel) = ax_opt {
        let trusted = AX_HISTORY
            .lock()
            .map(|mut hist| {
                let ok = can_trust_ax_without_clipboard(sel, drag_anchors, &hist);
                if ok {
                    hist.record_verified_ax(&sel.text);
                }
                ok
            })
            .unwrap_or(false);
        if trusted {
            let editable = sel.editable
                || drag_anchors
                    .map(|(_, up)| is_editable_element_at_point(up.0, up.1))
                    .unwrap_or(false);
            return Some((sel.text.clone(), editable));
        }
    }

    let fallback_editable = drag_anchors
        .map(|(_, up)| is_editable_element_at_point(up.0, up.1))
        .unwrap_or(false);

    if let Some(copied) = read_via_clipboard(
        pre_pasteboard,
        gen_id,
        focused_app_name,
        cmd_c_gen_at_up,
        ctrl_c_gen_at_up,
    ) {
        let drag_leaf_probe = if ax_opt.is_none() {
            drag_anchors.and_then(|(down, up)| {
                let (start_pt, end_pt) = ordered_drag_endpoints(down, up);
                read_leaf_static_text_near_point(start_pt.0, start_pt.1, 1, None).or_else(|| {
                    read_leaf_static_text_near_point(end_pt.0, end_pt.1, -1, None)
                })
            })
        } else {
            None
        };

        let reconciled = AX_HISTORY
            .lock()
            .ok()
            .and_then(|mut hist| {
                reconcile_clipboard_and_ax_selection(
                    &copied,
                    ax_opt.as_ref(),
                    drag_anchors,
                    drag_leaf_probe.as_deref(),
                    fallback_editable,
                    &mut hist,
                )
            });

        if let Some((final_text, editable, _used_ax)) = reconciled {
            return Some((final_text, editable));
        }
        return None;
    }

    // Fallback when Cmd+C produced zero pasteboard change (e.g. non-copyable native control).
    let initial_ax_text = ax_opt
        .as_ref()
        .map(|s| s.text.as_str())
        .unwrap_or_default();
    thread::sleep(Duration::from_millis(35));
    if let Some(recheck) = read_best_ax_candidate(drag_anchors).or(ax_opt.clone()) {
        let accept = AX_HISTORY
            .lock()
            .map(|mut hist| {
                let ok = should_accept_ax_fallback_after_empty_clipboard(
                    initial_ax_text,
                    &recheck,
                    drag_anchors,
                    &hist,
                );
                if ok {
                    hist.record_verified_ax(&recheck.text);
                } else if drag_anchors.is_some() && recheck.bounds.is_none() {
                    hist.poison(&recheck.text);
                }
                ok
            })
            .unwrap_or(false);
        if accept {
            let editable = if has_verified_ax_bounds(&recheck, drag_anchors) {
                recheck.editable || fallback_editable
            } else {
                fallback_editable
            };
            return Some((recheck.text, editable));
        }
    }

    None
}

fn is_shift_or_alt_down() -> bool {
    let flags = unsafe { CGEventSourceFlagsState(K_CG_EVENT_SOURCE_STATE_HID_SYSTEM_STATE) };
    let mask = K_CG_EVENT_FLAG_MASK_SHIFT | K_CG_EVENT_FLAG_MASK_ALTERNATE;
    (flags & mask) != 0
}

fn is_copy_chord_physically_down() -> bool {
    unsafe {
        let c_down =
            CGEventSourceKeyState(K_CG_EVENT_SOURCE_STATE_HID_SYSTEM_STATE, K_VK_ANSI_C as u16);
        if !c_down {
            return false;
        }
        let flags = CGEventSourceFlagsState(K_CG_EVENT_SOURCE_STATE_HID_SYSTEM_STATE);
        (flags & (K_CG_EVENT_FLAG_MASK_COMMAND | K_CG_EVENT_FLAG_MASK_CONTROL)) != 0
    }
}

fn frontmost_app_pid() -> Option<i32> {
    unsafe {
        let pool: *mut AnyObject = objc2::msg_send![objc2::class!(NSAutoreleasePool), new];
        let ws: *mut AnyObject = objc2::msg_send![objc2::class!(NSWorkspace), sharedWorkspace];
        let pid = if !ws.is_null() {
            let front: *mut AnyObject = objc2::msg_send![ws, frontmostApplication];
            if !front.is_null() {
                let p: i32 = objc2::msg_send![front, processIdentifier];
                if p > 0 { Some(p) } else { None }
            } else {
                None
            }
        } else {
            None
        };
        if !pool.is_null() {
            let _: () = objc2::msg_send![pool, drain];
        }
        pid
    }
}

fn frontmost_app_name_and_bundle() -> (Option<String>, Option<String>) {
    unsafe {
        let pool: *mut AnyObject = objc2::msg_send![objc2::class!(NSAutoreleasePool), new];
        let ws: *mut AnyObject = objc2::msg_send![objc2::class!(NSWorkspace), sharedWorkspace];
        let mut name_out: Option<String> = None;
        let mut bundle_out: Option<String> = None;
        if !ws.is_null() {
            let front: *mut AnyObject = objc2::msg_send![ws, frontmostApplication];
            if !front.is_null() {
                let loc_name: *mut AnyObject = objc2::msg_send![front, localizedName];
                if !loc_name.is_null() {
                    name_out = cf_string_to_rust(loc_name as CFStringRef)
                        .filter(|s| !s.trim().is_empty());
                }
                let bundle_id: *mut AnyObject = objc2::msg_send![front, bundleIdentifier];
                if !bundle_id.is_null() {
                    bundle_out = cf_string_to_rust(bundle_id as CFStringRef)
                        .filter(|s| !s.trim().is_empty());
                }
            }
        }
        if !pool.is_null() {
            let _: () = objc2::msg_send![pool, drain];
        }
        (name_out, bundle_out)
    }
}

fn frontmost_external_app_pid() -> Option<i32> {
    let own = std::process::id() as i32;
    frontmost_app_pid().filter(|&pid| pid != own)
}

fn is_own_process_frontmost() -> bool {
    frontmost_app_pid() == Some(std::process::id() as i32)
}

fn send_cmd_key(keycode: u16) {
    unsafe {
        // Private event source prevents residual physical Shift/Option/Control
        // state from turning synthetic Cmd+C into Cmd+Shift+C (DevTools).
        // Do NOT post synthetic `kVK_Command` (0x37) keyUp with flags=0 here,
        // because releasing 0x37 in the session stream cancels any physical
        // Command key the user is already holding down to press Cmd+C.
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
            CGEventPost(K_CG_SESSION_EVENT_TAP, down);
            CFRelease(down);
        }
        thread::sleep(Duration::from_millis(6));
        if !up.is_null() {
            CGEventSetFlags(up, K_CG_EVENT_FLAG_MASK_COMMAND);
            CGEventSetIntegerValueField(
                up,
                K_CG_EVENT_SOURCE_USER_DATA,
                PICKBAR_SYNTHETIC_EVENT_TAG,
            );
            CGEventPost(K_CG_SESSION_EVENT_TAP, up);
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
                if matches!(
                    uti.as_str(),
                    "org.nspasteboard.TransientType" | "org.nspasteboard.AutoGeneratedType"
                ) {
                    continue;
                }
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

    for (idx, reps) in snap.items.into_iter().enumerate() {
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
        // Mark restored pasteboard payload as transient/auto-generated (`nspasteboard.org`)
        // so third-party clipboard HUDs/managers do not pop up the restored old item as a
        // new copy while standard Cmd+V pasting still works identically.
        if wrote_any && idx == 0 {
            let empty_data: *mut AnyObject = objc2::msg_send![objc2::class!(NSData), data];
            if !empty_data.is_null() {
                for marker in [
                    &b"org.nspasteboard.TransientType\0"[..],
                    &b"org.nspasteboard.AutoGeneratedType\0"[..],
                ] {
                    let cf_m = make_cf_string(marker);
                    if !cf_m.is_null() {
                        let _: bool = objc2::msg_send![
                            new_item,
                            setData: empty_data,
                            forType: cf_m as *mut AnyObject
                        ];
                        CFRelease(cf_m);
                    }
                }
            }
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

#[derive(Clone, Debug, Default)]
struct PreCandidatePasteboard {
    change_count: isize,
    plain_text: Option<String>,
}

fn read_current_pasteboard_change_count() -> isize {
    unsafe {
        let pool: *mut AnyObject = objc2::msg_send![objc2::class!(NSAutoreleasePool), new];
        let pb: *mut AnyObject = objc2::msg_send![objc2::class!(NSPasteboard), generalPasteboard];
        let count: isize = if !pb.is_null() {
            objc2::msg_send![pb, changeCount]
        } else {
            -1
        };
        if !pool.is_null() {
            let _: () = objc2::msg_send![pool, drain];
        }
        count
    }
}

/// Lightweight snapshot of `changeCount` and small (`<= 32K` UTF-16 code units) plain
/// text right at `mouseUp` (`t = 0ms`), before any third-party selection tool starts
/// probing `NSPasteboard`.
fn read_pre_candidate_pasteboard() -> PreCandidatePasteboard {
    unsafe {
        let pool: *mut AnyObject = objc2::msg_send![objc2::class!(NSAutoreleasePool), new];
        let pb: *mut AnyObject = objc2::msg_send![objc2::class!(NSPasteboard), generalPasteboard];
        let mut info = PreCandidatePasteboard {
            change_count: -1,
            plain_text: None,
        };
        if !pb.is_null() {
            info.change_count = objc2::msg_send![pb, changeCount];
            let cf_utf8 = make_cf_string(b"public.utf8-plain-text\0");
            if !cf_utf8.is_null() {
                let ns_str: *mut AnyObject =
                    objc2::msg_send![pb, stringForType: cf_utf8 as *mut AnyObject];
                if !ns_str.is_null()
                    && CFGetTypeID(ns_str as CFTypeRef) == CFStringGetTypeID()
                    && CFStringGetLength(ns_str as CFStringRef) <= 32_768
                {
                    info.plain_text = cf_string_to_rust(ns_str as CFStringRef);
                }
                CFRelease(cf_utf8);
            }
        }
        if !pool.is_null() {
            let _: () = objc2::msg_send![pool, drain];
        }
        info
    }
}

/// Detect short opaque hexadecimal / UUID / sentinel tokens (such as `4AA1C82C5F9A`
/// written by concurrent selection helpers right before `Cmd+C`, or internal object IDs).
fn looks_like_opaque_hex_or_uuid_token(s: &str) -> bool {
    let t = s.trim();
    if t.is_empty() {
        return false;
    }
    let upper = t.to_ascii_uppercase();
    if upper.starts_with("__PICKBAR")
        || upper.starts_with("EZTEST_")
        || upper.starts_with("__POPCLIP")
        || upper.starts_with("__SENTINEL")
    {
        return true;
    }
    // Standard 8-4-4-4-12 UUID
    if t.len() == 36 {
        let bytes = t.as_bytes();
        let hyphens_ok =
            bytes[8] == b'-' && bytes[13] == b'-' && bytes[18] == b'-' && bytes[23] == b'-';
        if hyphens_ok
            && bytes
                .iter()
                .enumerate()
                .all(|(i, b)| matches!(i, 8 | 13 | 18 | 23) || b.is_ascii_hexdigit())
        {
            return true;
        }
    }
    // Contiguous uniform-case mixed hex token of length 8..=64 (e.g. `4AA1C82C5F9A`).
    // Requires at least one digit `0-9` AND at least one hex letter `A-F` in uniform case
    // so pure numbers (`123456789012`), English words (`DEADBEEF`, `FEEDBACK`), and
    // mixed-case identifiers (`CafeBabe1234`) are never flagged.
    if (8..=64).contains(&t.len()) && t.bytes().all(|b| b.is_ascii_hexdigit()) {
        let has_digit = t.bytes().any(|b| b.is_ascii_digit());
        let has_upper_hex = t.bytes().any(|b| (b'A'..=b'F').contains(&b));
        let has_lower_hex = t.bytes().any(|b| (b'a'..=b'f').contains(&b));
        if has_digit && (has_upper_hex ^ has_lower_hex) {
            return true;
        }
    }
    false
}

fn choose_best_pasteboard_text(
    plain_text: Option<String>,
    rtf_text: Option<String>,
) -> Option<String> {
    let plain_clean = plain_text.filter(|s| !s.trim().is_empty());
    let rtf_clean = rtf_text.filter(|s| !s.trim().is_empty());
    match (plain_clean, rtf_clean) {
        (Some(plain), Some(rtf)) => {
            if looks_like_opaque_hex_or_uuid_token(&plain)
                && !looks_like_opaque_hex_or_uuid_token(&rtf)
                && collapse_non_ws(&plain) != collapse_non_ws(&rtf)
            {
                Some(rtf)
            } else {
                Some(plain)
            }
        }
        (Some(plain), None) => Some(plain),
        (None, Some(rtf)) => Some(rtf),
        (None, None) => None,
    }
}

unsafe fn read_pasteboard_plain_string(pb: *mut AnyObject) -> Option<String> {
    for uti_bytes in [
        &b"public.utf8-plain-text\0"[..],
        &b"NSStringPboardType\0"[..],
        &b"public.utf16-plain-text\0"[..],
    ] {
        let cf_uti = make_cf_string(uti_bytes);
        if cf_uti.is_null() {
            continue;
        }
        let ns_str: *mut AnyObject =
            objc2::msg_send![pb, stringForType: cf_uti as *mut AnyObject];
        CFRelease(cf_uti);
        if !ns_str.is_null() {
            if let Some(s) = cf_string_to_rust(ns_str as CFStringRef).filter(|v| !v.trim().is_empty())
            {
                return Some(s);
            }
        }
    }
    None
}

unsafe fn read_pasteboard_rtf_string(pb: *mut AnyObject) -> Option<String> {
    let cf_rtf = make_cf_string(b"public.rtf\0");
    if cf_rtf.is_null() {
        return None;
    }
    let data_obj: *mut AnyObject = objc2::msg_send![pb, dataForType: cf_rtf as *mut AnyObject];
    CFRelease(cf_rtf);
    if data_obj.is_null() {
        return None;
    }
    let len: usize = objc2::msg_send![data_obj, length];
    if len == 0 || len > 4 * 1024 * 1024 {
        return None;
    }
    let alloc_obj: *mut AnyObject = objc2::msg_send![objc2::class!(NSAttributedString), alloc];
    if alloc_obj.is_null() {
        return None;
    }
    let doc_attrs: *mut *mut AnyObject = ptr::null_mut();
    let attr_str: *mut AnyObject =
        objc2::msg_send![alloc_obj, initWithRTF: data_obj, documentAttributes: doc_attrs];
    if attr_str.is_null() {
        return None;
    }
    let ns_str: *mut AnyObject = objc2::msg_send![attr_str, string];
    let out = if !ns_str.is_null() {
        cf_string_to_rust(ns_str as CFStringRef)
    } else {
        None
    };
    let _: () = objc2::msg_send![attr_str, release];
    out
}

unsafe fn read_pasteboard_utf8(pb: *mut AnyObject) -> Option<String> {
    let plain = read_pasteboard_plain_string(pb);
    let need_rtf_check = match plain {
        None => true,
        Some(ref s) => looks_like_opaque_hex_or_uuid_token(s),
    };
    let rtf = if need_rtf_check {
        read_pasteboard_rtf_string(pb)
    } else {
        None
    };
    choose_best_pasteboard_text(plain, rtf)
}

unsafe fn write_utf8_to_pasteboard_obj(pb: *mut AnyObject, text: &str) {
    let _: isize = objc2::msg_send![pb, clearContents];
    let cf_utf8 = make_cf_string(b"public.utf8-plain-text\0");
    let cf_val = make_cf_string_from_str(text);
    if !cf_utf8.is_null() && !cf_val.is_null() {
        let _: bool = objc2::msg_send![
            pb,
            setString: cf_val as *mut AnyObject,
            forType: cf_utf8 as *mut AnyObject
        ];
    }
    if !cf_val.is_null() {
        CFRelease(cf_val);
    }
    if !cf_utf8.is_null() {
        CFRelease(cf_utf8);
    }
}

/// Synchronize `NSPasteboard` when the user pressed `Ctrl+C` or `Cmd+C` in the narrow
/// window between `mouseUp` and `SelectionCandidate` completion.
fn sync_pasteboard_if_manual_copy_occurred_since_up(
    clean_text: &str,
    app_name: &str,
    pb_before_candidate: isize,
    cmd_c_gen_at_up: u64,
    ctrl_c_gen_at_up: u64,
) {
    let cmd_c_pressed = USER_CMD_C_GEN.load(Ordering::SeqCst) != cmd_c_gen_at_up;
    let ctrl_c_pressed = USER_CTRL_C_GEN.load(Ordering::SeqCst) != ctrl_c_gen_at_up;
    if !cmd_c_pressed && !ctrl_c_pressed {
        return;
    }
    let is_ctrl_only = !cmd_c_pressed && ctrl_c_pressed;
    if is_ctrl_only && is_terminal_app_name(app_name) {
        return;
    }

    unsafe {
        let pool: *mut AnyObject = objc2::msg_send![objc2::class!(NSAutoreleasePool), new];
        let pb: *mut AnyObject = objc2::msg_send![objc2::class!(NSPasteboard), generalPasteboard];
        if !pb.is_null() {
            let now_count: isize = objc2::msg_send![pb, changeCount];
            let count_changed = pb_before_candidate >= 0 && now_count != pb_before_candidate;
            let clip_text = read_pasteboard_utf8(pb);
            let already_exact = clip_text
                .as_deref()
                .map(|c| c.trim() == clean_text.trim())
                .unwrap_or(false);
            if !already_exact {
                let need_write = AX_HISTORY
                    .lock()
                    .map(|mut hist| {
                        let heal = should_heal_manual_copy(
                            clean_text,
                            clip_text.as_deref(),
                            count_changed,
                            is_ctrl_only,
                            app_name,
                            &hist,
                        );
                        if heal && count_changed {
                            if let Some(ref stale) = clip_text {
                                if collapse_non_ws(stale) != collapse_non_ws(clean_text) {
                                    hist.poison(stale);
                                }
                            }
                        }
                        heal
                    })
                    .unwrap_or(false);
                if need_write {
                    write_utf8_to_pasteboard_obj(pb, clean_text);
                }
            }
        }
        if !pool.is_null() {
            let _: () = objc2::msg_send![pool, drain];
        }
    }
}

/// Zero-sentinel, multi-UTI preserving `Cmd+C` probe backed by `NSPasteboard.changeCount`.
///
/// - Tracks `cmd_c_gen_at_up` (`⌘C`) separately from `ctrl_c_gen_at_up` (`⌃C`):
///   if the user pressed `⌃C` right after `mouseUp`, macOS did not copy natively, so
///   PickBar still executes `send_cmd_key(8)` AND skips `restore_macos_pasteboard` so
///   the exact copied selection stays on the user's clipboard!
/// - Does NOT abort when `Control` is held down, so holding `Ctrl` to press `Ctrl+C`
///   never blocks selection capture.
fn is_graphics_or_image_editor_app(app_name: &str) -> bool {
    let lower = app_name.trim().to_lowercase();
    if lower.is_empty() {
        return false;
    }
    [
        "preview",
        "预览",
        "photoshop",
        "illustrator",
        "figma",
        "sketch",
        "affinity",
        "pixelmator",
        "acorn",
        "keynote",
        "freeform",
        "无边记",
    ]
    .iter()
    .any(|kw| lower == *kw || lower.contains(kw))
}

/// Identify `nspasteboard.org` / clipboard-utility transient & auto-generated markers.
/// Foreground document apps (WPS Office, Word, Chrome, Preview, terminals) NEVER attach
/// these markers on a native Copy, whereas third-party selection/clipboard tools (PopClip,
/// Bob, Easydict, PickBar, Maccy) attach them to probe sentinels and restored snapshots.
fn utis_have_transient_or_autogen_marker(utis: &[String]) -> bool {
    utis.iter().any(|raw| {
        matches!(
            raw.trim().to_ascii_lowercase().as_str(),
            "org.nspasteboard.transienttype"
                | "org.nspasteboard.autogeneratedtype"
                | "org.nspasteboard.restoredtype"
                | "de.petermaurer.transientpasteboardtype"
                | "com.typeit4me.clipping"
                | "pasteboard generator type"
        )
    })
}

/// Check whether `utis` contain rich document/editor representations (RTF, HTML, Office/WPS
/// XML, PDF, attributed strings) that plain `clipboard.writeText(sentinel)` probes never write.
fn utis_have_rich_document_payload(utis: &[String]) -> bool {
    if utis_have_transient_or_autogen_marker(utis) {
        return false;
    }
    utis.iter().any(|raw| {
        let u = raw.trim().to_ascii_lowercase();
        u.contains("rtf")
            || u.contains("html")
            || u.contains("kingsoft")
            || u.contains("wps")
            || u.contains("openxmlformats")
            || u.contains("microsoft")
            || u.contains("iwork")
            || u.contains("pdf")
            || u.contains("attributed-string")
            || u.contains("webarchive")
            || u.contains("chromium.web-custom-data")
    })
}

fn is_likely_probe_sentinel(text: &str, utis: &[String]) -> bool {
    !utis_have_rich_document_payload(utis) && looks_like_opaque_hex_or_uuid_token(text)
}

/// Detect whether a non-text pasteboard write that landed during PickBar's `Cmd+C`
/// poll window came from an external screenshot capture utility (such as CleanShot X
/// asynchronously finishing PNG/TIFF encoding right after `mouseUp`).
fn utis_look_like_external_screenshot(utis: &[String], focused_app_name: &str) -> bool {
    if utis.is_empty() {
        return false;
    }
    let mut has_raster_image = false;
    let mut has_non_raster_payload = false;
    for raw in utis {
        let u = raw.trim().to_lowercase();
        if u.is_empty()
            || u == "org.nspasteboard.transienttype"
            || u == "org.nspasteboard.autogeneratedtype"
        {
            continue;
        }
        if [
            "cleanshot",
            "screencapture",
            "shottr",
            "snipaste",
            "xnip",
            "pixpin",
            "ishot",
        ]
        .iter()
        .any(|kw| u.contains(kw))
        {
            return true;
        }
        if matches!(
            u.as_str(),
            "public.png"
                | "public.tiff"
                | "public.jpeg"
                | "public.heic"
                | "apple png pasteboard type"
                | "next tiff v4.0 pasteboard type"
                | "public.image"
        ) {
            has_raster_image = true;
        } else if u.contains("text")
            || u.contains("string")
            || u.contains("rtf")
            || u.contains("html")
            || u.contains("file-url")
            || u.contains("url")
            || u.contains("pdf")
            || u.contains("iwork")
            || u.contains("adobe")
            || u.contains("figma")
            || u.contains("sketch")
            || u.contains("openxmlformats")
            || u.contains("kingsoft")
            || u.contains("wps")
            || u.contains("microsoft")
        {
            has_non_raster_payload = true;
        }
    }
    has_raster_image
        && !has_non_raster_payload
        && !is_graphics_or_image_editor_app(focused_app_name)
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum PreProbePasteboardDecision {
    Unchanged,
    AbortExternalScreenshot,
    AcceptTerminalAutoCopy(String),
    SettleConcurrentProbe,
}

/// Pure decision helper (unit-tested below): when `NSPasteboard.changeCount` already
/// changed between `mouseUp` (`baseline`) and `read_via_clipboard` entry (`pre_probe_count`),
/// decide whether to abort for an external screenshot, accept a genuine terminal copy-on-select,
/// or wait for a concurrent third-party selection tool's probe/restore cycle to settle.
///
/// Never blindly returns `current_text` in non-terminal apps (like WPS Office), because
/// concurrent selection tools write transient hex sentinels (e.g. `4AA1C82C5F9A`) or restore
/// the pre-selection clipboard during PickBar's `45ms` pre-sleep.
fn classify_pre_probe_pasteboard_change(
    baseline: Option<isize>,
    pre_probe_count: isize,
    current_text: Option<&str>,
    current_utis: &[String],
    focused_app_name: &str,
) -> PreProbePasteboardDecision {
    let Some(base) = baseline.filter(|&c| c >= 0) else {
        return PreProbePasteboardDecision::Unchanged;
    };
    if pre_probe_count == base {
        return PreProbePasteboardDecision::Unchanged;
    }
    let non_empty_text = current_text.map(str::trim).filter(|s| !s.is_empty());
    if non_empty_text.is_none() && utis_look_like_external_screenshot(current_utis, focused_app_name)
    {
        return PreProbePasteboardDecision::AbortExternalScreenshot;
    }
    if is_terminal_app_name(focused_app_name)
        && pre_probe_count == base + 1
        && !utis_have_transient_or_autogen_marker(current_utis)
    {
        if let Some(txt) = non_empty_text {
            if !is_likely_probe_sentinel(txt, current_utis) {
                return PreProbePasteboardDecision::AcceptTerminalAutoCopy(txt.to_string());
            }
        }
    }
    PreProbePasteboardDecision::SettleConcurrentProbe
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum PollCandidateVerdict {
    AbortExternalScreenshot,
    IgnoreTransientOrEmpty,
    AcceptImmediately(String),
    HoldForStability {
        text: String,
        required_stable_ticks: u8,
    },
}

/// Pure decision helper (unit-tested below): classify a pasteboard write observed while
/// polling after PickBar's synthetic `Cmd+C`.
fn evaluate_polled_pasteboard_candidate(
    captured_text: Option<&str>,
    utis: &[String],
    focused_app_name: &str,
    pre_candidate_plain: Option<&str>,
    hops_since_cmd_c: usize,
) -> PollCandidateVerdict {
    let trimmed = captured_text.map(str::trim).filter(|s| !s.is_empty());
    let Some(txt) = trimmed else {
        if utis_look_like_external_screenshot(utis, focused_app_name) {
            return PollCandidateVerdict::AbortExternalScreenshot;
        }
        return PollCandidateVerdict::IgnoreTransientOrEmpty;
    };

    // Transient/AutoGenerated writes come from concurrent selection/clipboard tools
    // (sentinels or snapshot restores), never from the foreground app's native Copy.
    if utis_have_transient_or_autogen_marker(utis) {
        return PollCandidateVerdict::IgnoreTransientOrEmpty;
    }

    // If multiple pasteboard hops occurred during our poll and a plain-text-only write
    // landed back on the exact pre-mouseUp clipboard string (including an old hex token),
    // it is an unmarked restore from a concurrent selection helper rather than the newly
    // selected text.
    if hops_since_cmd_c >= 2
        && !utis_have_rich_document_payload(utis)
        && pre_candidate_plain
            .map(|old| collapse_non_ws(old) == collapse_non_ws(txt))
            .unwrap_or(false)
    {
        return PollCandidateVerdict::IgnoreTransientOrEmpty;
    }

    // Unmarked hex/UUID sentinel written via `clipboard.writeText(...)` by a concurrent
    // selection helper: hold for 5 ticks (`60ms`) so the foreground app's real Copy write
    // (or the helper's restore) supersedes it, while still allowing a genuine single-hop
    // plain-text copy of a hex string if nothing else touches the pasteboard.
    if is_likely_probe_sentinel(txt, utis) {
        return PollCandidateVerdict::HoldForStability {
            text: txt.to_string(),
            required_stable_ticks: 5,
        };
    }

    if utis_have_rich_document_payload(utis) {
        return PollCandidateVerdict::AcceptImmediately(txt.to_string());
    }

    PollCandidateVerdict::HoldForStability {
        text: txt.to_string(),
        required_stable_ticks: 1,
    }
}

/// Pure decision helper (unit-tested below): after `send_cmd_key(8)` saw `changeCount`
/// advance to `probe_count`, is it safe to restore the pre-probe pasteboard snapshot?
fn should_restore_clipboard_after_probe(
    any_manual_copy: bool,
    probe_count: isize,
    latest_count: isize,
    captured_utf8: Option<&str>,
    current_utis: &[String],
    focused_app_name: &str,
) -> bool {
    if any_manual_copy || latest_count != probe_count {
        return false;
    }
    let has_text = captured_utf8
        .map(|s| !s.trim().is_empty())
        .unwrap_or(false);
    if !has_text && utis_look_like_external_screenshot(current_utis, focused_app_name) {
        return false;
    }
    true
}

unsafe fn read_pasteboard_first_item_utis(pb: *mut AnyObject) -> Vec<String> {
    let mut out = Vec::new();
    let items_arr: *mut AnyObject = objc2::msg_send![pb, pasteboardItems];
    if items_arr.is_null() {
        return out;
    }
    let count: usize = objc2::msg_send![items_arr, count];
    if count == 0 {
        return out;
    }
    let item: *mut AnyObject = objc2::msg_send![items_arr, objectAtIndex: 0usize];
    if item.is_null() {
        return out;
    }
    let types_arr: *mut AnyObject = objc2::msg_send![item, types];
    if types_arr.is_null() {
        return out;
    }
    let tcount: usize = objc2::msg_send![types_arr, count];
    for j in 0..tcount {
        let ty_obj: *mut AnyObject = objc2::msg_send![types_arr, objectAtIndex: j];
        if !ty_obj.is_null() {
            if let Some(uti) = cf_string_to_rust(ty_obj as CFStringRef) {
                out.push(uti);
            }
        }
    }
    out
}

fn is_candidate_superseded(gen_id: Option<u64>) -> bool {
    gen_id
        .map(|gid| EVENT_GEN.load(Ordering::SeqCst) != gid)
        .unwrap_or(false)
}

fn read_via_clipboard(
    pre_pasteboard: Option<&PreCandidatePasteboard>,
    gen_id: Option<u64>,
    focused_app_name: &str,
    cmd_c_gen_at_up: u64,
    ctrl_c_gen_at_up: u64,
) -> Option<String> {
    for _ in 0..5 {
        if !is_shift_or_alt_down() {
            break;
        }
        thread::sleep(Duration::from_millis(12));
    }

    for _ in 0..6 {
        if !is_own_process_frontmost() {
            break;
        }
        thread::sleep(Duration::from_millis(14));
    }

    if is_candidate_superseded(gen_id) {
        return None;
    }

    let baseline_count = pre_pasteboard.map(|p| p.change_count);
    let pre_plain_opt = pre_pasteboard
        .and_then(|p| p.plain_text.as_deref())
        .filter(|s| !s.trim().is_empty());

    unsafe {
        let pool: *mut AnyObject = objc2::msg_send![objc2::class!(NSAutoreleasePool), new];
        let result = (|| -> Option<String> {
            let pb: *mut AnyObject =
                objc2::msg_send![objc2::class!(NSPasteboard), generalPasteboard];
            if pb.is_null() {
                return None;
            }

            let user_pressed_cmd_c = USER_CMD_C_GEN.load(Ordering::SeqCst) != cmd_c_gen_at_up;
            if user_pressed_cmd_c {
                // Wait briefly in case the user's physical Cmd+C is still settling on NSPasteboard.
                let c0: isize = objc2::msg_send![pb, changeCount];
                for _ in 0..6 {
                    thread::sleep(Duration::from_millis(12));
                    let c1: isize = objc2::msg_send![pb, changeCount];
                    if c1 != c0 {
                        break;
                    }
                }
                if let Some(txt) = read_pasteboard_utf8(pb).filter(|s| !s.trim().is_empty()) {
                    return Some(txt);
                }
            }

            let pre_probe_count: isize = objc2::msg_send![pb, changeCount];
            let pre_utis = if baseline_count.filter(|&c| c >= 0) != Some(pre_probe_count) {
                read_pasteboard_first_item_utis(pb)
            } else {
                Vec::new()
            };
            let pre_text = if baseline_count.filter(|&c| c >= 0) != Some(pre_probe_count) {
                read_pasteboard_utf8(pb)
            } else {
                None
            };

            match classify_pre_probe_pasteboard_change(
                baseline_count,
                pre_probe_count,
                pre_text.as_deref(),
                &pre_utis,
                focused_app_name,
            ) {
                PreProbePasteboardDecision::Unchanged => {}
                PreProbePasteboardDecision::AbortExternalScreenshot => {
                    debug_log("external screenshot updated clipboard after mouseUp -> skip Cmd+C");
                    return None;
                }
                PreProbePasteboardDecision::AcceptTerminalAutoCopy(txt) => {
                    debug_log("terminal copy-on-select detected -> accept without synthetic Cmd+C");
                    return Some(txt);
                }
                PreProbePasteboardDecision::SettleConcurrentProbe => {
                    debug_log("concurrent pasteboard activity after mouseUp -> waiting to settle");
                    let mut observed_rich_copy: Option<String> = None;
                    if !utis_have_transient_or_autogen_marker(&pre_utis)
                        && utis_have_rich_document_payload(&pre_utis)
                    {
                        if let Some(ref t) = pre_text {
                            if !t.trim().is_empty()
                                && !looks_like_opaque_hex_or_uuid_token(t)
                                && pre_plain_opt
                                    .map(|old| collapse_non_ws(old) != collapse_non_ws(t))
                                    .unwrap_or(true)
                            {
                                observed_rich_copy = Some(t.clone());
                            }
                        }
                    }

                    let mut last_c = pre_probe_count;
                    let mut stable_ticks = 0u8;
                    for _ in 0..12 {
                        thread::sleep(Duration::from_millis(14));
                        if is_candidate_superseded(gen_id) {
                            return None;
                        }
                        let c_now: isize = objc2::msg_send![pb, changeCount];
                        if c_now != last_c {
                            last_c = c_now;
                            stable_ticks = 0;
                            let tick_utis = read_pasteboard_first_item_utis(pb);
                            let tick_text = read_pasteboard_utf8(pb);
                            let has_txt = tick_text
                                .as_deref()
                                .map(|s| !s.trim().is_empty())
                                .unwrap_or(false);
                            if !has_txt
                                && utis_look_like_external_screenshot(&tick_utis, focused_app_name)
                            {
                                return None;
                            }
                            if !utis_have_transient_or_autogen_marker(&tick_utis)
                                && utis_have_rich_document_payload(&tick_utis)
                            {
                                if let Some(t) = tick_text.filter(|s| !s.trim().is_empty()) {
                                    if !looks_like_opaque_hex_or_uuid_token(&t)
                                        && pre_plain_opt
                                            .map(|old| collapse_non_ws(old) != collapse_non_ws(&t))
                                            .unwrap_or(true)
                                    {
                                        observed_rich_copy = Some(t);
                                    }
                                }
                            }
                        } else {
                            stable_ticks += 1;
                            if stable_ticks >= 3 {
                                break;
                            }
                        }
                    }

                    let settled_utis = read_pasteboard_first_item_utis(pb);
                    let settled_text = read_pasteboard_utf8(pb);
                    let settled_has_txt = settled_text
                        .as_deref()
                        .map(|s| !s.trim().is_empty())
                        .unwrap_or(false);
                    if !settled_has_txt
                        && utis_look_like_external_screenshot(&settled_utis, focused_app_name)
                    {
                        return None;
                    }
                    if let Some(rich_txt) = observed_rich_copy {
                        let restored_away = utis_have_transient_or_autogen_marker(&settled_utis)
                            || settled_text
                                .as_deref()
                                .map(|s| collapse_non_ws(s) != collapse_non_ws(&rich_txt))
                                .unwrap_or(true);
                        if restored_away {
                            debug_log("reused verified rich document copy from settled concurrent probe");
                            return Some(rich_txt);
                        }
                    }
                }
            }

            let snap = snapshot_macos_pasteboard(pb);
            if snap.aborted_huge {
                return None;
            }

            let mut captured_selection: Option<(String, isize)> = None;
            for attempt in 0..2 {
                if is_candidate_superseded(gen_id) {
                    return None;
                }
                let initial_count: isize = objc2::msg_send![pb, changeCount];
                send_cmd_key(8); // 'C'

                let mut last_seen_count = initial_count;
                let mut hops_since_cmd_c = 0usize;
                let mut saw_concurrent_interference = false;
                let mut held_candidate: Option<(String, isize, u8, u8)> = None;

                for _ in 0..24 {
                    thread::sleep(Duration::from_millis(12));
                    let now_count: isize = objc2::msg_send![pb, changeCount];
                    if now_count != last_seen_count {
                        last_seen_count = now_count;
                        hops_since_cmd_c += 1;
                        if held_candidate.is_some() {
                            saw_concurrent_interference = true;
                            held_candidate = None;
                        }
                        let cand_utis = read_pasteboard_first_item_utis(pb);
                        let cand_text = read_pasteboard_utf8(pb);
                        match evaluate_polled_pasteboard_candidate(
                            cand_text.as_deref(),
                            &cand_utis,
                            focused_app_name,
                            pre_plain_opt,
                            hops_since_cmd_c,
                        ) {
                            PollCandidateVerdict::AbortExternalScreenshot => {
                                return None;
                            }
                            PollCandidateVerdict::IgnoreTransientOrEmpty => {
                                saw_concurrent_interference = true;
                            }
                            PollCandidateVerdict::AcceptImmediately(txt) => {
                                captured_selection = Some((txt, now_count));
                                break;
                            }
                            PollCandidateVerdict::HoldForStability {
                                text,
                                required_stable_ticks,
                            } => {
                                if required_stable_ticks > 1 {
                                    saw_concurrent_interference = true;
                                }
                                held_candidate = Some((text, now_count, 0, required_stable_ticks));
                            }
                        }
                    } else if let Some((ref txt, cand_count, ref mut stable, req)) = held_candidate
                    {
                        *stable += 1;
                        if *stable >= req {
                            // Only accept a multi-tick held sentinel if zero other hops occurred
                            // (meaning the user genuinely selected a hex token in a plain-text view).
                            let reject_stale_sentinel = req > 1 && hops_since_cmd_c > 1;
                            if !reject_stale_sentinel {
                                captured_selection = Some((txt.clone(), cand_count));
                            }
                            break;
                        }
                    }
                }

                if captured_selection.is_some() || attempt == 1 || !saw_concurrent_interference {
                    break;
                }
                debug_log("concurrent pasteboard interference during Cmd+C -> retrying once");
                thread::sleep(Duration::from_millis(24));
            }

            let Some((captured, probe_count)) = captured_selection else {
                return None;
            };

            // Never restore the old clipboard snapshot if the user pressed Cmd+C OR Ctrl+C
            // since `mouseUp`, if another pasteboard write landed concurrently, or if an
            // external screenshot capture (e.g. CleanShot X PNG/TIFF) landed during the poll.
            let latest_count: isize = objc2::msg_send![pb, changeCount];
            let current_utis = if captured.trim().is_empty() {
                read_pasteboard_first_item_utis(pb)
            } else {
                Vec::new()
            };
            let any_manual_copy = USER_CMD_C_GEN.load(Ordering::SeqCst) != cmd_c_gen_at_up
                || USER_CTRL_C_GEN.load(Ordering::SeqCst) != ctrl_c_gen_at_up
                || is_copy_chord_physically_down();
            if should_restore_clipboard_after_probe(
                any_manual_copy,
                probe_count,
                latest_count,
                Some(captured.as_str()),
                &current_utis,
                focused_app_name,
            ) {
                restore_macos_pasteboard(pb, snap);
            }
            Some(captured).filter(|s| !s.trim().is_empty())
        })();

        if !pool.is_null() {
            let _: () = objc2::msg_send![pool, drain];
        }
        result
    }
}

fn collapse_non_ws(s: &str) -> String {
    s.chars().filter(|c| !c.is_whitespace()).collect()
}

fn is_terminal_app_name(app_name: &str) -> bool {
    let lower = app_name.trim().to_lowercase();
    if lower.is_empty() {
        return false;
    }
    [
        "terminal",
        "iterm",
        "warp",
        "ghostty",
        "alacritty",
        "kitty",
        "wezterm",
        "hyper",
        "tabby",
        "rio",
        "终端",
    ]
    .iter()
    .any(|t| lower == *t || lower.contains(t))
}

fn shares_selection_content(expected: &str, actual: &str) -> bool {
    let e = collapse_non_ws(expected);
    let a = collapse_non_ws(actual);
    if e.is_empty() || a.is_empty() {
        return false;
    }
    if e == a || e.contains(&a) || a.contains(&e) {
        return true;
    }
    let e_chars: Vec<char> = e.chars().collect();
    if e_chars.len() >= 4 {
        let prefix: String = e_chars[..4].iter().collect();
        let suffix: String = e_chars[e_chars.len() - 4..].iter().collect();
        if a.contains(&prefix) || a.contains(&suffix) {
            return true;
        }
    }
    false
}

/// Pure decision helper (unit-tested below): right after the user selected
/// `expected_selection` with the mouse (zero intervening clicks or other keys)
/// and pressed `Cmd+C` (or `Ctrl+C`), should PickBar write `expected_selection`
/// to `NSPasteboard`?
///
/// Handles:
/// 1. Target app's stuck hidden math `<textarea>` (`agentero` ProseMirror/KaTeX)
///    hijacking `Cmd+C` or `Ctrl+C` and writing a stale formula (`$$ \mathrm{Soft}... $$`)
///    instead of the prose paragraph the user actually selected.
/// 2. `Cmd+C` (or `Ctrl+C` in non-terminal GUI apps) producing zero pasteboard
///    change right after mouse-selecting `expected_selection`.
/// Preserves native multi-UTI copies (HTML/RTF) untouched whenever the copied
/// text legitimately corresponds to `expected_selection`.
fn should_heal_manual_copy(
    expected_selection: &str,
    clip_text: Option<&str>,
    count_changed: bool,
    is_ctrl_only: bool,
    app_name: &str,
    history: &AxHistory,
) -> bool {
    let exp = expected_selection.trim();
    if exp.is_empty() {
        return false;
    }
    if is_ctrl_only && is_terminal_app_name(app_name) {
        return false;
    }
    if !count_changed {
        return true;
    }
    let Some(actual_raw) = clip_text else {
        // Non-text UTI copied natively (e.g. image/file) -> preserve untouched.
        return false;
    };
    let actual = actual_raw.trim();
    if actual.is_empty() {
        return true;
    }
    if collapse_non_ws(actual) == collapse_non_ws(exp) {
        return false;
    }
    if history.is_poisoned(actual) {
        return true;
    }
    !shares_selection_content(exp, actual)
}

fn heal_manual_copy_if_needed(is_ctrl_only: bool) {
    if !ACTIVE_SELECTION_LIVE.load(Ordering::SeqCst) {
        return;
    }
    let Some(active) = ACTIVE_MOUSE_SELECTION
        .lock()
        .ok()
        .and_then(|g| g.clone())
        .filter(|s| s.captured_at.elapsed() <= Duration::from_secs(60))
    else {
        return;
    };
    if is_ctrl_only && is_terminal_app_name(&active.app_name) {
        return;
    }

    let baseline_count = SELECTION_DONE_PB_COUNT.load(Ordering::SeqCst);
    // Give the foreground app ~60ms to complete its native Cmd+C / Ctrl+C write first.
    thread::sleep(Duration::from_millis(60));
    if !ACTIVE_SELECTION_LIVE.load(Ordering::SeqCst) {
        return;
    }

    unsafe {
        let pool: *mut AnyObject = objc2::msg_send![objc2::class!(NSAutoreleasePool), new];
        let pb: *mut AnyObject = objc2::msg_send![objc2::class!(NSPasteboard), generalPasteboard];
        if !pb.is_null() {
            let now_count: isize = objc2::msg_send![pb, changeCount];
            let count_changed = baseline_count >= 0 && now_count != baseline_count;
            let clip_text = read_pasteboard_utf8(pb);

            let already_exact = !count_changed
                && clip_text
                    .as_deref()
                    .map(|c| c.trim() == active.text.trim())
                    .unwrap_or(false);

            if !already_exact {
                let need_heal = AX_HISTORY
                    .lock()
                    .map(|mut hist| {
                        let heal = should_heal_manual_copy(
                            &active.text,
                            clip_text.as_deref(),
                            count_changed,
                            is_ctrl_only,
                            &active.app_name,
                            &hist,
                        );
                        if heal && count_changed {
                            if let Some(ref stale) = clip_text {
                                if collapse_non_ws(stale) != collapse_non_ws(&active.text) {
                                    hist.poison(stale);
                                }
                            }
                        }
                        heal
                    })
                    .unwrap_or(false);

                if need_heal {
                    write_utf8_to_pasteboard_obj(pb, &active.text);
                }
            }
            let final_count: isize = objc2::msg_send![pb, changeCount];
            SELECTION_DONE_PB_COUNT.store(final_count, Ordering::SeqCst);
        }
        if !pool.is_null() {
            let _: () = objc2::msg_send![pool, drain];
        }
    }
}

pub fn paste_replacement(text: &str) -> Result<(), String> {
    ACTIVE_SELECTION_LIVE.store(false, Ordering::SeqCst);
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
        write_utf8_to_pasteboard_obj(pb, text);
        let ok = read_pasteboard_utf8(pb)
            .map(|v| v == text)
            .unwrap_or(true);
        if !pool.is_null() {
            let _: () = objc2::msg_send![pool, drain];
        }
        if !ok {
            return Err("写入剪贴板失败".to_string());
        }
        s
    };

    let target_pid = last_selection_source_pid().or_else(external_pid_at_last_outside_click);
    for _ in 0..24 {
        let front = frontmost_app_pid();
        let own_front = front == Some(std::process::id() as i32);
        let target_ready = match target_pid {
            Some(pid) => front == Some(pid),
            None => !own_front,
        };
        if target_ready {
            break;
        }
        thread::sleep(Duration::from_millis(15));
    }
    thread::sleep(Duration::from_millis(45));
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
            raw_text: text.to_string(),
            editable: !element_collapsed,
            role: "AXWebArea".to_string(),
            from_marker_range: true,
            leaf_verified: false,
            container_value: None,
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

    #[test]
    fn empty_clipboard_never_falls_back_to_unchanging_boundsless_formula() {
        let hist = AxHistory::default();
        let formula = "$$ \\mathrm{Soft}(a,\\theta)=\\mathrm{sign}(a)\\cdot\\max(|a|-\\theta,0) $$";
        let stuck_ax = mock_ax(formula, None, Some(rect(0.0, 0.0, 1400.0, 900.0)), false);
        let drag = Some(((120, 180), (620, 480)));

        // Unchanging, bounds-less AXSelectedText MUST be rejected when Cmd+C produced nothing.
        assert!(!should_accept_ax_fallback_after_empty_clipboard(
            formula, &stuck_ax, drag, &hist
        ));

        // A genuinely verified multi-paragraph AX selection whose bounds match the drag is accepted.
        let verified_prose = mock_ax(
            "机理方法。机器级机电系统使信号参数维度和机理建模不确定性急剧增加",
            Some(rect(110.0, 175.0, 560.0, 315.0)),
            Some(rect(0.0, 0.0, 1400.0, 900.0)),
            false,
        );
        assert!(should_accept_ax_fallback_after_empty_clipboard(
            formula,
            &verified_prose,
            drag,
            &hist
        ));
    }

    #[test]
    fn manual_copy_heals_hijacked_formula_and_preserves_native_copy() {
        let mut hist = AxHistory::default();
        let formula = "$$\n\\mathrm{Soft}(a,\\theta)=\\mathrm{sign}(a)\\cdot\\max(|a|-\\theta,0),\n$$";
        let selected = "随着监测数据增多，AI 被引入部件级 CFD，作为具备自动特征提取能力的端到端范式。";
        hist.poison(formula);

        // 1. Stuck hidden math `<textarea>` hijacked Cmd+C OR Ctrl+C and wrote `formula` instead of `selected` -> heal!
        assert!(should_heal_manual_copy(
            selected,
            Some(formula),
            true,
            false,
            "agentero",
            &hist
        ));
        assert!(should_heal_manual_copy(
            selected,
            Some(formula),
            true,
            true,
            "agentero",
            &hist
        ));

        // 2. Even before `formula` was poisoned, completely disjoint clipboard output right after drag -> heal!
        let fresh_hist = AxHistory::default();
        assert!(should_heal_manual_copy(
            selected,
            Some(formula),
            true,
            false,
            "agentero",
            &fresh_hist
        ));

        // 3. Unchanged pasteboard count on Cmd+C or Ctrl+C in non-terminal GUI app -> heal!
        assert!(should_heal_manual_copy(
            selected, None, false, false, "agentero", &hist
        ));
        assert!(should_heal_manual_copy(
            selected, None, false, true, "agentero", &hist
        ));

        // 4. Ctrl+C in Terminal/iTerm2/Warp must NEVER be touched (`SIGINT`)!
        assert!(!should_heal_manual_copy(
            selected, None, false, true, "iTerm2", &hist
        ));
        assert!(!should_heal_manual_copy(
            selected, None, false, true, "Terminal", &hist
        ));

        // 5. Legitimate native copy (exact or rich Markdown expansion sharing content) -> preserve!
        assert!(!should_heal_manual_copy(
            selected,
            Some(selected),
            true,
            false,
            "agentero",
            &hist
        ));
        assert!(!should_heal_manual_copy(
            "机理方法。4.2 节",
            Some("机理方法。[4.2 节](#4-2)"),
            true,
            false,
            "agentero",
            &hist
        ));
    }

    #[test]
    fn repairs_chromium_contenteditable_utf16_offset_shift_exactly() {
        let exact_target = "源域 CFD 是最基础、最初始的基准：训练集和测试集通常来自同一稳定信号源的不同时间段，工况和传感器配置相同，满足独立同分布（independent and identically distributed，i.i.d.）假设。";
        let shifted_raw = "：训练集和测试集通常来自同一稳定信号源的不同时间段，工况和传感器配置相同，满足独立同分布（independent and identically distributed，i.i.d.）假设。\n\u{feff}\n\u{feff}\n设源域数据集为 D\ns\n=";
        let container = format!(
            "2.1 基准定义\n{}\n\u{feff}\n\u{feff}\n设源域数据集为 D\ns\n= {{(x_i, y_i)}}。",
            exact_target
        );

        // Case A: Whole paragraph is a single `AXStaticText` leaf node.
        let repaired_single_leaf = repair_shifted_ax_text_with_leaves(
            shifted_raw,
            Some(&container),
            Some(exact_target),
            Some(exact_target),
        );
        assert_eq!(repaired_single_leaf, exact_target);

        // Case B: Bold inline leading span `源域 CFD` + trailing prose span.
        let start_span = "源域 CFD";
        let end_span = " 是最基础、最初始的基准：训练集和测试集通常来自同一稳定信号源的不同时间段，工况和传感器配置相同，满足独立同分布（independent and identically distributed，i.i.d.）假设。";
        let repaired_split_spans = repair_shifted_ax_text_with_leaves(
            shifted_raw,
            Some(&container),
            Some(start_span),
            Some(end_span),
        );
        assert_eq!(repaired_split_spans, exact_target);

        // Case C: Already-unshifted `AXStringForTextMarkerRange` selection is untouched
        // (including mid-span partial selection like `FD 是最基础...`).
        let partial = "FD 是最基础、最初始的基准：训练集";
        let untouched = repair_shifted_ax_text_with_leaves(
            partial,
            Some(&container),
            Some(start_span),
            Some(end_span),
        );
        assert_eq!(untouched, partial);
    }

    #[test]
    fn reconciles_hijacked_cmd_c_formula_against_verified_ax_selection() {
        let mut hist = AxHistory::default();
        let hijacked_clip =
            "$$\n\\mathrm{Soft}(a,\\theta)=\\mathrm{sign}(a)\\cdot\\max(|a|-\\theta,0),\n$$";
        let expected = "源域 CFD 是最基础、最初始的基准：训练集和测试集通常来自同一稳定信号源的不同时间段，工况和传感器配置相同，满足独立同分布（independent and identically distributed，i.i.d.）假设。";
        let drag = Some(((420, 210), (880, 265)));
        let ax_sel = mock_ax(
            expected,
            Some(rect(415.0, 202.0, 520.0, 68.0)),
            Some(rect(380.0, 80.0, 900.0, 760.0)),
            false,
        );

        let (chosen, editable, used_ax) = reconcile_clipboard_and_ax_selection(
            hijacked_clip,
            Some(&ax_sel),
            drag,
            Some(expected),
            true,
            &mut hist,
        )
        .expect("should recover verified AX prose over hijacked Cmd+C formula");

        assert_eq!(chosen, expected);
        assert!(editable);
        assert!(used_ax);
        assert!(hist.is_poisoned(hijacked_clip));

        // Even if AX bounds were absent on a subsequent drag, a poisoned formula
        // contradicted by drag-endpoint leaf text is rejected rather than polluting clipboard.
        let rejected = reconcile_clipboard_and_ax_selection(
            hijacked_clip,
            None,
            drag,
            Some("另一段纯文本故障诊断描述"),
            true,
            &mut hist,
        );
        assert!(rejected.is_none());
    }

    #[test]
    fn detects_screenshot_overlays_without_blocking_terminals_or_dimmers() {
        assert!(is_known_screenshot_overlay_owner("CleanShot X"));
        assert!(is_known_screenshot_overlay_owner("screencaptureui"));
        assert!(is_known_screenshot_overlay_owner("Screenshot"));
        assert!(is_known_screenshot_overlay_owner("截屏"));
        assert!(is_known_screenshot_overlay_owner("Shottr"));
        assert!(is_known_screenshot_overlay_owner("Snipaste"));
        assert!(is_known_screenshot_overlay_owner("Xnip"));

        assert!(!is_known_screenshot_overlay_owner("iTerm2"));
        assert!(!is_known_screenshot_overlay_owner("agentero"));
        assert!(!is_known_screenshot_overlay_owner("HazeOver"));
        assert!(!is_known_screenshot_overlay_owner("MonitorControl"));
        assert!(!is_known_screenshot_overlay_owner("Raycast"));
    }

    #[test]
    fn excluded_app_matching_covers_overlay_owners_and_bundle_ids() {
        let excluded = vec!["CleanShot X.app".to_string(), "iterm".to_string()];
        assert!(is_any_app_identifier_excluded(
            &["Google Chrome", "com.google.Chrome", "CleanShot X"],
            &excluded
        ));
        assert!(is_any_app_identifier_excluded(
            &["iTerm2", "com.googlecode.iterm2"],
            &excluded
        ));
        assert!(!is_any_app_identifier_excluded(
            &["agentero", "com.agentero.app"],
            &excluded
        ));
    }

    #[test]
    fn never_overwrites_async_cleanshot_image_with_stale_pasteboard_snapshot() {
        // 1. CleanShot X asynchronously writes PNG/TIFF during PickBar's 264ms Cmd+C poll
        //    while `AXFocusedApplication` is still Chrome/Finder -> MUST NOT restore old clipboard!
        let cleanshot_utis = vec![
            "public.png".to_string(),
            "Apple PNG pasteboard type".to_string(),
            "public.tiff".to_string(),
        ];
        assert!(!should_restore_clipboard_after_probe(
            false,
            101,
            101,
            None,
            &cleanshot_utis,
            "Google Chrome"
        ));

        // 2. Explicit CleanShot custom UTI is protected even inside an image editor.
        let tagged_utis = vec![
            "com.cleanshot.image".to_string(),
            "public.png".to_string(),
        ];
        assert!(!should_restore_clipboard_after_probe(
            false,
            101,
            101,
            None,
            &tagged_utis,
            "Preview"
        ));

        // 3. Graphics editor (Preview / Keynote) accidental shape/marquee copy on Cmd+C
        //    still restores the user's prior clipboard cleanly.
        assert!(should_restore_clipboard_after_probe(
            false,
            101,
            101,
            None,
            &cleanshot_utis,
            "Preview"
        ));

        // 4. Normal text probe restores the user's prior clipboard as usual unless
        //    manual Cmd+C/Ctrl+C occurred or another process bumped changeCount again.
        assert!(should_restore_clipboard_after_probe(
            false,
            101,
            101,
            Some("选中的论文段落"),
            &[],
            "agentero"
        ));
        assert!(!should_restore_clipboard_after_probe(
            true,
            101,
            101,
            Some("选中的论文段落"),
            &[],
            "agentero"
        ));
        assert!(!should_restore_clipboard_after_probe(
            false,
            101,
            102,
            Some("选中的论文段落"),
            &[],
            "agentero"
        ));
    }

    #[test]
    fn filters_foreign_synthetic_cmd_c_from_physical_user_copy() {
        // Real hardware keyboard press (`kCGEventSourceUnixProcessID == 0`).
        assert!(is_physical_keyboard_event(0, 0));
        // Synthetic Cmd+C posted by another selection app (`PopClip`, `Bob`, `Doubao`, etc. -> `pid > 0`).
        assert!(!is_physical_keyboard_event(4821, 0));
        // PickBar's own synthetic Cmd+C / Cmd+V tag.
        assert!(!is_physical_keyboard_event(0, PICKBAR_SYNTHETIC_EVENT_TAG));
        assert!(!is_physical_keyboard_event(1234, PICKBAR_SYNTHETIC_EVENT_TAG));
    }

    #[test]
    fn detects_opaque_hex_sentinels_without_flagging_normal_words_or_numbers() {
        assert!(looks_like_opaque_hex_or_uuid_token("4AA1C82C5F9A"));
        assert!(looks_like_opaque_hex_or_uuid_token("4aa1c82c5f9a"));
        assert!(looks_like_opaque_hex_or_uuid_token(
            "550e8400-e29b-41d4-a716-446655440000"
        ));
        assert!(looks_like_opaque_hex_or_uuid_token("EZTEST_SENTINEL"));

        // Pure digits, English words made of A-F letters, mixed-case IDs, and CJK prose must NOT trigger.
        assert!(!looks_like_opaque_hex_or_uuid_token("123456789012"));
        assert!(!looks_like_opaque_hex_or_uuid_token("DEADBEEF"));
        assert!(!looks_like_opaque_hex_or_uuid_token("FEEDBACK"));
        assert!(!looks_like_opaque_hex_or_uuid_token("CafeBabe1234"));
        assert!(!looks_like_opaque_hex_or_uuid_token(
            "现有船舶设备状态监测系统通常采用图形化人机交互方式"
        ));
    }

    #[test]
    fn prefers_rtf_prose_when_plain_text_is_opaque_hex_token() {
        let prose = "现有船舶设备状态监测系统通常采用图形化人机交互方式".to_string();
        assert_eq!(
            choose_best_pasteboard_text(Some("4AA1C82C5F9A".to_string()), Some(prose.clone())),
            Some(prose.clone())
        );
        // Normal plain text is preserved directly without RTF override.
        assert_eq!(
            choose_best_pasteboard_text(Some(prose.clone()), Some("其他内容".to_string())),
            Some(prose)
        );
        // Empty plain text falls back to RTF text.
        assert_eq!(
            choose_best_pasteboard_text(None, Some("RTF 回退正文".to_string())),
            Some("RTF 回退正文".to_string())
        );
    }

    #[test]
    fn wps_concurrent_selection_tool_sentinel_never_short_circuits_cmd_c() {
        let plain_utis = vec![
            "public.utf8-plain-text".to_string(),
            "NSStringPboardType".to_string(),
        ];
        // 1. Concurrent selection app wrote sentinel `4AA1C82C5F9A` (or restored old clipboard)
        //    during PickBar's 45ms pre-sleep in WPS Office -> MUST wait & probe, NEVER return sentinel!
        assert_eq!(
            classify_pre_probe_pasteboard_change(
                Some(500),
                501,
                Some("4AA1C82C5F9A"),
                &plain_utis,
                "论文初稿.docx - WPS Office",
            ),
            PreProbePasteboardDecision::SettleConcurrentProbe
        );
        assert_eq!(
            classify_pre_probe_pasteboard_change(
                Some(500),
                502,
                Some("旧剪贴板文本"),
                &plain_utis,
                "WPS Office",
            ),
            PreProbePasteboardDecision::SettleConcurrentProbe
        );

        // 2. CleanShot X async PNG write still aborts immediately without sending Cmd+C.
        let cleanshot_utis = vec!["public.png".to_string(), "public.tiff".to_string()];
        assert_eq!(
            classify_pre_probe_pasteboard_change(
                Some(500),
                501,
                None,
                &cleanshot_utis,
                "WPS Office",
            ),
            PreProbePasteboardDecision::AbortExternalScreenshot
        );

        // 3. Genuine single-hop non-transient terminal copy-on-select in iTerm2 still fast-paths,
        //    while transient/sentinel writes in iTerm2 still settle & probe.
        assert_eq!(
            classify_pre_probe_pasteboard_change(
                Some(500),
                501,
                Some("cargo test --offline"),
                &plain_utis,
                "iTerm2",
            ),
            PreProbePasteboardDecision::AcceptTerminalAutoCopy("cargo test --offline".to_string())
        );
        let transient_utis = vec![
            "public.utf8-plain-text".to_string(),
            "org.nspasteboard.TransientType".to_string(),
        ];
        assert_eq!(
            classify_pre_probe_pasteboard_change(
                Some(500),
                501,
                Some("4AA1C82C5F9A"),
                &transient_utis,
                "iTerm2",
            ),
            PreProbePasteboardDecision::SettleConcurrentProbe
        );
    }

    #[test]
    fn cmd_c_poll_ignores_transient_and_sentinel_writes_until_wps_rich_copy_arrives() {
        let transient_sentinel_utis = vec![
            "public.utf8-plain-text".to_string(),
            "org.nspasteboard.TransientType".to_string(),
            "org.nspasteboard.AutoGeneratedType".to_string(),
        ];
        // PopClip / Bob / Easydict transient sentinel or restore is ignored immediately.
        assert_eq!(
            evaluate_polled_pasteboard_candidate(
                Some("4AA1C82C5F9A"),
                &transient_sentinel_utis,
                "WPS Office",
                Some("旧剪贴板"),
                1,
            ),
            PollCandidateVerdict::IgnoreTransientOrEmpty
        );

        // Unmarked plain-text sentinel `4AA1C82C5F9A` is held for 5 ticks (60ms) rather than
        // breaking immediately on tick 1.
        let plain_utis = vec!["public.utf8-plain-text".to_string()];
        assert_eq!(
            evaluate_polled_pasteboard_candidate(
                Some("4AA1C82C5F9A"),
                &plain_utis,
                "WPS Office",
                Some("旧剪贴板"),
                1,
            ),
            PollCandidateVerdict::HoldForStability {
                text: "4AA1C82C5F9A".to_string(),
                required_stable_ticks: 5,
            }
        );

        // WPS Writer's actual rich copy (`public.rtf` + `public.utf8-plain-text`) is accepted
        // immediately on arrival with zero extra wait.
        let wps_rich_utis = vec![
            "public.rtf".to_string(),
            "public.utf8-plain-text".to_string(),
            "com.kingsoft.wps.doc".to_string(),
        ];
        let wps_prose = "现有船舶设备状态监测系统通常采用图形化人机交互方式";
        assert_eq!(
            evaluate_polled_pasteboard_candidate(
                Some(wps_prose),
                &wps_rich_utis,
                "WPS Office",
                Some("4AA1C82C5F9A"),
                2,
            ),
            PollCandidateVerdict::AcceptImmediately(wps_prose.to_string())
        );

        // Unmarked multi-hop restore back to pre-mouseUp plain clipboard is ignored.
        assert_eq!(
            evaluate_polled_pasteboard_candidate(
                Some("4AA1C82C5F9A"),
                &plain_utis,
                "WPS Office",
                Some("4AA1C82C5F9A"),
                3,
            ),
            PollCandidateVerdict::IgnoreTransientOrEmpty
        );
    }
}
