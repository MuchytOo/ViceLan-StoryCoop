//! Host game-window capture for Story Co-op cutscene streaming (`#[cfg(windows)]`).
//!
//! Primary path: GPU-accelerated DXGI Desktop Duplication (`d3d11.dll` loaded
//! dynamically via `LoadLibraryA`) cropping the game client rect into a staging
//! texture and downscaling into BGRA.
//! Automatic fallback: `PrintWindow(hwnd, dc, PW_RENDERFULLCONTENT)` and then
//! desktop `StretchBlt` when DXGI is unavailable, loses access twice, or
//! `PrintWindow` fails / yields 3 consecutive all-black frames.

use std::ffi::{c_char, c_void};

type Hwnd = *mut c_void;
type Hdc = *mut c_void;
type Hbitmap = *mut c_void;
type Hgdiobj = *mut c_void;
type Hmodule = *mut c_void;
type Hresult = i32;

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
#[derive(Clone, Copy)]
struct Guid {
    data1: u32,
    data2: u16,
    data3: u16,
    data4: [u8; 8],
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

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct DxgiOutputDesc {
    device_name: [u16; 32],
    desktop_coordinates: Rect,
    attached_to_desktop: i32,
    rotation: u32,
    monitor: *mut c_void,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct DxgiOutduplPointerPosition {
    position: Point,
    visible: i32,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct DxgiOutduplFrameInfo {
    last_present_time: i64,
    last_mouse_update_time: i64,
    accumulated_frames: u32,
    rects_coalesced: i32,
    protected_content_masked_out: i32,
    pointer_position: DxgiOutduplPointerPosition,
    total_metadata_buffer_size: u32,
    pointer_shape_buffer_size: u32,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct DxgiSampleDesc {
    count: u32,
    quality: u32,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct D3d11Texture2dDesc {
    width: u32,
    height: u32,
    mip_levels: u32,
    array_size: u32,
    format: u32,
    sample_desc: DxgiSampleDesc,
    usage: u32,
    bind_flags: u32,
    cpu_access_flags: u32,
    misc_flags: u32,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct D3d11MappedSubresource {
    data: *mut c_void,
    row_pitch: u32,
    depth_pitch: u32,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct D3d11Box {
    left: u32,
    top: u32,
    front: u32,
    right: u32,
    bottom: u32,
    back: u32,
}

type EnumWindowsProc = unsafe extern "system" fn(Hwnd, isize) -> i32;
type D3d11CreateDeviceFn = unsafe extern "system" fn(
    *mut c_void, // adapter
    u32,         // driver type
    Hmodule,     // software
    u32,         // flags
    *const u32,  // feature levels
    u32,         // feature level count
    u32,         // sdk version
    *mut *mut c_void,
    *mut u32,
    *mut *mut c_void,
) -> Hresult;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetCurrentProcessId() -> u32;
    fn LoadLibraryA(name: *const c_char) -> Hmodule;
    fn GetProcAddress(module: Hmodule, name: *const u8) -> *mut c_void;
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

const IID_IDXGIDEVICE: Guid = Guid {
    data1: 0x54ec_77fa,
    data2: 0x1377,
    data3: 0x44e6,
    data4: [0x8c, 0x32, 0x88, 0xfd, 0x5f, 0x44, 0xc8, 0x4c],
};
const IID_IDXGIOUTPUT1: Guid = Guid {
    data1: 0x00cd_dea8,
    data2: 0x939b,
    data3: 0x4b83,
    data4: [0xa3, 0x40, 0xa6, 0x85, 0x22, 0x66, 0x66, 0xcc],
};
const IID_ID3D11TEXTURE2D: Guid = Guid {
    data1: 0x6f15_aaf2,
    data2: 0xd208,
    data3: 0x4e89,
    data4: [0x9a, 0xb4, 0x48, 0x95, 0x35, 0xd3, 0x4f, 0x9c],
};

const D3D_DRIVER_TYPE_HARDWARE: u32 = 1;
const D3D11_CREATE_DEVICE_BGRA_SUPPORT: u32 = 0x20;
const D3D11_SDK_VERSION: u32 = 7;
const D3D11_USAGE_STAGING: u32 = 3;
const D3D11_CPU_ACCESS_READ: u32 = 0x20000;
const D3D11_MAP_READ: u32 = 1;
const DXGI_ERROR_ACCESS_LOST: Hresult = 0x887A_0026_u32 as i32;
const DXGI_ERROR_WAIT_TIMEOUT: Hresult = 0x887A_0027_u32 as i32;
const DXGI_FORMAT_R10G10B10A2_UNORM: u32 = 24;
const DXGI_FORMAT_R8G8B8A8_UNORM: u32 = 28;
const DXGI_FORMAT_R8G8B8A8_UNORM_SRGB: u32 = 29;
const DXGI_FORMAT_B8G8R8A8_UNORM: u32 = 87;
const DXGI_FORMAT_B8G8R8A8_UNORM_SRGB: u32 = 91;

/// Reads a COM vtable function pointer at `slot`.
///
/// # Safety
/// `obj` must be a non-null COM interface pointer whose vtable has at least `slot + 1` entries.
unsafe fn com_slot<T: Copy>(obj: *mut c_void, slot: usize) -> T {
    let vtbl = unsafe { *(obj as *const *const usize) };
    let entry = unsafe { *vtbl.add(slot) };
    unsafe { std::mem::transmute_copy(&entry) }
}

unsafe fn com_release(obj: *mut c_void) {
    if !obj.is_null() {
        let release: unsafe extern "system" fn(*mut c_void) -> u32 = unsafe { com_slot(obj, 2) };
        unsafe { release(obj) };
    }
}

unsafe fn com_query(obj: *mut c_void, iid: &Guid) -> *mut c_void {
    if obj.is_null() {
        return std::ptr::null_mut();
    }
    let qi: unsafe extern "system" fn(*mut c_void, *const Guid, *mut *mut c_void) -> Hresult =
        unsafe { com_slot(obj, 0) };
    let mut out: *mut c_void = std::ptr::null_mut();
    if unsafe { qi(obj, iid, &mut out) } >= 0 { out } else { std::ptr::null_mut() }
}

struct DxgiCapturer {
    device: *mut c_void,
    ctx: *mut c_void,
    dupl: *mut c_void,
    staging: *mut c_void,
    out_rect: Rect,
    staging_w: u32,
    staging_h: u32,
    staging_fmt: u32,
}

impl DxgiCapturer {
    fn new(hwnd: Hwnd) -> Option<DxgiCapturer> {
        let d3d11 = unsafe { LoadLibraryA(c"d3d11.dll".as_ptr()) };
        if d3d11.is_null() {
            return None;
        }
        let proc = unsafe { GetProcAddress(d3d11, c"D3D11CreateDevice".as_ptr() as *const u8) };
        if proc.is_null() {
            return None;
        }
        let create_device: D3d11CreateDeviceFn = unsafe { std::mem::transmute(proc) };

        let mut origin = Point::default();
        let mut client = Rect::default();
        if unsafe { ClientToScreen(hwnd, &mut origin) } == 0
            || unsafe { GetClientRect(hwnd, &mut client) } == 0
        {
            return None;
        }
        let cx = origin.x + (client.right - client.left) / 2;
        let cy = origin.y + (client.bottom - client.top) / 2;

        let mut device: *mut c_void = std::ptr::null_mut();
        let mut ctx: *mut c_void = std::ptr::null_mut();
        let mut level = 0u32;
        let hr = unsafe {
            create_device(
                std::ptr::null_mut(),
                D3D_DRIVER_TYPE_HARDWARE,
                std::ptr::null_mut(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                std::ptr::null(),
                0,
                D3D11_SDK_VERSION,
                &mut device,
                &mut level,
                &mut ctx,
            )
        };
        if hr < 0 || device.is_null() || ctx.is_null() {
            unsafe {
                com_release(ctx);
                com_release(device);
            }
            return None;
        }

        let dxgi_dev = unsafe { com_query(device, &IID_IDXGIDEVICE) };
        if dxgi_dev.is_null() {
            unsafe {
                com_release(ctx);
                com_release(device);
            }
            return None;
        }
        let get_adapter: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> Hresult =
            unsafe { com_slot(dxgi_dev, 7) };
        let mut adapter: *mut c_void = std::ptr::null_mut();
        let hr = unsafe { get_adapter(dxgi_dev, &mut adapter) };
        unsafe { com_release(dxgi_dev) };
        if hr < 0 || adapter.is_null() {
            unsafe {
                com_release(ctx);
                com_release(device);
            }
            return None;
        }

        // Pick the monitor output containing the game window center (fallback: output 0).
        let enum_outputs: unsafe extern "system" fn(*mut c_void, u32, *mut *mut c_void) -> Hresult =
            unsafe { com_slot(adapter, 7) };
        let mut picked: *mut c_void = std::ptr::null_mut();
        let mut picked_rect = Rect::default();
        let mut first: *mut c_void = std::ptr::null_mut();
        let mut first_rect = Rect::default();
        for idx in 0..8u32 {
            let mut output: *mut c_void = std::ptr::null_mut();
            if unsafe { enum_outputs(adapter, idx, &mut output) } < 0 || output.is_null() {
                break;
            }
            let get_desc: unsafe extern "system" fn(*mut c_void, *mut DxgiOutputDesc) -> Hresult =
                unsafe { com_slot(output, 7) };
            let mut desc = DxgiOutputDesc::default();
            if unsafe { get_desc(output, &mut desc) } >= 0 && desc.attached_to_desktop != 0 {
                let r = desc.desktop_coordinates;
                if first.is_null() {
                    first = output;
                    first_rect = r;
                    output = std::ptr::null_mut();
                }
                if cx >= r.left && cx < r.right && cy >= r.top && cy < r.bottom {
                    if !picked.is_null() {
                        unsafe { com_release(picked) };
                    }
                    if output.is_null() {
                        // Match was output 0, which is sitting in `first`.
                        picked = first;
                        first = std::ptr::null_mut();
                    } else {
                        picked = output;
                        output = std::ptr::null_mut();
                    }
                    picked_rect = r;
                    unsafe { com_release(output) };
                    break;
                }
            }
            unsafe { com_release(output) };
        }
        unsafe { com_release(adapter) };
        if picked.is_null() {
            picked = first;
            picked_rect = first_rect;
        } else {
            unsafe { com_release(first) };
        }
        if picked.is_null() {
            unsafe {
                com_release(ctx);
                com_release(device);
            }
            return None;
        }

        let output1 = unsafe { com_query(picked, &IID_IDXGIOUTPUT1) };
        unsafe { com_release(picked) };
        if output1.is_null() {
            unsafe {
                com_release(ctx);
                com_release(device);
            }
            return None;
        }

        let duplicate: unsafe extern "system" fn(*mut c_void, *mut c_void, *mut *mut c_void) -> Hresult =
            unsafe { com_slot(output1, 22) };
        let mut dupl: *mut c_void = std::ptr::null_mut();
        let hr = unsafe { duplicate(output1, device, &mut dupl) };
        unsafe { com_release(output1) };
        if hr < 0 || dupl.is_null() {
            unsafe {
                com_release(ctx);
                com_release(device);
            }
            return None;
        }

        Some(DxgiCapturer {
            device,
            ctx,
            dupl,
            staging: std::ptr::null_mut(),
            out_rect: picked_rect,
            staging_w: 0,
            staging_h: 0,
            staging_fmt: 0,
        })
    }

    fn ensure_staging(&mut self, w: u32, h: u32, fmt: u32) -> bool {
        if !self.staging.is_null()
            && self.staging_w == w
            && self.staging_h == h
            && self.staging_fmt == fmt
        {
            return true;
        }
        unsafe { com_release(self.staging) };
        self.staging = std::ptr::null_mut();
        let desc = D3d11Texture2dDesc {
            width: w,
            height: h,
            mip_levels: 1,
            array_size: 1,
            format: fmt,
            sample_desc: DxgiSampleDesc { count: 1, quality: 0 },
            usage: D3D11_USAGE_STAGING,
            bind_flags: 0,
            cpu_access_flags: D3D11_CPU_ACCESS_READ,
            misc_flags: 0,
        };
        let create_tex: unsafe extern "system" fn(
            *mut c_void,
            *const D3d11Texture2dDesc,
            *const c_void,
            *mut *mut c_void,
        ) -> Hresult = unsafe { com_slot(self.device, 5) };
        let mut tex: *mut c_void = std::ptr::null_mut();
        let hr = unsafe { create_tex(self.device, &desc, std::ptr::null(), &mut tex) };
        if hr < 0 || tex.is_null() {
            return false;
        }
        self.staging = tex;
        self.staging_w = w;
        self.staging_h = h;
        self.staging_fmt = fmt;
        true
    }

    /// Returns `Ok(true)` if a fresh frame was written into `dst`,
    /// `Ok(false)` on wait timeout, or `Err(lost)` on failure.
    #[allow(clippy::too_many_arguments)]
    fn capture_into(
        &mut self,
        win_x: i32,
        win_y: i32,
        win_w: i32,
        win_h: i32,
        dst_w: u32,
        dst_h: u32,
        dst: &mut [u32],
        timeout_ms: u32,
    ) -> Result<bool, bool> {
        let out_w = self.out_rect.right - self.out_rect.left;
        let out_h = self.out_rect.bottom - self.out_rect.top;
        let left = (win_x - self.out_rect.left).clamp(0, out_w);
        let top = (win_y - self.out_rect.top).clamp(0, out_h);
        let right = (win_x + win_w - self.out_rect.left).clamp(0, out_w);
        let bottom = (win_y + win_h - self.out_rect.top).clamp(0, out_h);
        if right - left < 32 || bottom - top < 32 {
            // Window moved off this monitor.
            return Err(true);
        }

        let acquire: unsafe extern "system" fn(
            *mut c_void,
            u32,
            *mut DxgiOutduplFrameInfo,
            *mut *mut c_void,
        ) -> Hresult = unsafe { com_slot(self.dupl, 8) };
        let release_frame: unsafe extern "system" fn(*mut c_void) -> Hresult =
            unsafe { com_slot(self.dupl, 14) };

        let mut info = DxgiOutduplFrameInfo::default();
        let mut resource: *mut c_void = std::ptr::null_mut();
        let hr = unsafe { acquire(self.dupl, timeout_ms, &mut info, &mut resource) };
        if hr == DXGI_ERROR_WAIT_TIMEOUT {
            return Ok(false);
        }
        if hr < 0 || resource.is_null() {
            return Err(hr == DXGI_ERROR_ACCESS_LOST);
        }

        let mut result = Err(false);
        let src_tex = unsafe { com_query(resource, &IID_ID3D11TEXTURE2D) };
        if !src_tex.is_null() {
            let get_desc: unsafe extern "system" fn(*mut c_void, *mut D3d11Texture2dDesc) =
                unsafe { com_slot(src_tex, 10) };
            let mut desc = D3d11Texture2dDesc::default();
            unsafe { get_desc(src_tex, &mut desc) };

            let supported = matches!(
                desc.format,
                DXGI_FORMAT_B8G8R8A8_UNORM
                    | DXGI_FORMAT_B8G8R8A8_UNORM_SRGB
                    | DXGI_FORMAT_R8G8B8A8_UNORM
                    | DXGI_FORMAT_R8G8B8A8_UNORM_SRGB
                    | DXGI_FORMAT_R10G10B10A2_UNORM
            );
            let crop_l = (left as u32).min(desc.width);
            let crop_t = (top as u32).min(desc.height);
            let crop_r = (right as u32).min(desc.width);
            let crop_b = (bottom as u32).min(desc.height);
            let crop_w = crop_r.saturating_sub(crop_l);
            let crop_h = crop_b.saturating_sub(crop_t);

            if supported && crop_w >= 32 && crop_h >= 32 && self.ensure_staging(crop_w, crop_h, desc.format) {
                let copy_region: unsafe extern "system" fn(
                    *mut c_void,
                    *mut c_void,
                    u32,
                    u32,
                    u32,
                    u32,
                    *mut c_void,
                    u32,
                    *const D3d11Box,
                ) = unsafe { com_slot(self.ctx, 46) };
                let src_box = D3d11Box {
                    left: crop_l,
                    top: crop_t,
                    front: 0,
                    right: crop_r,
                    bottom: crop_b,
                    back: 1,
                };
                unsafe { copy_region(self.ctx, self.staging, 0, 0, 0, 0, src_tex, 0, &src_box) };

                let map: unsafe extern "system" fn(
                    *mut c_void,
                    *mut c_void,
                    u32,
                    u32,
                    u32,
                    *mut D3d11MappedSubresource,
                ) -> Hresult = unsafe { com_slot(self.ctx, 14) };
                let unmap: unsafe extern "system" fn(*mut c_void, *mut c_void, u32) =
                    unsafe { com_slot(self.ctx, 15) };
                let mut mapped = D3d11MappedSubresource::default();
                if unsafe { map(self.ctx, self.staging, 0, D3D11_MAP_READ, 0, &mut mapped) } >= 0
                    && !mapped.data.is_null()
                {
                    downscale_mapped(
                        mapped.data as *const u8,
                        mapped.row_pitch as usize,
                        crop_w,
                        crop_h,
                        desc.format,
                        dst_w,
                        dst_h,
                        dst,
                    );
                    unsafe { unmap(self.ctx, self.staging, 0) };
                    result = Ok(true);
                }
            }
            unsafe { com_release(src_tex) };
        }
        unsafe {
            com_release(resource);
            release_frame(self.dupl);
        }
        result
    }
}

impl Drop for DxgiCapturer {
    fn drop(&mut self) {
        unsafe {
            com_release(self.staging);
            com_release(self.dupl);
            com_release(self.ctx);
            com_release(self.device);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn downscale_mapped(
    src_bytes: *const u8,
    row_pitch: usize,
    src_w: u32,
    src_h: u32,
    fmt: u32,
    dst_w: u32,
    dst_h: u32,
    dst: &mut [u32],
) {
    if row_pitch < (src_w as usize) * 4 || dst.len() < (dst_w * dst_h) as usize {
        return;
    }
    let rgba = matches!(fmt, DXGI_FORMAT_R8G8B8A8_UNORM | DXGI_FORMAT_R8G8B8A8_UNORM_SRGB);
    let hdr10 = fmt == DXGI_FORMAT_R10G10B10A2_UNORM;
    let sw = src_w as u64;
    let sh = src_h as u64;
    let dw = dst_w as u64;
    let dh = dst_h as u64;
    for y in 0..dst_h {
        let sy = ((y as u64 * sh) / dh) as usize;
        let row_ptr = unsafe { src_bytes.add(sy * row_pitch) } as *const u32;
        let out_row = &mut dst[(y * dst_w) as usize..((y + 1) * dst_w) as usize];
        for (x, slot) in out_row.iter_mut().enumerate() {
            let sx = ((x as u64 * sw) / dw) as usize;
            let px = unsafe { *row_ptr.add(sx) };
            *slot = if rgba {
                0xFF00_0000 | ((px & 0xFF) << 16) | (px & 0x0000_FF00) | ((px >> 16) & 0xFF)
            } else if hdr10 {
                let r = ((px & 0x3FF) >> 2) & 0xFF;
                let g = (((px >> 10) & 0x3FF) >> 2) & 0xFF;
                let b = (((px >> 20) & 0x3FF) >> 2) & 0xFF;
                0xFF00_0000 | (r << 16) | (g << 8) | b
            } else {
                0xFF00_0000 | (px & 0x00FF_FFFF)
            };
        }
    }
}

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
    Dxgi,
    PrintWindow,
    DesktopBitBlt,
}

pub struct ScreenCapturer {
    width: u32,
    height: u32,
    hwnd: Hwnd,
    backend: Backend,
    dxgi: Option<DxgiCapturer>,
    dxgi_disabled: bool,
    dxgi_lost_count: u32,
    dxgi_has_frame: bool,
    dxgi_timeouts: u32,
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
            backend: Backend::Dxgi,
            dxgi: None,
            dxgi_disabled: false,
            dxgi_lost_count: 0,
            dxgi_has_frame: false,
            dxgi_timeouts: 0,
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
            Backend::Dxgi => "DXGI-GPU",
            Backend::PrintWindow => "PrintWindow",
            Backend::DesktopBitBlt => "Desktop-BitBlt",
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
        self.dxgi_has_frame = false;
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
            self.dxgi = None;
            self.dxgi_has_frame = false;
            self.dxgi_timeouts = 0;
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

        if self.backend == Backend::Dxgi {
            let mut origin = Point::default();
            if unsafe { ClientToScreen(self.hwnd, &mut origin) } == 0 {
                return None;
            }
            if self.dxgi.is_none() && !self.dxgi_disabled {
                match DxgiCapturer::new(self.hwnd) {
                    Some(cap) => self.dxgi = Some(cap),
                    None => {
                        self.dxgi_disabled = true;
                        self.backend = Backend::PrintWindow;
                    }
                }
            }
            if let Some(dxgi) = self.dxgi.as_mut() {
                let timeout = if self.dxgi_has_frame { 0 } else { 33 };
                match dxgi.capture_into(
                    origin.x,
                    origin.y,
                    sw,
                    sh,
                    self.width,
                    self.height,
                    &mut self.scratch,
                    timeout,
                ) {
                    Ok(true) => {
                        self.dxgi_has_frame = true;
                        self.dxgi_lost_count = 0;
                        self.dxgi_timeouts = 0;
                        return Some(&self.scratch);
                    }
                    Ok(false) => {
                        if self.dxgi_has_frame {
                            return Some(&self.scratch);
                        }
                        self.dxgi_timeouts += 1;
                        if self.dxgi_timeouts >= 4 {
                            self.dxgi = None;
                            self.dxgi_disabled = true;
                            self.backend = Backend::PrintWindow;
                        } else {
                            return None;
                        }
                    }
                    Err(lost) => {
                        self.dxgi = None;
                        self.dxgi_has_frame = false;
                        self.dxgi_timeouts = 0;
                        self.dxgi_lost_count += 1;
                        if !lost || self.dxgi_lost_count >= 2 {
                            self.dxgi_disabled = true;
                            self.backend = Backend::PrintWindow;
                        } else {
                            return None;
                        }
                    }
                }
            }
        }

        let captured = match self.backend {
            Backend::Dxgi => false,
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
