//! The keyboard as the menu needs it, and the clipboard.
//!
//! ViceHook calls [`on_key`] for every key, on the game window's thread, and
//! keeps doing so while the menu holds the keyboard back from the game
//! (`blockGameInput`) -- which is the point: once input is blocked, the system's
//! key state answers "nothing pressed" to everybody but ViceHook.  Each press
//! is turned into the character the player's keyboard layout makes of it and
//! queued; the script fiber empties the queue once a frame.

use std::collections::VecDeque;
use std::ffi::c_void;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use crate::menu::{Input, vk};

type Handle = *mut c_void;

#[link(name = "user32")]
unsafe extern "system" {
    fn GetAsyncKeyState(key: i32) -> i16;
    fn GetKeyState(key: i32) -> i16;
    fn ToUnicodeEx(vk: u32, scan: u32, state: *const u8, out: *mut u16, cap: i32, flags: u32, layout: Handle) -> i32;
    fn GetKeyboardLayout(thread: u32) -> Handle;
    fn GetForegroundWindow() -> Handle;
    fn GetWindowThreadProcessId(window: Handle, process: *mut u32) -> u32;
    fn OpenClipboard(owner: Handle) -> i32;
    fn CloseClipboard() -> i32;
    fn EmptyClipboard() -> i32;
    fn GetClipboardData(format: u32) -> Handle;
    fn SetClipboardData(format: u32, data: Handle) -> Handle;
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GlobalAlloc(flags: u32, bytes: usize) -> Handle;
    fn GlobalLock(memory: Handle) -> *mut c_void;
    fn GlobalUnlock(memory: Handle) -> i32;
    fn GlobalFree(memory: Handle) -> Handle;
}

const CF_UNICODETEXT: u32 = 13;
const GMEM_MOVEABLE: u32 = 0x0002;
/// `ToUnicodeEx`: leave the keyboard's own state (dead keys) alone.
const KEEP_STATE: u32 = 0x4;
const VK_SHIFT: usize = 0x10;
const VK_CONTROL: usize = 0x11;
const VK_MENU: usize = 0x12;
const VK_CAPITAL: i32 = 0x14;

/// Which keys are down, as the handler last heard.
static DOWN: Mutex<[bool; 256]> = Mutex::new([false; 256]);
static QUEUE: Mutex<VecDeque<Input>> = Mutex::new(VecDeque::new());
/// The menu is open: every key is queued.  Closed, only the menu's own key is.
static CAPTURE: AtomicBool = AtomicBool::new(false);
static MENU_KEY: AtomicU32 = AtomicU32::new(0x71);

/// More than a frame's worth of typing is a queue nobody is emptying.
const MAX_QUEUED: usize = 64;

pub fn set_menu_key(code: u32) {
    MENU_KEY.store(code, Ordering::Relaxed);
}

/// The menu opened or closed.  On opening, the modifiers are read from the
/// system once: a Shift let go while the game was in the background never
/// reached the handler.
pub fn set_capture(on: bool) {
    let was = CAPTURE.swap(on, Ordering::Relaxed);
    if on
        && !was
        && let Ok(mut down) = DOWN.lock()
    {
        for code in [0x10, 0x11, 0x12, 0xA0, 0xA1, 0xA2, 0xA3, 0xA4, 0xA5] {
            down[code] = (unsafe { GetAsyncKeyState(code as i32) } as u16) & 0x8000 != 0;
        }
    }
}

/// True while the menu owns keyboard input.
pub fn capturing() -> bool {
    CAPTURE.load(Ordering::Relaxed)
}

/// Everything typed since the last call, oldest first.
pub fn take() -> Vec<Input> {
    QUEUE.lock().map(|mut q| q.drain(..).collect()).unwrap_or_default()
}

/// Whether `code` is held down right now.
pub fn held(code: u32) -> bool {
    DOWN.lock().map(|down| down[(code & 0xFF) as usize]).unwrap_or(false)
}

fn push(input: Input) {
    if let Ok(mut queue) = QUEUE.lock() {
        if queue.len() >= MAX_QUEUED {
            queue.pop_front();
        }
        queue.push_back(input);
    }
}

/// One key going down (`down`) or up, as ViceHook reports it.
pub fn on_key(code: u32, scan: u8, down: bool) {
    let slot = (code & 0xFF) as usize;
    let (was, shift, ctrl, alt) = {
        let Ok(mut keys) = DOWN.lock() else { return };
        let was = keys[slot];
        keys[slot] = down;
        let shift = keys[VK_SHIFT] || keys[0xA0] || keys[0xA1];
        let ctrl = keys[VK_CONTROL] || keys[0xA2] || keys[0xA3];
        let alt = keys[VK_MENU] || keys[0xA4] || keys[0xA5];
        (was, shift, ctrl, alt)
    };
    if !down {
        return;
    }
    if !CAPTURE.load(Ordering::Relaxed) && code != MENU_KEY.load(Ordering::Relaxed) {
        return;
    }
    // Ctrl+Alt is AltGr on most European layouts: it types, it is no shortcut.
    let shortcut = ctrl && !alt;
    if shortcut && code == vk::V && !was {
        push(Input::Paste(clipboard_text()));
        return;
    }
    let ch = if shortcut { None } else { unsafe { character(code, scan, shift, ctrl && alt) } };
    push(Input::Key { vk: code, ch, ctrl: shortcut, shift, repeat: was });
}

/// What the foreground window's keyboard layout types for this key.
unsafe fn character(code: u32, scan: u8, shift: bool, altgr: bool) -> Option<char> {
    let mut state = [0u8; 256];
    if shift {
        state[VK_SHIFT] = 0x80;
        state[0xA0] = 0x80;
    }
    if altgr {
        state[VK_CONTROL] = 0x80;
        state[VK_MENU] = 0x80;
        state[0xA2] = 0x80;
        state[0xA5] = 0x80;
    }
    if unsafe { GetKeyState(VK_CAPITAL) } & 1 != 0 {
        state[VK_CAPITAL as usize] = 0x01;
    }
    let thread = unsafe { GetWindowThreadProcessId(GetForegroundWindow(), std::ptr::null_mut()) };
    let layout = unsafe { GetKeyboardLayout(thread) };
    let mut out = [0u16; 8];
    let n = unsafe {
        ToUnicodeEx(code, u32::from(scan), state.as_ptr(), out.as_mut_ptr(), out.len() as i32, KEEP_STATE, layout)
    };
    if n != 1 {
        return None;
    }
    char::from_u32(u32::from(out[0])).filter(|c| !c.is_control())
}

/// The clipboard's text, or nothing.
pub fn clipboard_text() -> String {
    let mut text = String::new();
    unsafe {
        if OpenClipboard(std::ptr::null_mut()) == 0 {
            return text;
        }
        let data = GetClipboardData(CF_UNICODETEXT);
        if !data.is_null() {
            let wide = GlobalLock(data) as *const u16;
            if !wide.is_null() {
                let mut len = 0usize;
                while len < 4096 && *wide.add(len) != 0 {
                    len += 1;
                }
                text = String::from_utf16_lossy(std::slice::from_raw_parts(wide, len));
                GlobalUnlock(data);
            }
        }
        CloseClipboard();
    }
    text
}

/// Puts `text` on the clipboard.  `false` when the clipboard was busy.
pub fn set_clipboard(text: &str) -> bool {
    let wide: Vec<u16> = text.encode_utf16().chain(Some(0)).collect();
    unsafe {
        // The game's window owns it: a clipboard emptied with no owner refuses
        // the data put on it next.
        if OpenClipboard(GetForegroundWindow()) == 0 {
            return false;
        }
        EmptyClipboard();
        let memory = GlobalAlloc(GMEM_MOVEABLE, wide.len() * 2);
        let mut done = false;
        if !memory.is_null() {
            let target = GlobalLock(memory) as *mut u16;
            if !target.is_null() {
                std::ptr::copy_nonoverlapping(wide.as_ptr(), target, wide.len());
                GlobalUnlock(memory);
                done = !SetClipboardData(CF_UNICODETEXT, memory).is_null();
            }
            if !done {
                GlobalFree(memory);
            }
        }
        CloseClipboard();
        done
    }
}
