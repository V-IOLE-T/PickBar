use tauri::{
    AppHandle, Emitter, Manager, Theme, WebviewUrl, WebviewWindow, WebviewWindowBuilder,
};
#[cfg(not(target_os = "windows"))]
use tauri::{LogicalPosition, LogicalSize};
#[cfg(not(target_os = "macos"))]
use tauri::{PhysicalPosition, PhysicalSize};


/// Global display bounds expressed in LOGICAL POINTS, in the same coordinate
/// space as `CGEventGetLocation` (main display top-left = origin, Y grows down,
/// negative coords allowed for displays placed left/above the main one).
///
/// This is deliberately NOT `available_monitors()`: on macOS that API reports
/// PHYSICAL pixels (2x on Retina). Mixing those physical bounds with logical
/// cursor points is what pushed floating windows far away from the selection
/// on mixed-DPI setups (2x Retina built-in + 1x external monitor).
#[cfg(target_os = "macos")]
fn macos_display_bounds() -> Vec<(i32, i32, i32, i32)> {
    use core_graphics::display::CGDisplay;

    let mut out = Vec::new();
    for id in CGDisplay::active_displays().unwrap_or_default() {
        let b = CGDisplay::new(id).bounds();
        out.push((
            b.origin.x as i32,
            b.origin.y as i32,
            b.size.width as i32,
            b.size.height as i32,
        ));
    }
    out
}

/// Pick the display rectangle containing `(x, y)` (logical points). Falls back
/// to the main display, then to a conservative 1920x1080 at the origin.
#[cfg(target_os = "macos")]
fn macos_monitor_for_point(x: i32, y: i32) -> (i32, i32, i32, i32) {
    use core_graphics::display::CGDisplay;

    let displays = macos_display_bounds();
    for &(mx, my, mw, mh) in &displays {
        if x >= mx && x < mx + mw && y >= my && y < my + mh {
            return (mx, my, mw, mh);
        }
    }
    if let Ok(ids) = CGDisplay::active_displays() {
        for id in ids {
            let d = CGDisplay::new(id);
            if d.is_main() {
                let b = d.bounds();
                return (
                    b.origin.x as i32,
                    b.origin.y as i32,
                    b.size.width as i32,
                    b.size.height as i32,
                );
            }
        }
    }
    (0, 0, 1920, 1080)
}

/// Detect the real OS light/dark theme directly from OS settings (avoids WebView2 transparent window reporting light).
pub fn detect_system_theme() -> &'static str {
    #[cfg(target_os = "windows")]
    {
        use windows::core::w;
        use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};

        let mut data: u32 = 1;
        let mut size: u32 = std::mem::size_of::<u32>() as u32;
        let status = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
                w!("AppsUseLightTheme"),
                RRF_RT_REG_DWORD,
                None,
                Some(&mut data as *mut u32 as *mut std::ffi::c_void),
                Some(&mut size),
            )
        };
        if status.is_ok() && data == 0 {
            return "dark";
        }
        "light"
    }

    #[cfg(target_os = "macos")]
    {
        if let Ok(output) = std::process::Command::new("defaults")
            .args(["read", "-g", "AppleInterfaceStyle"])
            .output()
        {
            let s = String::from_utf8_lossy(&output.stdout);
            if s.trim().eq_ignore_ascii_case("dark") {
                return "dark";
            }
        }
        "light"
    }

    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        "light"
    }
}

pub fn resolve_effective_theme(pref: &str) -> &'static str {
    match pref {
        "dark" => "dark",
        "light" => "light",
        _ => detect_system_theme(),
    }
}

static LAST_APPLIED_THEME: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());

/// Apply resolved theme to native window frames (including Windows dark title bar) and broadcast to all WebViews.
pub fn apply_theme_to_all_windows(app: &AppHandle, pref: &str) -> &'static str {
    let resolved = resolve_effective_theme(pref);
    {
        if let Ok(mut last) = LAST_APPLIED_THEME.lock() {
            if last.as_str() == resolved {
                return resolved;
            }
            *last = resolved.to_string();
        }
    }
    let native_theme = if resolved == "dark" {
        Theme::Dark
    } else {
        Theme::Light
    };

    let app_clone = app.clone();
    let _ = app.run_on_main_thread(move || {
        for label in ["toolbar", "result", "settings"] {
            if let Some(w) = app_clone.get_webview_window(label) {
                let _ = w.set_theme(Some(native_theme));
            }
        }
    });

    let _ = app.emit("theme:resolved", resolved);
    resolved
}

/// Clamp and position a floating window near cursor `(cursor_x, cursor_y)`,
/// keeping it cleanly inside the monitor's bounds across multi-display and
/// high-DPI setups.
///
/// Coordinate contract:
/// - Windows: `cursor_x/y` are PHYSICAL pixels (`GetCursorPos`/UIA), and Tauri's
///   `available_monitors()` bounds are physical pixels too — everything stays
///   in physical space.
/// - macOS: `cursor_x/y` are LOGICAL points from `CGEventGetLocation`, so the
///   display bounds must also be logical points (`macos_monitor_for_point`)
///   and the window is positioned with `LogicalPosition`/`LogicalSize`. Mixing
///   physical bounds/pixels with logical cursor points was the cause of the
///   toolbar landing far from the selection on Retina + 1x multi-display setups.
pub fn position_near_cursor(
    app: &AppHandle,
    label: &'static str,
    cursor_x: i32,
    cursor_y: i32,
    logical_w: f64,
    logical_h: f64,
    prefer_above: bool,
    steal_focus: bool,
) {
    let app_handle = app.clone();
    let _ = app.run_on_main_thread(move || {
        let Some(win) = app_handle.get_webview_window(label) else {
            return;
        };

        #[cfg(target_os = "macos")]
        {
            // Everything below is in LOGICAL POINTS — the same space as the
            // CGEvent cursor anchor. Never multiply by scale here.
            let (mon_x, mon_y, mon_w, mon_h) = macos_monitor_for_point(cursor_x, cursor_y);
            let margin = 12.0f64;
            let top_pad = 28.0f64; // top menu bar / safe inset, in points
            let bottom_pad = 6.0f64;
            let gap = 14.0f64;
            let max_w = (mon_w as f64 - margin * 2.0).max(1.0);
            let max_h = (mon_h as f64 - top_pad - bottom_pad).max(1.0);
            let w = logical_w.max(1.0).min(max_w);
            let h = logical_h.max(1.0).min(max_h);

            let mut x = cursor_x as f64 - w / 2.0;
            let mut y = if prefer_above {
                cursor_y as f64 - h - gap
            } else {
                cursor_y as f64 + gap
            };

            if prefer_above && y < mon_y as f64 + top_pad {
                y = cursor_y as f64 + gap;
            } else if !prefer_above && y + h > (mon_y + mon_h) as f64 - bottom_pad {
                y = cursor_y as f64 - h - gap;
            }

            let min_x = mon_x as f64 + margin;
            let max_x = (mon_x + mon_w) as f64 - w - margin;
            let max_x = max_x.max(min_x);
            let min_y = mon_y as f64 + top_pad;
            let max_y = (mon_y + mon_h) as f64 - h - bottom_pad;
            let max_y = max_y.max(min_y);

            x = x.clamp(min_x, max_x);
            y = y.clamp(min_y, max_y);

            // Move to the target display BEFORE resizing. The hidden window is
            // created on the main (Retina 2x) display; resizing it while it
            // still lives there bakes a 2x physical size into the WKWebView,
            // which then renders at double size and gets clipped to the
            // top-left quarter once the window is moved to a 1x display (and
            // the result window can be oversized on Retina too). Positioning
            // first lets Tauri update the window's scale factor to the target
            // monitor so the following logical resize produces a viewport
            // that exactly matches the window frame on every display.
            set_macos_window_frame_sync(&win, x, y, w, h);
            let _ = win.set_position(LogicalPosition::new(x, y));
            let _ = win.set_size(LogicalSize::new(w, h));

            if steal_focus {
                let _ = win.show();
                let _ = win.set_focus();
            } else {
                show_without_stealing_focus(&win, 0, 0, 0, 0);
            }
            if label == "toolbar" {
                TOOLBAR_VISIBLE.store(true, std::sync::atomic::Ordering::SeqCst);
                emit_current_toolbar_cursor(&app_handle, &win);
            }
        }

        #[cfg(not(target_os = "macos"))]
        {
            let mut scale = win.scale_factor().unwrap_or(1.0);
            let mut mon_x = 0i32;
            let mut mon_y = 0i32;
            let mut mon_w = 1920i32;
            let mut mon_h = 1080i32;

            if let Ok(monitors) = app_handle.available_monitors() {
                for m in monitors {
                    let pos = m.position();
                    let size = m.size();
                    let in_x = cursor_x >= pos.x && cursor_x < pos.x + size.width as i32;
                    let in_y = cursor_y >= pos.y && cursor_y < pos.y + size.height as i32;
                    if in_x && in_y {
                        scale = m.scale_factor();
                        mon_x = pos.x;
                        mon_y = pos.y;
                        mon_w = size.width as i32;
                        mon_h = size.height as i32;
                        break;
                    }
                }
            }

            let margin = (12.0 * scale).round() as i32;
            let taskbar_pad = (52.0 * scale).round() as i32;
            let gap = (14.0 * scale).round() as i32;

            let max_phys_w = (mon_w - margin * 2).max(1);
            let max_phys_h = (mon_h - margin - taskbar_pad).max(1);
            let phys_w = ((logical_w * scale).round() as i32).min(max_phys_w);
            let phys_h = ((logical_h * scale).round() as i32).min(max_phys_h);

            let mut x = cursor_x - phys_w / 2;
            let mut y = if prefer_above {
                cursor_y - phys_h - gap
            } else {
                cursor_y + gap
            };

            if prefer_above && y < mon_y + margin {
                y = cursor_y + gap;
            } else if !prefer_above && y + phys_h > mon_y + mon_h - taskbar_pad {
                y = cursor_y - phys_h - gap;
            }

            let min_x = mon_x + margin;
            let max_x = (mon_x + mon_w - phys_w - margin).max(min_x);
            let min_y = mon_y + margin;
            let max_y = (mon_y + mon_h - phys_h - taskbar_pad).max(min_y);

            x = x.clamp(min_x, max_x);
            y = y.clamp(min_y, max_y);

            let _ = win.set_size(PhysicalSize::new(phys_w as u32, phys_h as u32));
            let _ = win.set_position(PhysicalPosition::new(x, y));

            if steal_focus {
                let _ = win.show();
                let _ = win.set_focus();
            } else {
                show_without_stealing_focus(&win, x, y, phys_w, phys_h);
            }
        }
    });
}

#[cfg(target_os = "windows")]
pub fn configure_no_activate_window(win: &WebviewWindow) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{
        GetWindowLongPtrW, SetWindowLongPtrW, GWL_EXSTYLE, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
        WS_EX_TOPMOST,
    };

    if let Ok(raw) = win.hwnd() {
        unsafe {
            let hwnd = HWND(raw.0);
            let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
            let updated = ex
                | (WS_EX_NOACTIVATE.0 as isize)
                | (WS_EX_TOOLWINDOW.0 as isize)
                | (WS_EX_TOPMOST.0 as isize);
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, updated);
        }
    }
}

#[cfg(target_os = "macos")]
pub fn configure_no_activate_window(win: &WebviewWindow) {
    use objc2::runtime::AnyObject;

    let is_toolbar = win.label() == "toolbar";
    if let Ok(ns_window) = win.ns_window() {
        unsafe {
            let obj = ns_window as *mut AnyObject;
            if !obj.is_null() {
                if is_toolbar {
                    // Mark `toolbar` as a genuine WindowServer-level non-activating panel
                    // (`NSWindowStyleMaskNonactivatingPanel` on NSPanel + `_setPreventsActivation:`
                    // on NSWindow) so hovering, clicking buttons, or dragging its grip never
                    // activates PickBar or dismisses auto-hiding hotkey windows (iTerm2 F12,
                    // Raycast, Spotlight).
                    let is_panel: bool =
                        objc2::msg_send![obj, isKindOfClass: objc2::class!(NSPanel)];
                    if is_panel {
                        let style: usize = objc2::msg_send![obj, styleMask];
                        if (style & (1usize << 7)) == 0 {
                            let _: () = objc2::msg_send![obj, setStyleMask: style | (1usize << 7)];
                        }
                        let _: () = objc2::msg_send![obj, setFloatingPanel: true];
                        let _: () = objc2::msg_send![obj, setBecomesKeyOnlyIfNeeded: true];
                    }
                    let can_prevent_activation: bool = objc2::msg_send![
                        obj,
                        respondsToSelector: objc2::sel!(_setPreventsActivation:)
                    ];
                    if can_prevent_activation {
                        let _: () = objc2::msg_send![obj, _setPreventsActivation: true];
                    }
                }
                // NSStatusWindowLevel (25) floats above normal & pinned windows without
                // requiring makeKeyAndOrderFront:.
                let _: () = objc2::msg_send![obj, setLevel: 25isize];
                let _: () = objc2::msg_send![obj, setHidesOnDeactivate: false];
                let _: () = objc2::msg_send![obj, setAcceptsMouseMovedEvents: true];
                // CanJoinAllSpaces (1<<0) | Stationary (1<<4) | IgnoresCycle (1<<6)
                let behavior: usize = objc2::msg_send![obj, collectionBehavior];
                let updated = behavior | (1usize << 0) | (1usize << 4) | (1usize << 6);
                let _: () = objc2::msg_send![obj, setCollectionBehavior: updated];
            }
        }
    }
}

#[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
pub fn configure_no_activate_window(_win: &WebviewWindow) {}

/// Grip rectangle reported by the toolbar webview, in CSS pixels relative to
/// the viewport (top-left origin). Only used on macOS by the native mouse-down
/// monitor that starts the window drag synchronously.
#[cfg(target_os = "macos")]
static TOOLBAR_DRAG_REGION: std::sync::Mutex<Option<[f64; 4]>> = std::sync::Mutex::new(None);

#[cfg(target_os = "macos")]
#[repr(C)]
#[derive(Clone, Copy)]
struct NsPoint {
    x: f64,
    y: f64,
}
#[cfg(target_os = "macos")]
unsafe impl objc2::Encode for NsPoint {
    const ENCODING: objc2::Encoding = objc2::Encoding::Struct(
        "CGPoint",
        &[objc2::Encoding::Double, objc2::Encoding::Double],
    );
}
#[cfg(target_os = "macos")]
#[repr(C)]
#[derive(Clone, Copy)]
struct NsSize {
    width: f64,
    height: f64,
}
#[cfg(target_os = "macos")]
unsafe impl objc2::Encode for NsSize {
    const ENCODING: objc2::Encoding = objc2::Encoding::Struct(
        "CGSize",
        &[objc2::Encoding::Double, objc2::Encoding::Double],
    );
}
#[cfg(target_os = "macos")]
#[repr(C)]
#[derive(Clone, Copy)]
struct NsRect {
    origin: NsPoint,
    size: NsSize,
}
#[cfg(target_os = "macos")]
unsafe impl objc2::Encode for NsRect {
    const ENCODING: objc2::Encoding =
        objc2::Encoding::Struct("CGRect", &[NsPoint::ENCODING, NsSize::ENCODING]);
}

#[cfg(target_os = "macos")]
pub fn set_toolbar_drag_region(x: f64, y: f64, width: f64, height: f64) {
    if let Ok(mut slot) = TOOLBAR_DRAG_REGION.lock() {
        *slot = Some([x, y, width, height]);
    }
}

/// Intercept left mouse-downs on the toolbar's drag grip natively and start
/// the window drag right there, synchronously, using the real NSEvent.
///
/// The JS `startDragging()` command goes through async IPC: by the time it
/// runs on the main thread the mouse-down has already been dispatched, and on
/// the first click of an inactive app it has also been consumed by activation.
/// `performWindowDragWithEvent:` then gets a stale/wrong event, which made the
/// first click jump the window and required a second click to actually drag.
/// A local NSEvent monitor runs before AppKit dispatches the event, so we can
/// activate the app, make the toolbar key and hand the exact mouse-down event
/// to AppKit's native drag loop in one step. Clicks outside the grip are
/// passed through untouched so toolbar buttons keep working normally.
#[cfg(target_os = "macos")]
static TOOLBAR_VISIBLE: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

#[cfg(target_os = "macos")]
static TOOLBAR_WATCH_GEN: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

#[cfg(target_os = "macos")]
static TOOLBAR_LAST_CURSOR: std::sync::Mutex<(f64, f64)> = std::sync::Mutex::new((-999.0, -999.0));

#[cfg(target_os = "macos")]
fn set_macos_window_frame_sync(win: &WebviewWindow, x: f64, y: f64, w: f64, h: f64) {
    use core_graphics::display::CGDisplay;
    use objc2::runtime::AnyObject;

    let main_h = CGDisplay::main().bounds().size.height;
    let cocoa_y = main_h - y - h;
    if let Ok(ns_window) = win.ns_window() {
        unsafe {
            let obj = ns_window as *mut AnyObject;
            if !obj.is_null() {
                let rect = NsRect {
                    origin: NsPoint { x, y: cocoa_y },
                    size: NsSize {
                        width: w,
                        height: h,
                    },
                };
                let _: () = objc2::msg_send![obj, setFrame: rect, display: true];
            }
        }
    }
}

#[cfg(target_os = "macos")]
fn emit_toolbar_cursor_from_window_ptr(app: &AppHandle, window_ptr: usize, force: bool) {
    use objc2::runtime::AnyObject;

    unsafe {
        let target = window_ptr as *mut AnyObject;
        if target.is_null() {
            return;
        }
        let visible: bool = objc2::msg_send![target, isVisible];
        if !visible {
            return;
        }
        let mouse: NsPoint = objc2::msg_send![objc2::class!(NSEvent), mouseLocation];
        let frame: NsRect = objc2::msg_send![target, frame];
        let inside = mouse.x >= frame.origin.x
            && mouse.x <= frame.origin.x + frame.size.width
            && mouse.y >= frame.origin.y
            && mouse.y <= frame.origin.y + frame.size.height;
        let (vx, vy) = if inside {
            (
                mouse.x - frame.origin.x,
                (frame.origin.y + frame.size.height) - mouse.y,
            )
        } else {
            (-1.0, -1.0)
        };

        if let Ok(mut last) = TOOLBAR_LAST_CURSOR.lock() {
            if !force && (vx - last.0).abs() < 1.0 && (vy - last.1).abs() < 1.0 {
                return;
            }
            *last = (vx, vy);
        }
        let _ = app.emit(
            "toolbar:cursor",
            serde_json::json!({ "x": vx, "y": vy }),
        );
    }
}

#[cfg(target_os = "macos")]
fn emit_current_toolbar_cursor(app: &AppHandle, win: &WebviewWindow) {
    if let Ok(ns_window) = win.ns_window() {
        let window_ptr = ns_window as usize;
        emit_toolbar_cursor_from_window_ptr(app, window_ptr, true);
        let gen = TOOLBAR_WATCH_GEN.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
        let app_watch = app.clone();
        tauri::async_runtime::spawn(async move {
            let mut interval = tokio::time::interval(std::time::Duration::from_millis(28));
            loop {
                interval.tick().await;
                if !TOOLBAR_VISIBLE.load(std::sync::atomic::Ordering::SeqCst)
                    || TOOLBAR_WATCH_GEN.load(std::sync::atomic::Ordering::SeqCst) != gen
                {
                    break;
                }
                let app_main = app_watch.clone();
                let _ = app_watch.run_on_main_thread(move || {
                    if TOOLBAR_VISIBLE.load(std::sync::atomic::Ordering::Relaxed) {
                        emit_toolbar_cursor_from_window_ptr(&app_main, window_ptr, false);
                    }
                });
            }
        });
    }
}

/// Native macOS mouse interaction monitor for the non-activating floating `toolbar`:
/// 1. Synchronously starts native window dragging when pressing the `⋮⋮` grip.
/// 2. Dispatches first-click button presses (`toolbar:native-click`) directly from
///    `NSEventTypeLeftMouseDown` so `WKWebView`'s internal `WKFlippedView` never
///    swallows the first click on an inactive (`orderFrontRegardless`) window.
/// 3. Streams live cursor coordinates (`toolbar:cursor`) while `TOOLBAR_VISIBLE` is
///    true so hovered buttons highlight smoothly without stealing focus from external apps.
#[cfg(target_os = "macos")]
pub fn install_toolbar_drag_monitor(app: &AppHandle, win: &WebviewWindow) {
    use block2::RcBlock;
    use objc2::runtime::AnyObject;

    let Ok(ns_window) = win.ns_window() else {
        return;
    };
    let window_ptr = ns_window as usize;
    let app_click = app.clone();

    let down_handler = RcBlock::new(move |event: *mut AnyObject| -> *mut AnyObject {
        unsafe {
            if event.is_null() {
                return event;
            }
            let target = window_ptr as *mut AnyObject;
            let event_window: *mut AnyObject = objc2::msg_send![event, window];
            if event_window != target {
                return event;
            }
            let visible: bool = objc2::msg_send![target, isVisible];
            if !visible {
                return event;
            }
            let loc: NsPoint = objc2::msg_send![event, locationInWindow];
            let frame: NsRect = objc2::msg_send![target, frame];
            let x = loc.x;
            let y = frame.size.height - loc.y;

            if let Some([gx, gy, gw, gh]) = TOOLBAR_DRAG_REGION.lock().ok().and_then(|g| *g) {
                let pad = 2.0;
                if x >= gx - pad && x <= gx + gw + pad && y >= gy - pad && y <= gy + gh + pad {
                    let _: () = objc2::msg_send![target, performWindowDragWithEvent: event];
                    return std::ptr::null_mut();
                }
            }

            // Dispatch button hit directly at the exact logical click coordinates `(x, y)`
            // without letting WKFlippedView consume the first click for window activation.
            let _ = app_click.emit(
                "toolbar:native-click",
                serde_json::json!({ "x": x, "y": y }),
            );
            std::ptr::null_mut()
        }
    });

    let app_global_move = app.clone();
    let global_move_handler = RcBlock::new(move |_event: *mut AnyObject| {
        if !TOOLBAR_VISIBLE.load(std::sync::atomic::Ordering::Relaxed) {
            return;
        }
        emit_toolbar_cursor_from_window_ptr(&app_global_move, window_ptr, false);
    });

    let app_local_move = app.clone();
    let local_move_handler = RcBlock::new(move |event: *mut AnyObject| -> *mut AnyObject {
        if TOOLBAR_VISIBLE.load(std::sync::atomic::Ordering::Relaxed) {
            emit_toolbar_cursor_from_window_ptr(&app_local_move, window_ptr, false);
        }
        event
    });

    unsafe {
        // NSEventMaskLeftMouseDown == 1 << 1
        let down_mask: u64 = 1u64 << 1;
        let _m1: *mut AnyObject = objc2::msg_send![
            objc2::class!(NSEvent),
            addLocalMonitorForEventsMatchingMask: down_mask,
            handler: &*down_handler
        ];
        // MouseMoved (1 << 5) | LeftMouseDragged (1 << 6)
        let move_mask: u64 = (1u64 << 5) | (1u64 << 6);
        let _m2: *mut AnyObject = objc2::msg_send![
            objc2::class!(NSEvent),
            addGlobalMonitorForEventsMatchingMask: move_mask,
            handler: &*global_move_handler
        ];
        let _m3: *mut AnyObject = objc2::msg_send![
            objc2::class!(NSEvent),
            addLocalMonitorForEventsMatchingMask: move_mask,
            handler: &*local_move_handler
        ];
        std::mem::forget(down_handler);
        std::mem::forget(global_move_handler);
        std::mem::forget(local_move_handler);
    }
}

#[cfg(not(target_os = "macos"))]
pub fn install_toolbar_drag_monitor(_app: &AppHandle, _win: &WebviewWindow) {}

#[cfg(not(target_os = "macos"))]
pub fn set_toolbar_drag_region(_x: f64, _y: f64, _width: f64, _height: f64) {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ResizeEdges {
    pub left: bool,
    pub right: bool,
    pub top: bool,
    pub bottom: bool,
}

impl ResizeEdges {
    pub fn any(self) -> bool {
        self.left || self.right || self.top || self.bottom
    }
}

/// Hit-test perimeter resize handles of the undecorated `result` window.
///
/// `loc_x`/`loc_y` are in AppKit window coordinates (`(0, 0)` at bottom-left of
/// the window). Keeps `7.1..13pt` on the right mid-edge unobstructed for the
/// 6px `.result-body` scrollbar, and keeps `>14pt` clear for header/footer buttons.
pub(crate) fn hit_test_result_resize_edges(
    loc_x: f64,
    loc_y: f64,
    win_w: f64,
    win_h: f64,
) -> ResizeEdges {
    if win_w <= 28.0 || win_h <= 28.0 {
        return ResizeEdges {
            left: false,
            right: false,
            top: false,
            bottom: false,
        };
    }
    let from_left = loc_x;
    let from_right = win_w - loc_x;
    let from_bottom = loc_y;
    let from_top = win_h - loc_y;

    if from_left < -2.0 || from_right < -2.0 || from_bottom < -2.0 || from_top < -2.0 {
        return ResizeEdges {
            left: false,
            right: false,
            top: false,
            bottom: false,
        };
    }

    let corner_x = from_left <= 14.0 || from_right <= 14.0;
    let corner_y = from_top <= 13.5 || from_bottom <= 13.5;
    if corner_x && corner_y {
        let left = from_left <= 14.0;
        let right = !left && from_right <= 14.0;
        let bottom = from_bottom <= 13.5;
        let top = !bottom && from_top <= 13.5;
        return ResizeEdges {
            left,
            right,
            top,
            bottom,
        };
    }

    let left = from_left <= 8.0;
    let right = !left && from_right <= 7.0;
    let bottom = from_bottom <= 8.0;
    let top = !bottom && from_top <= 8.0;
    ResizeEdges {
        left,
        right,
        top,
        bottom,
    }
}

/// Compute the updated Cocoa window frame (bottom-left screen origin, Y grows up)
/// during an interactive edge/corner drag-resize.
pub(crate) fn compute_resized_cocoa_frame(
    start_x: f64,
    start_y: f64,
    start_w: f64,
    start_h: f64,
    dx: f64,
    dy: f64,
    edges: ResizeEdges,
    min_w: f64,
    max_w: f64,
    min_h: f64,
    max_h: f64,
    screen_top_limit: Option<f64>,
) -> (f64, f64, f64, f64) {
    let mut x = start_x;
    let mut w = start_w;
    if edges.right {
        w = (start_w + dx).clamp(min_w, max_w);
    } else if edges.left {
        let fixed_right = start_x + start_w;
        w = (start_w - dx).clamp(min_w, max_w);
        x = fixed_right - w;
    }

    let mut y = start_y;
    let mut h = start_h;
    if edges.bottom {
        let fixed_top = start_y + start_h;
        h = (start_h - dy).clamp(min_h, max_h);
        y = fixed_top - h;
    } else if edges.top {
        let fixed_bottom = start_y;
        let mut proposed_top = start_y + start_h + dy;
        if let Some(max_top) = screen_top_limit {
            if max_top > fixed_bottom + min_h {
                proposed_top = proposed_top.min(max_top);
            }
        }
        h = (proposed_top - fixed_bottom).clamp(min_h, max_h);
        y = fixed_bottom;
    }

    (x, y, w, h)
}

#[derive(Clone, Debug, Default)]
pub(crate) struct ResultDragRegions {
    pub header: [f64; 4],
    pub excluded: Vec<[f64; 4]>,
}

/// Hit-test whether viewport point `(vx, vy)` (CSS pixels, top-left origin) lies
/// inside `.result-header` without touching any interactive header control.
pub(crate) fn hit_test_result_drag_region(vx: f64, vy: f64, regions: &ResultDragRegions) -> bool {
    let [hx, hy, hw, hh] = regions.header;
    if hw <= 0.0 || hh <= 0.0 {
        return false;
    }
    if vx < hx || vx > hx + hw || vy < hy || vy > hy + hh {
        return false;
    }
    let pad = 1.0;
    for &[ex, ey, ew, eh] in &regions.excluded {
        if ew <= 0.0 || eh <= 0.0 {
            continue;
        }
        if vx >= ex - pad && vx <= ex + ew + pad && vy >= ey - pad && vy <= ey + eh + pad {
            return false;
        }
    }
    true
}

/// Compute the updated Cocoa window origin during a header drag, keeping the
/// exact cursor-to-window offset fixed from `LeftMouseDown` with zero jump.
pub(crate) fn compute_dragged_cocoa_origin(
    start_x: f64,
    start_y: f64,
    dx: f64,
    dy: f64,
) -> (f64, f64) {
    (start_x + dx, start_y + dy)
}

#[cfg(target_os = "macos")]
static RESULT_DRAG_REGIONS: std::sync::Mutex<Option<ResultDragRegions>> =
    std::sync::Mutex::new(None);

#[cfg(target_os = "macos")]
pub fn set_result_drag_regions(header: [f64; 4], excluded: Vec<[f64; 4]>) {
    if let Ok(mut slot) = RESULT_DRAG_REGIONS.lock() {
        *slot = Some(ResultDragRegions { header, excluded });
    }
}

#[cfg(not(target_os = "macos"))]
pub fn set_result_drag_regions(_header: [f64; 4], _excluded: Vec<[f64; 4]>) {}

#[cfg(target_os = "macos")]
#[derive(Clone, Copy)]
struct ActiveResultResize {
    start_mouse: NsPoint,
    start_frame: NsRect,
    edges: ResizeEdges,
    screen_top_limit: Option<f64>,
}

#[cfg(target_os = "macos")]
#[derive(Clone, Copy)]
struct ActiveResultDrag {
    start_mouse: NsPoint,
    start_origin: NsPoint,
}

#[cfg(target_os = "macos")]
static RESULT_RESIZE_STATE: std::sync::Mutex<Option<ActiveResultResize>> =
    std::sync::Mutex::new(None);

#[cfg(target_os = "macos")]
static RESULT_DRAG_STATE: std::sync::Mutex<Option<ActiveResultDrag>> =
    std::sync::Mutex::new(None);

/// Native macOS 8-direction drag-resize AND zero-jump header-drag monitor for
/// the undecorated `result` window.
///
/// 1. Tauri/tao 0.35 on macOS returns `NotSupportedError` for `startResizeDragging`,
///    so handling perimeter `LeftMouseDown`/`LeftMouseDragged`/`LeftMouseUp` directly
///    on `NSWindow` enables smooth 8-direction resizing across full screen height.
/// 2. Tauri's async JS `data-tauri-drag-region` invokes `performWindowDragWithEvent:`
///    after an IPC round-trip; when PickBar was unfocused, `[NSApp currentEvent]` is
///    stale/mismatched and snaps the window's top-left corner to the cursor (jumping
///    the popover to the bottom-right). Tracking `start_mouse` + `start_origin` in
///    this synchronous local monitor keeps the clicked point 1:1 locked to the cursor.
#[cfg(target_os = "macos")]
pub fn install_result_resize_monitor(win: &WebviewWindow) {
    use block2::RcBlock;
    use objc2::runtime::AnyObject;

    let Ok(ns_window) = win.ns_window() else {
        return;
    };
    let window_ptr = ns_window as usize;

    let handler = RcBlock::new(move |event: *mut AnyObject| -> *mut AnyObject {
        unsafe {
            if event.is_null() {
                return event;
            }
            let target = window_ptr as *mut AnyObject;
            let ev_type: usize = objc2::msg_send![event, type];

            // 1 == NSEventTypeLeftMouseDown
            if ev_type == 1 {
                if let Ok(mut slot) = RESULT_RESIZE_STATE.lock() {
                    *slot = None;
                }
                if let Ok(mut slot) = RESULT_DRAG_STATE.lock() {
                    *slot = None;
                }
                let event_window: *mut AnyObject = objc2::msg_send![event, window];
                if event_window != target {
                    return event;
                }
                let visible: bool = objc2::msg_send![target, isVisible];
                if !visible {
                    return event;
                }
                let loc: NsPoint = objc2::msg_send![event, locationInWindow];
                let frame: NsRect = objc2::msg_send![target, frame];
                let edges = hit_test_result_resize_edges(
                    loc.x,
                    loc.y,
                    frame.size.width,
                    frame.size.height,
                );
                if edges.any() {
                    let start_mouse: NsPoint =
                        objc2::msg_send![objc2::class!(NSEvent), mouseLocation];
                    let screen: *mut AnyObject = objc2::msg_send![target, screen];
                    let screen_top_limit = if !screen.is_null() {
                        let vis: NsRect = objc2::msg_send![screen, visibleFrame];
                        Some(vis.origin.y + vis.size.height)
                    } else {
                        None
                    };

                    if let Ok(mut slot) = RESULT_RESIZE_STATE.lock() {
                        *slot = Some(ActiveResultResize {
                            start_mouse,
                            start_frame: frame,
                            edges,
                            screen_top_limit,
                        });
                    }

                    let ns_app: *mut AnyObject =
                        objc2::msg_send![objc2::class!(NSApplication), sharedApplication];
                    if !ns_app.is_null() {
                        let active: bool = objc2::msg_send![ns_app, isActive];
                        if !active {
                            let _: () =
                                objc2::msg_send![ns_app, activateIgnoringOtherApps: true];
                        }
                    }
                    let _: () = objc2::msg_send![target, makeKeyWindow];
                    return std::ptr::null_mut();
                }

                let vx = loc.x;
                let vy = frame.size.height - loc.y;
                let in_header_drag = RESULT_DRAG_REGIONS
                    .lock()
                    .ok()
                    .and_then(|g| g.as_ref().map(|r| hit_test_result_drag_region(vx, vy, r)))
                    .unwrap_or(false);
                if !in_header_drag {
                    return event;
                }

                let start_mouse: NsPoint =
                    objc2::msg_send![objc2::class!(NSEvent), mouseLocation];
                if let Ok(mut slot) = RESULT_DRAG_STATE.lock() {
                    *slot = Some(ActiveResultDrag {
                        start_mouse,
                        start_origin: frame.origin,
                    });
                }

                let ns_app: *mut AnyObject =
                    objc2::msg_send![objc2::class!(NSApplication), sharedApplication];
                if !ns_app.is_null() {
                    let active: bool = objc2::msg_send![ns_app, isActive];
                    if !active {
                        let _: () = objc2::msg_send![ns_app, activateIgnoringOtherApps: true];
                    }
                }
                let _: () = objc2::msg_send![target, makeKeyWindow];
                return std::ptr::null_mut();
            }

            // 6 == NSEventTypeLeftMouseDragged
            if ev_type == 6 {
                let active_resize = RESULT_RESIZE_STATE.lock().ok().and_then(|g| *g);
                if let Some(st) = active_resize {
                    let cur_mouse: NsPoint =
                        objc2::msg_send![objc2::class!(NSEvent), mouseLocation];
                    let dx = cur_mouse.x - st.start_mouse.x;
                    let dy = cur_mouse.y - st.start_mouse.y;
                    let (nx, ny, nw, nh) = compute_resized_cocoa_frame(
                        st.start_frame.origin.x,
                        st.start_frame.origin.y,
                        st.start_frame.size.width,
                        st.start_frame.size.height,
                        dx,
                        dy,
                        st.edges,
                        crate::RESULT_MIN_WIDTH,
                        crate::RESULT_MAX_WIDTH,
                        crate::RESULT_MIN_HEIGHT,
                        crate::RESULT_MAX_HEIGHT,
                        st.screen_top_limit,
                    );
                    let next_rect = NsRect {
                        origin: NsPoint { x: nx, y: ny },
                        size: NsSize {
                            width: nw,
                            height: nh,
                        },
                    };
                    let _: () = objc2::msg_send![target, setFrame: next_rect, display: true];
                    return std::ptr::null_mut();
                }

                let active_drag = RESULT_DRAG_STATE.lock().ok().and_then(|g| *g);
                if let Some(st) = active_drag {
                    let cur_mouse: NsPoint =
                        objc2::msg_send![objc2::class!(NSEvent), mouseLocation];
                    let (nx, ny) = compute_dragged_cocoa_origin(
                        st.start_origin.x,
                        st.start_origin.y,
                        cur_mouse.x - st.start_mouse.x,
                        cur_mouse.y - st.start_mouse.y,
                    );
                    let _: () = objc2::msg_send![target, setFrameOrigin: NsPoint { x: nx, y: ny }];
                    return std::ptr::null_mut();
                }
                return event;
            }

            // 2 == NSEventTypeLeftMouseUp
            if ev_type == 2 {
                let ended_resize = RESULT_RESIZE_STATE
                    .lock()
                    .ok()
                    .and_then(|mut g| g.take())
                    .is_some();
                let ended_drag = RESULT_DRAG_STATE
                    .lock()
                    .ok()
                    .and_then(|mut g| g.take())
                    .is_some();
                if ended_resize || ended_drag {
                    return std::ptr::null_mut();
                }
            }

            event
        }
    });

    unsafe {
        // LeftMouseDown (1<<1) | LeftMouseUp (1<<2) | LeftMouseDragged (1<<6)
        let mask: u64 = (1u64 << 1) | (1u64 << 2) | (1u64 << 6);
        let _monitor: *mut AnyObject = objc2::msg_send![
            objc2::class!(NSEvent),
            addLocalMonitorForEventsMatchingMask: mask,
            handler: &*handler
        ];
        std::mem::forget(handler);
    }
}

#[cfg(not(target_os = "macos"))]
pub fn install_result_resize_monitor(_win: &WebviewWindow) {}

#[cfg(target_os = "windows")]
fn show_without_stealing_focus(win: &WebviewWindow, x: i32, y: i32, w: i32, h: i32) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{
        SetWindowPos, HWND_TOPMOST, SWP_NOACTIVATE, SWP_SHOWWINDOW,
    };

    configure_no_activate_window(win);
    if let Ok(raw) = win.hwnd() {
        unsafe {
            let hwnd = HWND(raw.0);
            let _ = SetWindowPos(
                hwnd,
                HWND_TOPMOST,
                x,
                y,
                w,
                h,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
        }
    } else {
        let _ = win.show();
    }
}

#[cfg(target_os = "macos")]
fn show_without_stealing_focus(win: &WebviewWindow, _x: i32, _y: i32, _w: i32, _h: i32) {
    use objc2::runtime::AnyObject;

    configure_no_activate_window(win);
    if let Ok(ns_window) = win.ns_window() {
        unsafe {
            let obj = ns_window as *mut AnyObject;
            if !obj.is_null() {
                // CRITICAL: Tauri's `win.show()` calls `makeKeyAndOrderFront:`, which
                // steals keyboard focus from the external app where the user just selected
                // text (and promotes any pinned PickBar window to keyWindow when the
                // toolbar later hides, breaking the user's own Cmd+C in the target app).
                // `orderFrontRegardless` displays the toolbar with zero focus change.
                let _: () = objc2::msg_send![obj, orderFrontRegardless];
                return;
            }
        }
    }
    let _ = win.show();
}

#[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
fn show_without_stealing_focus(win: &WebviewWindow, _x: i32, _y: i32, _w: i32, _h: i32) {
    let _ = win.show();
}

#[cfg(target_os = "windows")]
fn force_hide_window(win: &WebviewWindow) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{ShowWindow, SW_HIDE};

    if let Ok(raw) = win.hwnd() {
        unsafe {
            let _ = ShowWindow(HWND(raw.0), SW_HIDE);
        }
    }
    let _ = win.hide();
}

#[cfg(target_os = "macos")]
fn force_hide_window(win: &WebviewWindow) {
    use objc2::runtime::AnyObject;

    if let Ok(ns_window) = win.ns_window() {
        unsafe {
            let obj = ns_window as *mut AnyObject;
            if !obj.is_null() {
                let null_sender: *mut AnyObject = std::ptr::null_mut();
                let _: () = objc2::msg_send![obj, orderOut: null_sender];
                return;
            }
        }
    }
    let _ = win.hide();
}

#[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
fn force_hide_window(win: &WebviewWindow) {
    let _ = win.hide();
}

/// Relinquish PickBar's keyWindow & app-active state and optionally reactivate
/// a specific external application PID (used both on outside clicks and before
/// in-place replacement paste so Cmd+V always lands in the original source app).
pub fn yield_focus_to_pid(app: &AppHandle, target_pid: Option<i32>) {
    let _ = app.emit("result:blur-inputs", ());
    #[cfg(target_os = "macos")]
    {
        let app_handle = app.clone();
        let _ = app.run_on_main_thread(move || unsafe {
            use objc2::runtime::AnyObject;
            if let Some(res_win) = app_handle.get_webview_window("result") {
                if let Ok(ns_win) = res_win.ns_window() {
                    let obj = ns_win as *mut AnyObject;
                    if !obj.is_null() {
                        let is_key: bool = objc2::msg_send![obj, isKeyWindow];
                        if is_key {
                            let _: () = objc2::msg_send![obj, resignKeyWindow];
                        }
                    }
                }
            }
            let ns_app: *mut AnyObject =
                objc2::msg_send![objc2::class!(NSApplication), sharedApplication];
            if let Some(pid) = target_pid {
                if pid > 0 && pid != (std::process::id() as i32) {
                    let target_app: *mut AnyObject = objc2::msg_send![
                        objc2::class!(NSRunningApplication),
                        runningApplicationWithProcessIdentifier: pid
                    ];
                    if !target_app.is_null() {
                        if !ns_app.is_null() {
                            let can_yield: bool = objc2::msg_send![
                                ns_app,
                                respondsToSelector: objc2::sel!(yieldActivationToApplication:)
                            ];
                            if can_yield {
                                let _: () = objc2::msg_send![
                                    ns_app,
                                    yieldActivationToApplication: target_app
                                ];
                            }
                        }
                        // NSApplicationActivateIgnoringOtherApps == 1 << 1 (2usize)
                        let _: bool = objc2::msg_send![
                            target_app,
                            activateWithOptions: 2usize
                        ];
                    }
                }
            }
            if !ns_app.is_null() {
                let active: bool = objc2::msg_send![ns_app, isActive];
                if active {
                    let _: () = objc2::msg_send![ns_app, deactivate];
                }
            }
        });
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = target_pid;
    }
}

/// Pure decision helper (unit-tested below): on an `OutsideClick`, should PickBar
/// actively yield/activate `target_pid`?
///
/// CRITICAL: Only hand off activation when PickBar ITSELF was holding `isActive` or
/// `isKeyWindow` focus (e.g. right after typing in a pinned `result` window).
/// When PickBar was NOT active, macOS WindowServer is already routing focus natively
/// to whichever window the user clicked — calling `activateWithOptions:` while
/// PickBar is inactive would hijack focus away from `layer > 0` floating windows
/// (such as iTerm2's F12 Hotkey Window with `AutoHides: True`, Raycast, or Spotlight).
pub(crate) fn should_handoff_focus_on_outside_click(
    pickbar_app_active: bool,
    pickbar_window_key: bool,
    target_pid: Option<i32>,
    own_pid: i32,
) -> Option<i32> {
    if !pickbar_app_active && !pickbar_window_key {
        return None;
    }
    target_pid.filter(|&pid| pid > 0 && pid != own_pid)
}

/// When the user clicks outside PickBar while PickBar holds `keyWindow` / `NSApp.isActive`
/// (such as after typing in a pinned Result / Quick Input window), explicitly relinquish
/// PickBar's focus to the clicked external process without interfering when PickBar is idle.
pub fn yield_focus_from_pinned_windows(app: &AppHandle) {
    let _ = app.emit("result:blur-inputs", ());
    #[cfg(target_os = "macos")]
    {
        let target_pid = crate::selection::external_pid_at_last_outside_click();
        let app_handle = app.clone();
        let _ = app.run_on_main_thread(move || unsafe {
            use objc2::runtime::AnyObject;
            let mut was_window_key = false;
            if let Some(res_win) = app_handle.get_webview_window("result") {
                if let Ok(ns_win) = res_win.ns_window() {
                    let obj = ns_win as *mut AnyObject;
                    if !obj.is_null() {
                        let is_key: bool = objc2::msg_send![obj, isKeyWindow];
                        if is_key {
                            was_window_key = true;
                            let _: () = objc2::msg_send![obj, resignKeyWindow];
                        }
                    }
                }
            }
            let ns_app: *mut AnyObject =
                objc2::msg_send![objc2::class!(NSApplication), sharedApplication];
            let was_app_active = if !ns_app.is_null() {
                objc2::msg_send![ns_app, isActive]
            } else {
                false
            };
            let own_pid = std::process::id() as i32;
            let Some(pid_to_activate) = should_handoff_focus_on_outside_click(
                was_app_active,
                was_window_key,
                target_pid,
                own_pid,
            ) else {
                if was_app_active && !ns_app.is_null() {
                    let _: () = objc2::msg_send![ns_app, deactivate];
                }
                return;
            };

            let target_app: *mut AnyObject = objc2::msg_send![
                objc2::class!(NSRunningApplication),
                runningApplicationWithProcessIdentifier: pid_to_activate
            ];
            if !target_app.is_null() {
                if !ns_app.is_null() {
                    let can_yield: bool = objc2::msg_send![
                        ns_app,
                        respondsToSelector: objc2::sel!(yieldActivationToApplication:)
                    ];
                    if can_yield {
                        let _: () =
                            objc2::msg_send![ns_app, yieldActivationToApplication: target_app];
                    }
                }
                let _: bool = objc2::msg_send![target_app, activateWithOptions: 2usize];
            }
            if !ns_app.is_null() {
                let active: bool = objc2::msg_send![ns_app, isActive];
                if active {
                    let _: () = objc2::msg_send![ns_app, deactivate];
                }
            }
        });
    }
}

pub fn hide_toolbar(app: &AppHandle) {
    #[cfg(target_os = "macos")]
    {
        TOOLBAR_VISIBLE.store(false, std::sync::atomic::Ordering::SeqCst);
        if let Ok(mut last) = TOOLBAR_LAST_CURSOR.lock() {
            *last = (-999.0, -999.0);
        }
    }
    let _ = app.emit("toolbar:cursor", serde_json::json!({ "x": -1.0, "y": -1.0 }));

    // Immediate async Win32 hide so outside clicks never wait behind main-thread queue
    #[cfg(target_os = "windows")]
    if let Some(win) = app.get_webview_window("toolbar") {
        if let Ok(raw) = win.hwnd() {
            unsafe {
                let _ = windows::Win32::UI::WindowsAndMessaging::ShowWindowAsync(
                    windows::Win32::Foundation::HWND(raw.0),
                    windows::Win32::UI::WindowsAndMessaging::SW_HIDE,
                );
            }
        }
    }

    let app_handle = app.clone();
    let _ = app.run_on_main_thread(move || {
        if let Some(win) = app_handle.get_webview_window("toolbar") {
            force_hide_window(&win);
        }
    });
}

pub fn hide_result(app: &AppHandle) {
    #[cfg(target_os = "windows")]
    if let Some(win) = app.get_webview_window("result") {
        if let Ok(raw) = win.hwnd() {
            unsafe {
                let _ = windows::Win32::UI::WindowsAndMessaging::ShowWindowAsync(
                    windows::Win32::Foundation::HWND(raw.0),
                    windows::Win32::UI::WindowsAndMessaging::SW_HIDE,
                );
            }
        }
    }

    let app_handle = app.clone();
    let _ = app.run_on_main_thread(move || {
        if let Some(win) = app_handle.get_webview_window("result") {
            force_hide_window(&win);
        }
    });
}

/// Open Settings lazily: if already open, focus it; otherwise build on-demand off the IPC thread.
/// When closed, Settings genuinely destroys its WebView2/WKWebView process (0 idle Settings RAM).
pub fn open_settings_window(app: &AppHandle, theme_pref: &str) {
    let resolved = resolve_effective_theme(theme_pref);
    let native_theme = if resolved == "dark" {
        Theme::Dark
    } else {
        Theme::Light
    };

    if app.get_webview_window("settings").is_some() {
        let app_handle = app.clone();
        let _ = app.run_on_main_thread(move || {
            if let Some(win) = app_handle.get_webview_window("settings") {
                let _ = win.set_theme(Some(native_theme));
                let _ = win.show();
                let _ = win.unminimize();
                let _ = win.set_focus();
            }
        });
        return;
    }

    let app_handle = app.clone();
    std::thread::spawn(move || {
        if let Some(win) = app_handle.get_webview_window("settings") {
            let _ = win.show();
            let _ = win.set_focus();
            return;
        }
        let Ok(win) = WebviewWindowBuilder::new(
            &app_handle,
            "settings",
            WebviewUrl::App("index.html?view=settings".into()),
        )
        .title("轻划 PickBar · 设置")
        .inner_size(580.0, 660.0)
        .min_inner_size(490.0, 520.0)
        .center()
        .resizable(true)
        .visible(true)
        .focused(true)
        .build()
        else {
            return;
        };

        let _ = win.set_theme(Some(native_theme));

        // On close: clean up any hidden inline QR login webview, then let Settings destroy itself to free 100% RAM!
        let h_close = app_handle.clone();
        win.on_window_event(move |ev| {
            if let tauri::WindowEvent::CloseRequested { .. } = ev {
                if let Some(lw) = h_close.get_webview_window("doubao-login") {
                    if !lw.is_visible().unwrap_or(true) {
                        crate::doubao::cancel_login_window(
                            &h_close,
                            &h_close.state::<crate::AppState>().doubao,
                        );
                    }
                }
            }
        });
    });
}

/// Position a floating window (such as standalone Quick Input) neatly near the center of the active monitor.
///
/// Same coordinate contract as `position_near_cursor`: physical pixels on
/// Windows, logical points on macOS. On macOS the monitor under the cursor is
/// resolved via CoreGraphics (logical bounds) instead of `primary_monitor()`
/// (physical bounds), so the window is centered on the correct display with a
/// consistent unit.
pub fn position_center_active_monitor(
    app: &AppHandle,
    label: &'static str,
    logical_w: f64,
    logical_h: f64,
) {
    let app_handle = app.clone();
    let _ = app.run_on_main_thread(move || {
        let Some(win) = app_handle.get_webview_window(label) else {
            return;
        };

        #[cfg(target_os = "macos")]
        {
            use core_graphics::display::CGDisplay;
            use core_graphics::event_source::{CGEventSource, CGEventSourceStateID};

            let mouse = CGEventSource::new(CGEventSourceStateID::HIDSystemState)
                .ok()
                .and_then(|src| core_graphics::event::CGEvent::new(src).ok())
                .map(|e| e.location());
            let (mx, my, mw, mh) = mouse
                .map(|m| macos_monitor_for_point(m.x as i32, m.y as i32))
                .unwrap_or_else(|| {
                    if let Ok(ids) = CGDisplay::active_displays() {
                        for id in ids {
                            let d = CGDisplay::new(id);
                            if d.is_main() {
                                let b = d.bounds();
                                return (
                                    b.origin.x as i32,
                                    b.origin.y as i32,
                                    b.size.width as i32,
                                    b.size.height as i32,
                                );
                            }
                        }
                    }
                    (0, 0, 1920, 1080)
                });

            let margin = 12.0f64;
            let top_pad = 28.0f64;
            let bottom_pad = 6.0f64;
            let max_w = (mw as f64 - margin * 2.0).max(1.0);
            let max_h = (mh as f64 - top_pad - bottom_pad).max(1.0);
            let w = logical_w.max(1.0).min(max_w);
            let h = logical_h.max(1.0).min(max_h);
            let min_x = mx as f64 + margin;
            let max_x = (mx as f64 + mw as f64 - w - margin).max(min_x);
            let min_y = my as f64 + top_pad;
            let max_y = (my as f64 + mh as f64 - h - bottom_pad).max(min_y);
            let x = (mx as f64 + (mw as f64 - w) / 2.0).clamp(min_x, max_x);
            let y = (my as f64 + (mh as f64 - h) * 0.36).clamp(min_y, max_y);

            set_macos_window_frame_sync(&win, x, y, w, h);
            let _ = win.set_position(LogicalPosition::new(x, y));
            let _ = win.set_size(LogicalSize::new(w, h));
            let _ = win.show();
            let _ = win.set_focus();
        }

        #[cfg(not(target_os = "macos"))]
        {
            let mut scale = win.scale_factor().unwrap_or(1.0);
            let mut mon_x = 0i32;
            let mut mon_y = 0i32;
            let mut mon_w = 1920i32;
            let mut mon_h = 1080i32;

            if let Ok(Some(m)) = app_handle.primary_monitor() {
                scale = m.scale_factor();
                mon_x = m.position().x;
                mon_y = m.position().y;
                mon_w = m.size().width as i32;
                mon_h = m.size().height as i32;
            }

            // Prefer the monitor under the current mouse cursor on Windows
            #[cfg(target_os = "windows")]
            {
                let mut pt = windows::Win32::Foundation::POINT::default();
                if unsafe { windows::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut pt) }.is_ok() {
                    if let Ok(monitors) = app_handle.available_monitors() {
                        for m in monitors {
                            let pos = m.position();
                            let size = m.size();
                            if pt.x >= pos.x
                                && pt.x < pos.x + size.width as i32
                                && pt.y >= pos.y
                                && pt.y < pos.y + size.height as i32
                            {
                                scale = m.scale_factor();
                                mon_x = pos.x;
                                mon_y = pos.y;
                                mon_w = size.width as i32;
                                mon_h = size.height as i32;
                                break;
                            }
                        }
                    }
                }
            }

            let margin = (12.0 * scale).round() as i32;
            let taskbar_pad = (52.0 * scale).round() as i32;
            let max_phys_w = (mon_w - margin * 2).max(1);
            let max_phys_h = (mon_h - margin - taskbar_pad).max(1);
            let phys_w = ((logical_w * scale).round() as i32).min(max_phys_w);
            let phys_h = ((logical_h * scale).round() as i32).min(max_phys_h);

            let min_x = mon_x + margin;
            let max_x = (mon_x + mon_w - phys_w - margin).max(min_x);
            let min_y = mon_y + margin;
            let max_y = (mon_y + mon_h - phys_h - taskbar_pad).max(min_y);
            let x = (mon_x + (mon_w - phys_w) / 2).clamp(min_x, max_x);
            let y = (mon_y + ((mon_h - phys_h) as f64 * 0.36).round() as i32).clamp(min_y, max_y);

            let _ = win.set_size(PhysicalSize::new(phys_w as u32, phys_h as u32));
            let _ = win.set_position(PhysicalPosition::new(x, y));
            let _ = win.show();
            let _ = win.set_focus();
        }
    });
}

#[cfg(target_os = "macos")]
fn set_capture_alpha(win: &WebviewWindow, alpha: f64) {
    if let Ok(ns_window) = win.ns_window() {
        unsafe {
            let obj = ns_window as *mut objc2::runtime::AnyObject;
            let _: () = objc2::msg_send![obj, setAlphaValue: alpha];
        }
    }
}

/// Synchronously toggle whether the capture window swallows mouse events.
/// Tauri's `set_ignore_cursor_events` dispatches asynchronously to the main
/// queue, which makes the alpha-0 -> opaque hand-off racy; setting the
/// NSWindow flag directly inside our main-thread closure keeps both changes
/// atomic from the window server's point of view.
#[cfg(target_os = "macos")]
fn set_capture_mouse_ignored(win: &WebviewWindow, ignore: bool) {
    if let Ok(ns_window) = win.ns_window() {
        unsafe {
            let obj = ns_window as *mut objc2::runtime::AnyObject;
            let _: () = objc2::msg_send![obj, setIgnoresMouseEvents: ignore];
        }
    }
}

/// Position the fullscreen screenshot selection overlay across the full virtual desktop
/// (exact physical coordinates, topmost above taskbar, zero DPI drift).
///
/// On macOS the window is ordered front at alpha 0 (and ignores the mouse)
/// instead of being shown directly: a WKWebView paints its white default
/// backing / an empty page for the first frame(s) after `show()`, which reads
/// as a full-screen flash. Keeping it invisible but on-screen lets the webview
/// render the dimmed screenshot; `reveal_capture_window` then flips alpha to 1
/// in a single step once that frame is actually painted.
pub fn position_capture_window(
    app: &AppHandle,
    origin_x: i32,
    origin_y: i32,
    width: u32,
    height: u32,
    scale: f32,
    menu_inset: i32,
) {
    let app_handle = app.clone();
    let _ = app.run_on_main_thread(move || {
        let Some(win) = app_handle.get_webview_window("capture") else {
            return;
        };

        #[cfg(target_os = "windows")]
        {
            let _ = (scale, menu_inset);
            use windows::Win32::Foundation::HWND;
            use windows::Win32::UI::WindowsAndMessaging::{
                SetWindowPos, HWND_TOPMOST, SWP_SHOWWINDOW,
            };

            if let Ok(raw) = win.hwnd() {
                unsafe {
                    let _ = SetWindowPos(
                        HWND(raw.0),
                        HWND_TOPMOST,
                        origin_x,
                        origin_y,
                        width as i32,
                        height as i32,
                        SWP_SHOWWINDOW,
                    );
                }
            } else {
                let _ = win.set_position(PhysicalPosition::new(origin_x, origin_y));
                let _ = win.set_size(PhysicalSize::new(width, height));
            }
            let _ = win.show();
            let _ = win.set_focus();
        }

        #[cfg(target_os = "macos")]
        {
            // `width`/`height` are PHYSICAL pixels (decoded PNG), while macOS window
            // coordinates and CoreGraphics display bounds are LOGICAL points. Convert
            // the physical size back to logical points by dividing by the display's
            // scale (2x Retina main screen, 1x external monitor). Passing physical
            // pixels as logical points enlarged the overlay 2x on the Retina screen.
            let scale = if scale > 0.0 { scale } else { 1.0 };
            let logical_w = ((width as f32 / scale).round() as u32).max(1);
            let logical_h = ((height as f32 / scale).round() as u32).max(1);
            // tao converts a LogicalPosition y through
            // setFrameTopLeftPoint(x, main_h - y), so the value it receives is a
            // TOP-DOWN screen coordinate. CGDisplay bounds origins are in the same
            // global display coordinate space (main display top-left = 0,0), so
            // origin_y can be passed directly. The earlier main_h-based formula
            // treated origin_y as a Quartz bottom-left value; that only happens to
            // work on the main display (origin_y == 0) and shifted the overlay
            // ~36pt on secondary displays, painting a second menu-bar row.
            // `menu_inset` is the number of logical points stripped from the top
            // of the capture, so the visible image starts that far below origin_y.
            let pass_y = origin_y + menu_inset;
            let _ = win.set_position(LogicalPosition::new(origin_x, pass_y));
            let _ = win.set_size(LogicalSize::new(logical_w, logical_h));
            let _ = win.set_always_on_top(true);
            // Start invisible so nothing is on screen until the real screenshot
            // frame has been painted; see the doc comment above.
            set_capture_mouse_ignored(&win, true);
            set_capture_alpha(&win, 0.0);
            let _ = win.show();
        }

        #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
        {
            let _ = (scale, menu_inset);
            let _ = win.set_position(LogicalPosition::new(origin_x, origin_y));
            let _ = win.set_size(LogicalSize::new(width, height));
            let _ = win.set_always_on_top(true);
            let _ = win.show();
            let _ = win.set_focus();
        }
    });
}

/// Reveal the capture overlay after its first real frame (the dimmed desktop
/// screenshot) has been painted. On macOS this flips the alpha-0 window from
/// `position_capture_window` to fully opaque in one step and only then gives
/// it keyboard focus / mouse input; other platforms just focus it (they were
/// already shown by `position_capture_window`).
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn reveal_capture_window(app: &AppHandle) {
    let app_handle = app.clone();
    let _ = app.run_on_main_thread(move || {
        let Some(win) = app_handle.get_webview_window("capture") else {
            return;
        };
        #[cfg(target_os = "macos")]
        {
            set_capture_mouse_ignored(&win, false);
            set_capture_alpha(&win, 1.0);
        }
        let _ = win.set_focus();
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hit_tests_all_eight_resize_zones_without_blocking_scrollbar_or_buttons() {
        let (w, h) = (500.0, 440.0);

        // Bottom-right `.resize-se` visual grip at (w - 11, 11)
        assert_eq!(
            hit_test_result_resize_edges(w - 11.0, 11.0, w, h),
            ResizeEdges {
                left: false,
                right: true,
                top: false,
                bottom: true,
            }
        );

        // Top edge (`North`) & bottom edge (`South`)
        assert_eq!(
            hit_test_result_resize_edges(250.0, h - 5.0, w, h),
            ResizeEdges {
                left: false,
                right: false,
                top: true,
                bottom: false,
            }
        );
        assert_eq!(
            hit_test_result_resize_edges(250.0, 5.0, w, h),
            ResizeEdges {
                left: false,
                right: false,
                top: false,
                bottom: true,
            }
        );

        // `.result-body` right scrollbar sits at 7..13pt from right edge -> must NOT be intercepted
        assert!(!hit_test_result_resize_edges(w - 9.5, 220.0, w, h).any());

        // Top-right `X` close button sits around (w - 24, h - 22) -> must NOT be intercepted
        assert!(!hit_test_result_resize_edges(w - 24.0, h - 22.0, w, h).any());

        // Bottom-right footer `复制` button sits around (w - 36, 22) -> must NOT be intercepted
        assert!(!hit_test_result_resize_edges(w - 36.0, 22.0, w, h).any());
    }

    #[test]
    fn cocoa_resize_expands_freely_past_1000pt_and_keeps_opposite_edge_fixed() {
        // Dragging bottom edge downward by 1100pt (dy = -1100 in Cocoa Y-up space):
        // top edge (y + h = 1600) stays fixed while height expands to 1540pt (> old 1000pt cap).
        let (nx, ny, nw, nh) = compute_resized_cocoa_frame(
            80.0,
            1160.0,
            500.0,
            440.0,
            0.0,
            -1100.0,
            ResizeEdges {
                left: false,
                right: false,
                top: false,
                bottom: true,
            },
            crate::RESULT_MIN_WIDTH,
            crate::RESULT_MAX_WIDTH,
            crate::RESULT_MIN_HEIGHT,
            crate::RESULT_MAX_HEIGHT,
            Some(1660.0),
        );
        assert_eq!((nx, nw, nh), (80.0, 500.0, 1540.0));
        assert_eq!(ny + nh, 1600.0);

        // Dragging top edge upward respects menu bar ceiling (`screen_top_limit`) while keeping bottom fixed.
        let (_nx2, ny2, _nw2, nh2) = compute_resized_cocoa_frame(
            80.0,
            100.0,
            500.0,
            440.0,
            0.0,
            2000.0,
            ResizeEdges {
                left: false,
                right: false,
                top: true,
                bottom: false,
            },
            crate::RESULT_MIN_WIDTH,
            crate::RESULT_MAX_WIDTH,
            crate::RESULT_MIN_HEIGHT,
            crate::RESULT_MAX_HEIGHT,
            Some(1412.0),
        );
        assert_eq!(ny2, 100.0);
        assert_eq!(nh2, 1312.0);
    }

    #[test]
    fn result_header_drag_hit_tests_empty_bar_and_preserves_cursor_offset() {
        let regions = ResultDragRegions {
            header: [6.0, 6.0, 468.0, 40.0],
            excluded: vec![
                [18.0, 14.0, 42.0, 25.0],
                [390.0, 13.0, 26.0, 26.0],
                [420.0, 13.0, 26.0, 26.0],
            ],
        };

        assert!(hit_test_result_drag_region(240.0, 20.0, &regions));
        assert!(hit_test_result_drag_region(240.0, 10.0, &regions));

        assert!(!hit_test_result_drag_region(30.0, 24.0, &regions));
        assert!(!hit_test_result_drag_region(402.0, 24.0, &regions));
        assert!(!hit_test_result_drag_region(240.0, 120.0, &regions));

        assert_eq!(
            compute_dragged_cocoa_origin(320.0, 410.0, 0.0, 0.0),
            (320.0, 410.0)
        );
        assert_eq!(
            compute_dragged_cocoa_origin(320.0, 410.0, -45.5, 22.0),
            (274.5, 432.0)
        );
    }

    #[test]
    fn outside_click_focus_handoff_never_steals_focus_when_pickbar_inactive() {
        // PickBar is idle in background while user clicks inside iTerm2 F12 Hotkey Window:
        // MUST NOT activate any background `layer == 0` PID.
        assert_eq!(
            should_handoff_focus_on_outside_click(false, false, Some(4242), 1000),
            None
        );
        // PickBar holds active/key focus (e.g. pinned result window) and user clicks external app:
        // hands off focus cleanly to that external PID.
        assert_eq!(
            should_handoff_focus_on_outside_click(true, false, Some(4242), 1000),
            Some(4242)
        );
        assert_eq!(
            should_handoff_focus_on_outside_click(false, true, Some(4242), 1000),
            Some(4242)
        );
        // Never activates own PID or invalid PID.
        assert_eq!(
            should_handoff_focus_on_outside_click(true, true, Some(1000), 1000),
            None
        );
        assert_eq!(
            should_handoff_focus_on_outside_click(true, true, Some(0), 1000),
            None
        );
    }
}
