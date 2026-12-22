use crate::selection::{normalize_selected_text, SelectionControl, SelectionPayload, SelectionSignal};
use std::ffi::{c_char, c_void, CStr};
use std::io::Write;
use std::ptr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc};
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
type CGEventTapProxy = *const c_void;
type CGEventMask = u64;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct CGPoint {
    x: f64,
    y: f64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct CGSize {
    width: f64,
    height: f64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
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
/// kVK_Escape
const K_VK_ESCAPE: i64 = 0x35;
const K_CG_EVENT_TAP_DISABLED_BY_TIMEOUT: u32 = 0xFFFF_FFFE;
const K_CG_EVENT_TAP_DISABLED_BY_USER_INPUT: u32 = 0xFFFF_FFFF;
const K_CG_EVENT_FLAG_MASK_COMMAND: u64 = 0x0010_0000;
const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;
const K_CF_NUMBER_SINT32_TYPE: i32 = 3;
const K_CG_WINDOW_LIST_OPTION_ON_SCREEN_ONLY: u32 = 1 << 0;
const K_CG_WINDOW_LIST_EXCLUDE_DESKTOP_ELEMENTS: u32 = 1 << 4;

static TAP_RUNLOOP: AtomicUsize = AtomicUsize::new(0);

#[link(name = "ApplicationServices", kind = "framework")]
extern "C" {
    fn AXIsProcessTrusted() -> bool;
    fn AXUIElementCreateSystemWide() -> AXUIElementRef;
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
    fn CGEventGetIntegerValueField(event: CGEventRef, field: u32) -> i64;
    fn CGEventCreate(source: *const c_void) -> CGEventRef;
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
    fn CFRelease(cf: CFTypeRef);
    fn CFArrayGetCount(the_array: CFArrayRef) -> isize;
    fn CFArrayGetValueAtIndex(the_array: CFArrayRef, idx: isize) -> *const c_void;
    fn CFDictionaryGetValue(the_dict: CFDictionaryRef, key: *const c_void) -> *const c_void;
    fn CFNumberGetValue(number: CFNumberRef, the_type: i32, value_ptr: *mut c_void) -> bool;
    fn CFStringCreateWithCString(
        alloc: *const c_void,
        c_str: *const c_char,
        encoding: u32,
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
    },
    OutsideClick,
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
                if CFNumberGetValue(alpha_val, K_CF_NUMBER_SINT32_TYPE, &mut alpha_i as *mut i32 as *mut c_void) {
                    if alpha_i == 0 {
                        continue;
                    }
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
                    if CFNumberGetValue(pid_val, K_CF_NUMBER_SINT32_TYPE, &mut pid as *mut i32 as *mut c_void) {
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
                debug_log("mouse candidate -> worker");
                let _ = ctx.tx.send(MacHookAction::SelectionCandidate {
                    x: loc.x.round() as i32,
                    y: loc.y.round() as i32,
                    down_x,
                    down_y,
                });
            }
        }
        K_CG_EVENT_RIGHT_MOUSE_DOWN | K_CG_EVENT_SCROLL_WHEEL => {
            if !is_point_in_own_process(loc.x, loc.y) {
                let _ = ctx.tx.send(MacHookAction::OutsideClick);
            }
        }
        // Carbon's RegisterEventHotKey does not reliably deliver modifier-less
        // hotkeys (Escape) through the global-shortcut plugin. We already have a
        // listen-only HID event tap, so detect Escape here and let the app cancel
        // the capture overlay. No-op when nothing is being captured.
        K_CG_EVENT_KEY_DOWN => {
            let keycode = unsafe { CGEventGetIntegerValueField(event, K_CG_KEYBOARD_EVENT_KEYCODE) };
            if keycode == K_VK_ESCAPE {
                let _ = ctx.tx.send(MacHookAction::Escape);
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
    let (tx, rx) = mpsc::channel::<MacHookAction>();
    debug_log(&format!(
        "start_listener trusted={} enabled={}",
        is_accessibility_trusted(),
        control.enabled.load(Ordering::SeqCst)
    ));

    // Thread 1: CGEventTap loop (cleanly stopped via stop_listener -> CFRunLoopStop)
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

            let mut tap = CGEventTapCreate(
                K_CG_HID_EVENT_TAP,
                K_CG_HEAD_INSERT_EVENT_TAP,
                K_CG_EVENT_TAP_OPTION_LISTEN_ONLY,
                mask,
                event_tap_callback,
                ctx as *mut c_void,
            );
            if tap.is_null() {
                // Listening to key-down events may require Input Monitoring permission in
                // addition to Accessibility on some macOS versions; gracefully degrade to
                // mouse-only monitoring so text selection still works.
                debug_log("CGEventTapCreate with KEY_DOWN failed -> retrying mouse-only mask");
                tap = CGEventTapCreate(
                    K_CG_HID_EVENT_TAP,
                    K_CG_HEAD_INSERT_EVENT_TAP,
                    K_CG_EVENT_TAP_OPTION_LISTEN_ONLY,
                    mouse_mask,
                    event_tap_callback,
                    ctx as *mut c_void,
                );
            }
            if tap.is_null() {
                debug_log("CGEventTapCreate FAILED (null) - check Accessibility/Input Monitoring");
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
                    MacHookAction::Escape => {
                        debug_log("escape key -> cancel capture signal");
                        on_signal(SelectionSignal::Escape);
                    }
                    MacHookAction::SelectionCandidate {
                        x,
                        y,
                        down_x,
                        down_y,
                    } => {
                        if !control.enabled.load(Ordering::SeqCst) {
                            debug_log("candidate skipped: selection disabled");
                            continue;
                        }
                        thread::sleep(Duration::from_millis(55));
                        let app_name = read_focused_app_name().unwrap_or_default();
                        if is_app_excluded(&app_name, &control.excluded_apps.lock().unwrap()) {
                            debug_log(&format!("candidate skipped: excluded app `{}`", app_name));
                            continue;
                        }
                        let selected = read_selected_text_macos(Some(((down_x, down_y), (x, y))));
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
    // Manual shortcut may follow a keyboard selection or mouse move away from
    // the selection, so skip drag-endpoint bounds filtering here.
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

struct AxSelection {
    text: String,
    editable: bool,
    /// Screen rect (AX top-left coordinates) of the selected range, when the
    /// app supports AXBoundsForRange. Used to tell a fresh selection from a
    /// stale one.
    bounds: Option<CGRect>,
    /// Text of the current `AXSelectedTextRange`, taken from the element's
    /// own `AXValue` (or `AXStringForRange`). WebKit/Chromium can update the
    /// selected range and its bounds before refreshing `AXSelectedText`, so
    /// the latter may still hold the previous selection; this field is aligned
    /// with the range that `bounds` was computed from.
    range_text: Option<String>,
}

/// Slice `text` by an AX text range. Accessibility ranges are measured in
/// UTF-16 code units (the same unit as NSString/CFString lengths).
fn slice_utf16(text: &str, location: isize, length: isize) -> Option<String> {
    if location < 0 || length <= 0 {
        return None;
    }
    let units: Vec<u16> = text.encode_utf16().collect();
    let start = location as usize;
    let end = start.checked_add(length as usize)?;
    if end > units.len() {
        return None;
    }
    String::from_utf16(&units[start..end]).ok()
}

/// Read the text that the focused element has for the given selected range.
/// Prefers the cheap `AXStringForRange` parameterized attribute and falls back
/// to slicing the element's `AXValue`.
unsafe fn read_ax_range_text(focused: AXUIElementRef, range_val: CFTypeRef, range: CFRange) -> Option<String> {
    let attr_string = make_cf_string(b"AXStringForRange\0");
    let mut str_val: CFTypeRef = ptr::null();
    let ok = AXUIElementCopyParameterizedAttributeValue(
        focused,
        attr_string,
        range_val,
        &mut str_val,
    ) == 0
        && !str_val.is_null();
    CFRelease(attr_string);
    if ok {
        let out = cf_string_to_rust(str_val);
        CFRelease(str_val);
        // Guard against elements that ignore the parameter and return the
        // whole document: only accept a string with the requested length.
        if let Some(out) = out {
            if out.encode_utf16().count() == range.length as usize {
                return Some(out);
            }
        }
    }

    let attr_value = make_cf_string(b"AXValue\0");
    let mut value_val: CFTypeRef = ptr::null();
    let ok = AXUIElementCopyAttributeValue(focused, attr_value, &mut value_val) == 0
        && !value_val.is_null();
    CFRelease(attr_value);
    if !ok {
        return None;
    }
    let full = cf_string_to_rust(value_val);
    CFRelease(value_val);
    full.and_then(|s| slice_utf16(&s, range.location, range.length))
}

fn read_via_ax() -> Option<AxSelection> {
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
        let err1 = AXUIElementCopyAttributeValue(sys, attr_focused, &mut focused);
        CFRelease(attr_focused);
        CFRelease(sys);
        if err1 != 0 || focused.is_null() {
            return None;
        }

        // Check if focused element is an editable text input
        let mut editable = false;
        let attr_role = make_cf_string(b"AXRole\0");
        let mut role_val: CFTypeRef = ptr::null();
        if AXUIElementCopyAttributeValue(focused, attr_role, &mut role_val) == 0 && !role_val.is_null() {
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

        let attr_sel = make_cf_string(b"AXSelectedText\0");
        let mut sel_val: CFTypeRef = ptr::null();
        let err2 = AXUIElementCopyAttributeValue(focused, attr_sel, &mut sel_val);
        CFRelease(attr_sel);
        if err2 != 0 || sel_val.is_null() {
            CFRelease(focused);
            return None;
        }
        let text = cf_string_to_rust(sel_val);
        CFRelease(sel_val);
        let Some(text) = text else {
            CFRelease(focused);
            return None;
        };

        // Best-effort: ask for the screen rect of the selected range. Some
        // elements don't implement AXSelectedTextRange / AXBoundsForRange;
        // then bounds stays None and the caller falls back to other checks.
        let mut bounds: Option<CGRect> = None;
        let mut range_text: Option<String> = None;
        let attr_range = make_cf_string(b"AXSelectedTextRange\0");
        let mut range_val: CFTypeRef = ptr::null();
        if AXUIElementCopyAttributeValue(focused, attr_range, &mut range_val) == 0
            && !range_val.is_null()
        {
            let mut range = CFRange::default();
            if AXValueGetValue(
                range_val,
                K_AX_VALUE_CFRANGE_TYPE,
                &mut range as *mut CFRange as *mut c_void,
            ) {
                // Read the text the element itself has for this range. It is
                // tied to the range (and therefore to the bounds below), so it
                // stays correct even when AXSelectedText lags behind.
                range_text = read_ax_range_text(focused, range_val, range);

                let attr_bounds = make_cf_string(b"AXBoundsForRange\0");
                let mut bounds_val: CFTypeRef = ptr::null();
                if AXUIElementCopyParameterizedAttributeValue(
                    focused,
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
        CFRelease(focused);

        Some(AxSelection {
            text,
            editable,
            bounds,
            range_text,
        })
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

/// Does the AX selection rect plausibly correspond to the drag that just
/// finished? `down`/`up` are the global cursor positions where the drag
/// started and ended.
///
/// Apps backed by WebKit (WKWebView) or Chromium update their accessibility
/// tree asynchronously. Right after mouse-up `AXSelectedText` can still report
/// the *previous* selection, which made PickBar translate the wrong passage.
/// A fresh AX selection must at least touch one of the drag endpoints and have
/// a vertical extent compatible with the drag span.
fn ax_selection_matches_drag(down: (i32, i32), up: (i32, i32), rect: CGRect) -> bool {
    // A drag normally starts or ends inside the text, so a tight tolerance is
    // enough. Drags whose both endpoints land in empty margins are treated as
    // suspicious; the clipboard probe still returns the right text for them.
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
    // A single-line drag spans ~0 vertically while the selection is one line
    // tall; a multi-line drag spans N lines. A much taller rectangle means AX
    // is still reporting an older, larger selection.
    let drag_span = (dy - uy).abs();
    rect.size.height <= drag_span + 56.0
}

/// Resolve the text that actually belongs to the current AX selection range.
///
/// `bounds_ok` tells whether the range's on-screen rect matches the drag that
/// just ended. When it does, the range is known to be fresh; if
/// `AXSelectedText` disagrees with the text the element reports for that same
/// range, the former is stale and the range text is returned instead.
fn ax_selection_text_for_drag(sel: &AxSelection, bounds_ok: bool) -> Option<String> {
    if !bounds_ok {
        return None;
    }
    match sel.range_text.as_deref() {
        Some(range_text) if !range_text.trim().is_empty() => {
            if range_text == sel.text {
                Some(sel.text.clone())
            } else {
                Some(range_text.to_string())
            }
        }
        // The element exposes a range but no text for it while AXSelectedText
        // is non-empty: treat this as inconsistent rather than trusting the
        // latter.
        Some(_) => None,
        None => {
            if sel.text.trim().is_empty() {
                None
            } else {
                Some(sel.text.clone())
            }
        }
    }
}

/// Text of the most recent capture, used as a fallback freshness signal for
/// apps that don't support AXBoundsForRange.
static LAST_CAPTURED_TEXT: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

fn remember_captured_text(text: &str) {
    if let Ok(mut slot) = LAST_CAPTURED_TEXT.lock() {
        *slot = Some(text.to_string());
    }
}

fn last_captured_text() -> Option<String> {
    LAST_CAPTURED_TEXT.lock().ok().and_then(|s| s.clone())
}

fn send_cmd_key(keycode: u16) {
    unsafe {
        let down = CGEventCreateKeyboardEvent(ptr::null(), keycode, true);
        let up = CGEventCreateKeyboardEvent(ptr::null(), keycode, false);
        if !down.is_null() {
            CGEventSetFlags(down, K_CG_EVENT_FLAG_MASK_COMMAND);
            CGEventPost(K_CG_HID_EVENT_TAP, down);
            CFRelease(down);
        }
        if !up.is_null() {
            CGEventSetFlags(up, K_CG_EVENT_FLAG_MASK_COMMAND);
            CGEventPost(K_CG_HID_EVENT_TAP, up);
            CFRelease(up);
        }
    }
}

fn read_selected_text_macos(
    drag_anchors: Option<((i32, i32), (i32, i32))>,
) -> Option<(String, bool)> {
    let matches_anchors = |bounds: Option<CGRect>| -> bool {
        match (drag_anchors, bounds) {
            (Some((down, up)), Some(rect)) => ax_selection_matches_drag(down, up, rect),
            _ => true,
        }
    };

    if let Some(sel) = read_via_ax() {
        let range_text = sel
            .range_text
            .as_deref()
            .filter(|s| !s.trim().is_empty());
        let has_range_text = range_text.is_some();
        if !sel.text.trim().is_empty() || has_range_text {
            // Decide whether the AX text belongs to the selection that was
            // just made. It is suspicious when the reported selection bounds
            // don't match the drag, when AXSelectedText disagrees with the
            // text of the current AXSelectedTextRange (WebKit can refresh the
            // range and bounds before AXSelectedText), or when AX repeats the
            // exact text of the previous capture without a range to back it.
            let bounds_ok = matches_anchors(sel.bounds);
            let text_matches_range = match range_text {
                Some(rt) => rt == sel.text,
                None => true,
            };
            if bounds_ok && text_matches_range {
                let repeated = last_captured_text().as_deref() == Some(sel.text.as_str());
                if !repeated || drag_anchors.is_none() || has_range_text {
                    remember_captured_text(&sel.text);
                    return Some((sel.text, sel.editable));
                }
            }
            if bounds_ok && has_range_text && !text_matches_range {
                debug_log("AXSelectedText stale -> probe live selection via clipboard");
            }

            // 1) Ask the app for its live selection via Cmd+C: the app copies
            //    whatever is selected right now, so this is ground truth.
            if let Some(live) = read_via_clipboard() {
                remember_captured_text(&live);
                return Some((live, sel.editable));
            }
            // 2) Copy isn't available here. If the range's bounds match the
            //    drag, the range itself is fresh, so its text is the best
            //    replacement for a lagging AXSelectedText.
            if bounds_ok {
                if let Some(rt) = range_text {
                    remember_captured_text(rt);
                    return Some((rt.to_string(), sel.editable));
                }
            }
            // 3) Otherwise give the app a moment to publish the new selection
            //    to its accessibility tree, then re-read.
            thread::sleep(Duration::from_millis(120));
            if let Some(recheck) = read_via_ax() {
                if let Some(text) =
                    ax_selection_text_for_drag(&recheck, matches_anchors(recheck.bounds))
                {
                    remember_captured_text(&text);
                    return Some((text, recheck.editable));
                }
            }
            // 4) Last resort: only fall back to the initial AX text when its
            //    bounds were not known to be out-of-range for this drag and no
            //    conflicting range text was observed.
            if bounds_ok && sel.range_text.is_none() && !sel.text.trim().is_empty() {
                remember_captured_text(&sel.text);
                return Some((sel.text, sel.editable));
            }
            return None;
        }
    }

    let copied = read_via_clipboard();
    if let Some(c) = &copied {
        remember_captured_text(c);
    }
    copied.map(|s| (s, false))
}

/// Clipboard-preserving Cmd+C fallback (preserves both text and images!)
fn read_via_clipboard() -> Option<String> {
    let mut clipboard = arboard::Clipboard::new().ok()?;
    let prev_text = clipboard.get_text().ok();
    let prev_img = if prev_text.is_none() {
        clipboard.get_image().ok().map(|img| {
            arboard::ImageData {
                width: img.width,
                height: img.height,
                bytes: std::borrow::Cow::Owned(img.bytes.into_owned()),
            }
        })
    } else {
        None
    };

    let sentinel = format!("__pickbar_probe_{}__", uuid::Uuid::new_v4());
    let _ = clipboard.set_text(sentinel.clone());

    send_cmd_key(8); // 'C'
    thread::sleep(Duration::from_millis(90));

    let captured = clipboard.get_text().ok();
    if let Some(old) = prev_text {
        let _ = clipboard.set_text(old);
    } else if let Some(img) = prev_img {
        let _ = clipboard.set_image(img);
    } else {
        let _ = clipboard.clear();
    }

    captured.filter(|s| s != &sentinel)
}

pub fn paste_replacement(text: &str) -> Result<(), String> {
    let mut clipboard = arboard::Clipboard::new().map_err(|e| format!("无法访问剪贴板: {}", e))?;
    let prev_text = clipboard.get_text().ok();
    let prev_img = if prev_text.is_none() {
        clipboard.get_image().ok().map(|img| arboard::ImageData {
            width: img.width,
            height: img.height,
            bytes: std::borrow::Cow::Owned(img.bytes.into_owned()),
        })
    } else {
        None
    };

    clipboard
        .set_text(text.to_string())
        .map_err(|e| format!("写入剪贴板失败: {}", e))?;

    thread::sleep(Duration::from_millis(80));
    send_cmd_key(9); // 'V'

    thread::spawn(move || {
        thread::sleep(Duration::from_millis(240));
        if let Ok(mut cb) = arboard::Clipboard::new() {
            if let Some(old) = prev_text {
                let _ = cb.set_text(old);
            } else if let Some(img) = prev_img {
                let _ = cb.set_image(img);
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
    }

    #[test]
    fn fresh_multi_line_drag_matches() {
        let bounds = rect(100.0, 200.0, 260.0, 66.0);
        assert!(ax_selection_matches_drag((105, 211), (250, 266), bounds));
    }

    fn selection(text: &str, range_text: Option<&str>) -> AxSelection {
        AxSelection {
            text: text.to_string(),
            editable: false,
            bounds: Some(rect(100.0, 200.0, 180.0, 22.0)),
            range_text: range_text.map(|s| s.to_string()),
        }
    }

    #[test]
    fn slice_utf16_uses_utf16_offsets() {
        // CJK characters are one UTF-16 unit each; emoji are surrogate pairs.
        let text = "前文算法名😀后文";
        assert_eq!(slice_utf16(text, 2, 3).as_deref(), Some("算法名"));
        assert_eq!(slice_utf16(text, 5, 2).as_deref(), Some("😀"));
        assert_eq!(slice_utf16(text, 2, 0), None);
        assert_eq!(slice_utf16(text, 100, 1), None);
    }

    #[test]
    fn stale_ax_text_is_replaced_by_current_range_text() {
        // Regression: WebKit/CodeMirror had already moved the selection range
        // to the algorithm name (so its bounds matched the drag) while
        // AXSelectedText still returned the previously selected passage.
        let sel = selection(
            "展开成可训练网络。第 k\nk\n步迭代为\nγ\n(\nk\n+\n1\n)",
            Some("Learned Iterative Shrinkage–Thresholding Algorithm"),
        );
        assert_eq!(
            ax_selection_text_for_drag(&sel, true).as_deref(),
            Some("Learned Iterative Shrinkage–Thresholding Algorithm")
        );
    }

    #[test]
    fn consistent_range_text_keeps_ax_text() {
        let sel = selection("algorithm name", Some("algorithm name"));
        assert_eq!(
            ax_selection_text_for_drag(&sel, true).as_deref(),
            Some("algorithm name")
        );
    }

    #[test]
    fn missing_range_text_falls_back_to_ax_text() {
        let sel = selection("algorithm name", None);
        assert_eq!(
            ax_selection_text_for_drag(&sel, true).as_deref(),
            Some("algorithm name")
        );
    }

    #[test]
    fn conflicting_or_stale_bounds_are_not_trusted() {
        // Bounds no longer match the drag: never return text for it.
        let sel = selection(
            "展开成可训练网络。第 k",
            Some("Learned Iterative Shrinkage–Thresholding Algorithm"),
        );
        assert_eq!(ax_selection_text_for_drag(&sel, false), None);

        // A range that yields no text while AXSelectedText is non-empty is
        // treated as inconsistent, forcing the clipboard probe instead.
        let empty_range = selection("stale text", Some("   "));
        assert_eq!(ax_selection_text_for_drag(&empty_range, true), None);
    }
}
