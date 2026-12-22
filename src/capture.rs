//! Host game-window capture for Story Co-op cutscene streaming (`#[cfg(windows)]`).
//!
//! Primary path: `PrintWindow(hwnd, dc, PW_RENDERFULLCONTENT)` downscaled into
//! a top-down 32-bit BGRA `DIBSection`.
//! Automatic fallback: desktop `StretchBlt` over the game client rect when
//! `PrintWindow` fails or yields 3 consecutive all-black frames (common on some
//! DX12/Vulkan flip-model swapchains under VODKA).

use std::ffi::c_void;

type Hwnd = *mut c_void;
type Hdc = *mut c_void;
type Hbitmap = *mut c_void;
type Hgdiobj = *mut c_void;

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct Rect {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct Point {
    x: i32,
    y: i32,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct BitmapInfoHeader {
    bi_size: u32,
    bi_width: i32,
    bi_height: i32,
    bi_planes: u16,
    bi_bit_count: u16,
    bi_compression: u32,
    bi_size_image: u32,
    bi_x_pels_per_meter: i32,
    bi_y_pels_per_meter: i32,
    bi_clr_used: u32,
    bi_clr_important: u32,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct BitmapInfo {
    header: BitmapInfoHeader,
    colors: [u32; 1],
}

type EnumWindowsProc = unsafe extern "system" fn(Hwnd, isize) -> i32;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetCurrentProcessId() -> u32;
}

#[link(name = "user32")]
unsafe extern "system" {
    fn EnumWindows(cb: EnumWindowsProc, param: isize) -> i32;
    fn GetWindowThreadProcessId(hwnd: Hwnd, pid: *mut u32) -> u32;
    fn IsWindowVisible(hwnd: Hwnd) -> i32;
    fn IsIconic(hwnd: Hwnd) -> i32;
    fn GetWindowLongW(hwnd: Hwnd, index: i32) -> i32;
    fn GetClientRect(hwnd: Hwnd, rect: *mut Rect) -> i32;
    fn ClientToScreen(hwnd: Hwnd, point: *mut Point) -> i32;
    fn GetDC(hwnd: Hwnd) -> Hdc;
    fn ReleaseDC(hwnd: Hwnd, hdc: Hdc) -> i32;
    fn PrintWindow(hwnd: Hwnd, hdc: Hdc, flags: u32) -> i32;
}

#[link(name = "gdi32")]
unsafe extern "system" {
    fn CreateCompatibleDC(hdc: Hdc) -> Hdc;
    fn DeleteDC(hdc: Hdc) -> i32;
    fn CreateCompatibleBitmap(hdc: Hdc, w: i32, h: i32) -> Hbitmap;
    fn CreateDIBSection(
        hdc: Hdc,
        info: *const BitmapInfo,
        usage: u32,
        bits: *mut *mut c_void,
        section: *mut c_void,
        offset: u32,
    ) -> Hbitmap;
    fn SelectObject(hdc: Hdc, obj: Hgdiobj) -> Hgdiobj;
    fn DeleteObject(obj: Hgdiobj) -> i32;
    fn SetStretchBltMode(hdc: Hdc, mode: i32) -> i32;
    fn StretchBlt(
        dst_dc: Hdc,
        dx: i32,
        dy: i32,
        dw: i32,
        dh: i32,
        src_dc: Hdc,
        sx: i32,
        sy: i32,
        sw: i32,
        sh: i32,
        rop: u32,
    ) -> i32;
}

const GWL_EXSTYLE: i32 = -20;
const WS_EX_TRANSPARENT: i32 = 0x0000_0020;
const WS_EX_TOOLWINDOW: i32 = 0x0000_0080;
const PW_RENDERFULLCONTENT: u32 = 0x0000_0002;
const SRCCOPY: u32 = 0x00CC_0020;
const COLORONCOLOR: i32 = 3;
const DIB_RGB_COLORS: u32 = 0;
const BI_RGB: u32 = 0;

struct SearchCtx {
    pid: u32,
    best: Hwnd,
    best_area: i64,
}

unsafe extern "system" fn enum_proc(hwnd: Hwnd, param: isize) -> i32 {
    let ctx = unsafe { &mut *(param as *mut SearchCtx) };
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
    if pid != ctx.pid {
        return 1;
    }
    if unsafe { IsWindowVisible(hwnd) } == 0 || unsafe { IsIconic(hwnd) } != 0 {
        return 1;
    }
    // Skip ViceHook's click-through overlay and tool windows.
    let ex_style = unsafe { GetWindowLongW(hwnd, GWL_EXSTYLE) };
    if ex_style & (WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW) != 0 {
        return 1;
    }
    let mut rect = Rect::default();
    if unsafe { GetClientRect(hwnd, &mut rect) } == 0 {
        return 1;
    }
    let w = i64::from(rect.right - rect.left);
    let h = i64::from(rect.bottom - rect.top);
    if w >= 320 && h >= 200 {
        let area = w * h;
        if area > ctx.best_area {
            ctx.best_area = area;
            ctx.best = hwnd;
        }
    }
    1
}

fn find_game_window() -> Hwnd {
    let mut ctx = SearchCtx {
        pid: unsafe { GetCurrentProcessId() },
        best: std::ptr::null_mut(),
        best_area: 0,
    };
    unsafe { EnumWindows(enum_proc, (&mut ctx as *mut SearchCtx) as isize) };
    ctx.best
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Backend {
    PrintWindow,
    DesktopBitBlt,
}

pub struct ScreenCapturer {
    width: u32,
    height: u32,
    hwnd: Hwnd,
    backend: Backend,
    black_streak: u32,
    dst_dc: Hdc,
    dst_bmp: Hbitmap,
    dst_old: Hgdiobj,
    dst_bits: *mut u32,
    src_dc: Hdc,
    src_bmp: Hbitmap,
    src_old: Hgdiobj,
    src_w: i32,
    src_h: i32,
    scratch: Vec<u32>,
}

// `ScreenCapturer` is created, used, and dropped exclusively on one host thread.
unsafe impl Send for ScreenCapturer {}

impl ScreenCapturer {
    pub fn new(width: u32, height: u32) -> Result<ScreenCapturer, String> {
        let w = width.clamp(16, 1920);
        let h = height.clamp(16, 1080);
        let mut cap = ScreenCapturer {
            width: w,
            height: h,
            hwnd: std::ptr::null_mut(),
            backend: Backend::PrintWindow,
            black_streak: 0,
            dst_dc: std::ptr::null_mut(),
            dst_bmp: std::ptr::null_mut(),
            dst_old: std::ptr::null_mut(),
            dst_bits: std::ptr::null_mut(),
            src_dc: std::ptr::null_mut(),
            src_bmp: std::ptr::null_mut(),
            src_old: std::ptr::null_mut(),
            src_w: 0,
            src_h: 0,
            scratch: vec![0xFF00_0000; (w * h) as usize],
        };
        cap.alloc_dst(w, h)?;
        Ok(cap)
    }

    pub fn backend_name(&self) -> &'static str {
        match self.backend {
            Backend::PrintWindow => "print-window",
            Backend::DesktopBitBlt => "desktop-bitblt",
        }
    }

    pub fn resize(&mut self, width: u32, height: u32) -> Result<(), String> {
        let w = width.clamp(16, 1920);
        let h = height.clamp(16, 1080);
        if self.width == w && self.height == h {
            return Ok(());
        }
        self.free_dst();
        self.width = w;
        self.height = h;
        self.scratch.resize((w * h) as usize, 0xFF00_0000);
        self.alloc_dst(w, h)
    }

    fn alloc_dst(&mut self, w: u32, h: u32) -> Result<(), String> {
        let screen_dc = unsafe { GetDC(std::ptr::null_mut()) };
        if screen_dc.is_null() {
            return Err("GetDC(NULL) failed".into());
        }
        let dst_dc = unsafe { CreateCompatibleDC(screen_dc) };
        if dst_dc.is_null() {
            unsafe { ReleaseDC(std::ptr::null_mut(), screen_dc) };
            return Err("CreateCompatibleDC failed".into());
        }
        let info = BitmapInfo {
            header: BitmapInfoHeader {
                bi_size: std::mem::size_of::<BitmapInfoHeader>() as u32,
                bi_width: w as i32,
                bi_height: -(h as i32), // top-down DIB
                bi_planes: 1,
                bi_bit_count: 32,
                bi_compression: BI_RGB,
                ..BitmapInfoHeader::default()
            },
            colors: [0],
        };
        let mut bits: *mut c_void = std::ptr::null_mut();
        let dst_bmp = unsafe {
            CreateDIBSection(
                dst_dc,
                &info,
                DIB_RGB_COLORS,
                &mut bits,
                std::ptr::null_mut(),
                0,
            )
        };
        unsafe { ReleaseDC(std::ptr::null_mut(), screen_dc) };
        if dst_bmp.is_null() || bits.is_null() {
            unsafe { DeleteDC(dst_dc) };
            return Err("CreateDIBSection failed".into());
        }
        let dst_old = unsafe { SelectObject(dst_dc, dst_bmp) };
        unsafe { SetStretchBltMode(dst_dc, COLORONCOLOR) };
        self.dst_dc = dst_dc;
        self.dst_bmp = dst_bmp;
        self.dst_old = dst_old;
        self.dst_bits = bits as *mut u32;
        Ok(())
    }

    fn ensure_src(&mut self, w: i32, h: i32) -> bool {
        if !self.src_dc.is_null() && !self.src_bmp.is_null() && self.src_w == w && self.src_h == h {
            return true;
        }
        self.free_src();
        let win_dc = unsafe { GetDC(self.hwnd) };
        if win_dc.is_null() {
            return false;
        }
        let src_dc = unsafe { CreateCompatibleDC(win_dc) };
        let src_bmp = if src_dc.is_null() {
            std::ptr::null_mut()
        } else {
            unsafe { CreateCompatibleBitmap(win_dc, w, h) }
        };
        unsafe { ReleaseDC(self.hwnd, win_dc) };
        if src_dc.is_null() || src_bmp.is_null() {
            if !src_dc.is_null() {
                unsafe { DeleteDC(src_dc) };
            }
            return false;
        }
        self.src_old = unsafe { SelectObject(src_dc, src_bmp) };
        self.src_dc = src_dc;
        self.src_bmp = src_bmp;
        self.src_w = w;
        self.src_h = h;
        true
    }

    fn valid_hwnd(&self) -> bool {
        if self.hwnd.is_null() {
            return false;
        }
        if unsafe { IsWindowVisible(self.hwnd) } == 0 || unsafe { IsIconic(self.hwnd) } != 0 {
            return false;
        }
        let mut rect = Rect::default();
        if unsafe { GetClientRect(self.hwnd, &mut rect) } == 0 {
            return false;
        }
        rect.right - rect.left >= 320 && rect.bottom - rect.top >= 200
    }

    /// Captures the game client area scaled to `(width, height)` BGRA (`0xFFRRGGBB`).
    pub fn capture(&mut self) -> Option<&[u32]> {
        if !self.valid_hwnd() {
            self.hwnd = find_game_window();
            if self.hwnd.is_null() {
                return None;
            }
        }
        let mut rect = Rect::default();
        if unsafe { GetClientRect(self.hwnd, &mut rect) } == 0 {
            return None;
        }
        let sw = rect.right - rect.left;
        let sh = rect.bottom - rect.top;
        if sw <= 0 || sh <= 0 {
            return None;
        }

        let captured = match self.backend {
            Backend::PrintWindow => {
                if !self.ensure_src(sw, sh) {
                    self.backend = Backend::DesktopBitBlt;
                    false
                } else if unsafe { PrintWindow(self.hwnd, self.src_dc, PW_RENDERFULLCONTENT) } == 0 {
                    self.backend = Backend::DesktopBitBlt;
                    false
                } else {
                    unsafe {
                        StretchBlt(
                            self.dst_dc,
                            0,
                            0,
                            self.width as i32,
                            self.height as i32,
                            self.src_dc,
                            0,
                            0,
                            sw,
                            sh,
                            SRCCOPY,
                        ) != 0
                    }
                }
            }
            Backend::DesktopBitBlt => false,
        };

        let ok = if captured {
            true
        } else {
            let mut origin = Point::default();
            if unsafe { ClientToScreen(self.hwnd, &mut origin) } == 0 {
                return None;
            }
            let desktop = unsafe { GetDC(std::ptr::null_mut()) };
            if desktop.is_null() {
                return None;
            }
            let res = unsafe {
                StretchBlt(
                    self.dst_dc,
                    0,
                    0,
                    self.width as i32,
                    self.height as i32,
                    desktop,
                    origin.x,
                    origin.y,
                    sw,
                    sh,
                    SRCCOPY,
                ) != 0
            };
            unsafe { ReleaseDC(std::ptr::null_mut(), desktop) };
            res
        };

        if !ok || self.dst_bits.is_null() {
            return None;
        }

        let count = (self.width * self.height) as usize;
        let raw = unsafe { std::slice::from_raw_parts(self.dst_bits, count) };

        // Detect all-black PrintWindow output and auto-fallback to DesktopBitBlt.
        if self.backend == Backend::PrintWindow && captured {
            let step = (count / 64).max(1);
            let mut all_black = true;
            let mut i = 0usize;
            while i < count {
                if raw[i] & 0x00FF_FFFF != 0 {
                    all_black = false;
                    break;
                }
                i += step;
            }
            if all_black {
                self.black_streak += 1;
                if self.black_streak >= 3 {
                    self.backend = Backend::DesktopBitBlt;
                    self.black_streak = 0;
                    return None;
                }
            } else {
                self.black_streak = 0;
            }
        }

        for (dst, &src) in self.scratch.iter_mut().zip(raw.iter()) {
            *dst = 0xFF00_0000 | (src & 0x00FF_FFFF);
        }
        Some(&self.scratch)
    }

    fn free_src(&mut self) {
        if !self.src_dc.is_null() {
            if !self.src_old.is_null() {
                unsafe { SelectObject(self.src_dc, self.src_old) };
                self.src_old = std::ptr::null_mut();
            }
            if !self.src_bmp.is_null() {
                unsafe { DeleteObject(self.src_bmp) };
                self.src_bmp = std::ptr::null_mut();
            }
            unsafe { DeleteDC(self.src_dc) };
            self.src_dc = std::ptr::null_mut();
        }
        self.src_w = 0;
        self.src_h = 0;
    }

    fn free_dst(&mut self) {
        if !self.dst_dc.is_null() {
            if !self.dst_old.is_null() {
                unsafe { SelectObject(self.dst_dc, self.dst_old) };
                self.dst_old = std::ptr::null_mut();
            }
            if !self.dst_bmp.is_null() {
                unsafe { DeleteObject(self.dst_bmp) };
                self.dst_bmp = std::ptr::null_mut();
            }
            unsafe { DeleteDC(self.dst_dc) };
            self.dst_dc = std::ptr::null_mut();
        }
        self.dst_bits = std::ptr::null_mut();
    }
}

impl Drop for ScreenCapturer {
    fn drop(&mut self) {
        self.free_src();
        self.free_dst();
    }
}
