//! Platform context menus: AppKit's `NSMenu` on macOS, a Win32 popup menu on
//! Windows. Other platforms have no toolkit menu to borrow (X11 and Wayland
//! leave that to GTK/Qt), and nor has a browser page, so [`AVAILABLE`] is
//! false there and the app draws its own.
//!
//! A platform menu runs an event loop of its own until it closes. Call
//! [`popup`] from a spawned task, not from inside an event handler, so GPUI's
//! state isn't borrowed while that loop pumps events.
//!
//! On macOS GPUI's tasks are blocks on the main dispatch queue, which does
//! not start another block until the one running is done, whatever loops run
//! inside it: a menu opened from one would hold up every other task, and
//! drawing with them. So there the menu opens from the run loop itself, and
//! the task waits for its result.

use gpui::{Keystroke, Window};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

/// Whether this platform has a native context menu to show.
pub const AVAILABLE: bool = cfg!(any(target_os = "macos", windows));

/// One line of a menu.
pub struct Entry {
    pub label: String,
    /// The keys that do the same thing in the app, shown at the right.
    pub key: Option<Keystroke>,
    pub checked: bool,
    pub separator: bool,
}

/// What [`popup`] needs from the window, captured while handling the click.
#[derive(Clone, Copy)]
#[cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))]
pub struct Anchor {
    /// `NSView*` on macOS, `HWND` on Windows.
    handle: usize,
    /// Logical pixels from the window's top-left.
    x: f32,
    y: f32,
    /// Physical pixels per logical pixel (Windows works in physical ones).
    #[cfg_attr(not(windows), allow(dead_code))]
    scale: f32,
}

impl Anchor {
    pub fn new(window: &Window, position: gpui::Point<gpui::Pixels>) -> Option<Anchor> {
        let handle = match HasWindowHandle::window_handle(window).ok()?.as_raw() {
            RawWindowHandle::AppKit(h) => h.ns_view.as_ptr() as usize,
            RawWindowHandle::Win32(h) => h.hwnd.get() as usize,
            _ => return None,
        };
        Some(Anchor { handle, x: f32::from(position.x), y: f32::from(position.y), scale: window.scale_factor() })
    }
}

/// Shows `entries` at the anchor and returns the index chosen, if any.
pub async fn popup(anchor: Anchor, entries: Vec<Entry>) -> Option<usize> {
    #[cfg(target_os = "macos")]
    return platform::popup_from_run_loop(anchor, entries).await.ok().flatten();
    #[cfg(not(target_os = "macos"))]
    platform::popup(anchor, &entries)
}

#[cfg(target_os = "macos")]
mod platform {
    use super::{Anchor, Entry};
    use objc2::encode::{Encode, Encoding};
    use objc2::rc::autoreleasepool;
    use objc2::runtime::{AnyClass, AnyObject, Bool, ClassBuilder, Sel};
    use objc2::{class, msg_send, sel};
    use futures::channel::oneshot;
    use std::cell::RefCell;
    use std::ffi::CString;
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicIsize, Ordering};

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CGPoint {
        x: f64,
        y: f64,
    }
    unsafe impl Encode for CGPoint {
        const ENCODING: Encoding = Encoding::Struct("CGPoint", &[f64::ENCODING, f64::ENCODING]);
    }
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CGSize {
        width: f64,
        height: f64,
    }
    unsafe impl Encode for CGSize {
        const ENCODING: Encoding = Encoding::Struct("CGSize", &[f64::ENCODING, f64::ENCODING]);
    }
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CGRect {
        origin: CGPoint,
        size: CGSize,
    }
    unsafe impl Encode for CGRect {
        const ENCODING: Encoding = Encoding::Struct("CGRect", &[CGPoint::ENCODING, CGSize::ENCODING]);
    }

    /// The tag of the item last chosen; menus are modal, so one slot will do.
    static PICKED: AtomicIsize = AtomicIsize::new(-1);

    extern "C" fn pick(_this: &AnyObject, _sel: Sel, sender: *mut AnyObject) {
        if !sender.is_null() {
            let tag: isize = unsafe { msg_send![sender, tag] };
            PICKED.store(tag, Ordering::SeqCst);
        }
    }

    struct Request {
        anchor: Anchor,
        entries: Vec<Entry>,
        done: oneshot::Sender<Option<usize>>,
    }

    thread_local! {
        /// The menu to open when the run loop comes round (main thread only).
        static WAITING: RefCell<Option<Request>> = const { RefCell::new(None) };
    }

    /// Opens the menu the next time the run loop comes round, by when the
    /// caller's block on the main queue is over.
    pub fn popup_from_run_loop(anchor: Anchor, entries: Vec<Entry>) -> oneshot::Receiver<Option<usize>> {
        let (done, picked) = oneshot::channel();
        WAITING.set(Some(Request { anchor, entries, done }));
        // SAFETY: `traqueurShow:` takes one object, here none; the run loop
        // retains the target until it has called it.
        unsafe {
            let target: *mut AnyObject = msg_send![target_class(), new];
            let none: *mut AnyObject = std::ptr::null_mut();
            let _: () = msg_send![target, performSelector: sel!(traqueurShow:), withObject: none, afterDelay: 0.0f64];
            let _: () = msg_send![target, release];
        }
        picked
    }

    extern "C" fn show(_this: &AnyObject, _sel: Sel, _argument: *mut AnyObject) {
        if let Some(Request { anchor, entries, done }) = WAITING.take() {
            let _ = done.send(popup(anchor, &entries));
        }
    }

    /// A tiny `NSObject` subclass that opens menus and receives their items'
    /// action.
    fn target_class() -> &'static AnyClass {
        static CLASS: OnceLock<&'static AnyClass> = OnceLock::new();
        CLASS.get_or_init(|| {
            let mut builder = ClassBuilder::new(c"TraqueurMenuTarget", class!(NSObject))
                .expect("TraqueurMenuTarget registered once");
            // SAFETY: the signatures match `-(void)traqueurPick:(id)sender` and
            // `-(void)traqueurShow:(id)argument`.
            unsafe {
                builder.add_method(sel!(traqueurPick:), pick as extern "C" fn(_, _, _));
                builder.add_method(sel!(traqueurShow:), show as extern "C" fn(_, _, _));
            }
            builder.register()
        })
    }

    unsafe fn ns_string(s: &str) -> *mut AnyObject {
        let c = CString::new(s.replace('\0', "")).unwrap_or_default();
        unsafe { msg_send![class!(NSString), stringWithUTF8String: c.as_ptr()] }
    }

    /// The character AppKit names a key by.
    fn key_equivalent(key: &str) -> &str {
        match key {
            "backspace" => "\u{8}",
            "delete" => "\u{7f}",
            "enter" => "\r",
            "escape" => "\u{1b}",
            "space" => " ",
            "up" => "\u{f700}",
            "down" => "\u{f701}",
            key => key,
        }
    }

    fn popup(anchor: Anchor, entries: &[Entry]) -> Option<usize> {
        let view = anchor.handle as *mut AnyObject;
        if view.is_null() || entries.is_empty() {
            return None;
        }
        PICKED.store(-1, Ordering::SeqCst);
        autoreleasepool(|_| unsafe {
            let menu: *mut AnyObject = msg_send![class!(NSMenu), alloc];
            let menu: *mut AnyObject = msg_send![menu, initWithTitle: ns_string("")];
            let _: () = msg_send![menu, setAutoenablesItems: Bool::NO];
            let target: *mut AnyObject = msg_send![target_class(), new];
            for (i, e) in entries.iter().enumerate() {
                if e.separator {
                    let sep: *mut AnyObject = msg_send![class!(NSMenuItem), separatorItem];
                    let _: () = msg_send![menu, addItem: sep];
                    continue;
                }
                let key = e.key.as_ref().map_or("", |stroke| key_equivalent(&stroke.key));
                let item: *mut AnyObject = msg_send![class!(NSMenuItem), alloc];
                let item: *mut AnyObject = msg_send![
                    item,
                    initWithTitle: ns_string(&e.label),
                    action: sel!(traqueurPick:),
                    keyEquivalent: ns_string(key)
                ];
                // NSEventModifierFlags: shift, control, option, command.
                let mask = e.key.as_ref().map_or(0usize, |stroke| {
                    let held = stroke.modifiers;
                    [(held.shift, 17), (held.control, 18), (held.alt, 19), (held.platform, 20)]
                        .iter()
                        .filter(|(on, _)| *on)
                        .fold(0, |mask, (_, bit)| mask | 1 << bit)
                });
                let _: () = msg_send![item, setKeyEquivalentModifierMask: mask];
                let _: () = msg_send![item, setState: isize::from(e.checked)];
                let _: () = msg_send![item, setTarget: target];
                let _: () = msg_send![item, setTag: i as isize];
                let _: () = msg_send![menu, addItem: item];
                let _: () = msg_send![item, release];
            }
            // GPUI's view isn't flipped: AppKit's y runs up from the bottom.
            let bounds: CGRect = msg_send![view, bounds];
            let at = CGPoint { x: anchor.x as f64, y: bounds.size.height - anchor.y as f64 };
            let none: *mut AnyObject = std::ptr::null_mut();
            let _: Bool = msg_send![menu, popUpMenuPositioningItem: none, atLocation: at, inView: view];
            let _: () = msg_send![menu, release];
            let _: () = msg_send![target, release];
        });
        usize::try_from(PICKED.swap(-1, Ordering::SeqCst)).ok().filter(|&i| i < entries.len())
    }
}

#[cfg(windows)]
mod platform {
    use super::{Anchor, Entry};
    use std::ffi::c_void;

    type Handle = *mut c_void;

    #[repr(C)]
    struct Point {
        x: i32,
        y: i32,
    }

    const MF_STRING: u32 = 0x0000;
    const MF_CHECKED: u32 = 0x0008;
    const MF_SEPARATOR: u32 = 0x0800;
    const TPM_RIGHTBUTTON: u32 = 0x0002;
    const TPM_RETURNCMD: u32 = 0x0100;

    #[link(name = "user32")]
    unsafe extern "system" {
        fn CreatePopupMenu() -> Handle;
        fn AppendMenuW(menu: Handle, flags: u32, id: usize, text: *const u16) -> i32;
        fn TrackPopupMenuEx(menu: Handle, flags: u32, x: i32, y: i32, hwnd: Handle, params: *const c_void) -> i32;
        fn DestroyMenu(menu: Handle) -> i32;
        fn ClientToScreen(hwnd: Handle, point: *mut Point) -> i32;
    }

    pub fn popup(anchor: Anchor, entries: &[Entry]) -> Option<usize> {
        let hwnd = anchor.handle as Handle;
        if hwnd.is_null() || entries.is_empty() {
            return None;
        }
        // SAFETY: plain Win32 calls on a menu we create and destroy here.
        unsafe {
            let menu = CreatePopupMenu();
            if menu.is_null() {
                return None;
            }
            for (i, e) in entries.iter().enumerate() {
                if e.separator {
                    AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null());
                } else {
                    // A tab right-aligns the key hint, as Windows menus do for accelerators.
                    let mut label = e.label.replace('&', "&&");
                    if let Some(stroke) = &e.key {
                        label.push('\t');
                        label.push_str(&stroke.unparse(gpui::OperatingSystem::Windows).replace('-', "+"));
                    }
                    let text: Vec<u16> = label.encode_utf16().chain([0]).collect();
                    let flags = if e.checked { MF_STRING | MF_CHECKED } else { MF_STRING };
                    // Ids start at 1: TrackPopupMenuEx returns 0 for "nothing chosen".
                    AppendMenuW(menu, flags, i + 1, text.as_ptr());
                }
            }
            let mut at = Point { x: (anchor.x * anchor.scale) as i32, y: (anchor.y * anchor.scale) as i32 };
            ClientToScreen(hwnd, &mut at);
            let id = TrackPopupMenuEx(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON, at.x, at.y, hwnd, std::ptr::null());
            DestroyMenu(menu);
            usize::try_from(id).ok().and_then(|id| id.checked_sub(1)).filter(|&i| i < entries.len())
        }
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
mod platform {
    use super::{Anchor, Entry};

    pub fn popup(_anchor: Anchor, _entries: &[Entry]) -> Option<usize> {
        None
    }
}
