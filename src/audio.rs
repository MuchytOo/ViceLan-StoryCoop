//! Windows WASAPI audio capture, playback, and local game-session mute (`#[cfg(windows)]`).
//!
//! * Host capture tries **WASAPI Process Loopback** (Windows 10 20H1+/11) scoped
//!   to `GetCurrentProcessId()` so Discord / voice chat is never captured. Falls
//!   back automatically to default render-endpoint loopback when unavailable.
//! * Client playback opens a dedicated session tagged with
//!   [`VICELAN_AUDIO_SESSION_GUID`] so [`LocalAudioMute`] mutes only GTA VI's
//!   own audio session during cutscenes and never mutes the incoming stream.

use std::ffi::c_void;
use std::sync::atomic::{AtomicI32, AtomicPtr, AtomicU32, Ordering};

use crate::codec::{AUDIO_CHANNELS, AUDIO_SAMPLE_RATE};

type Handle = *mut c_void;
type Hresult = i32;

#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq, Default)]
struct Guid {
    d1: u32,
    d2: u16,
    d3: u16,
    d4: [u8; 8],
}

const fn guid(d1: u32, d2: u16, d3: u16, d4: [u8; 8]) -> Guid {
    Guid { d1, d2, d3, d4 }
}

/// Unique grouping/session GUID for ViceLAN's own cutscene playback stream.
const VICELAN_AUDIO_SESSION_GUID: Guid = guid(
    0x7C4A_29E1,
    0x51D4,
    0x4B82,
    [0x9A, 0x3F, 0x62, 0x1E, 0x80, 0xD7, 0x45, 0x11],
);

const IID_IUNKNOWN: Guid = guid(0x0000_0000, 0x0000, 0x0000, [0xC0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46]);
const IID_IAGILE_OBJECT: Guid = guid(0x94EA_2B94, 0xE9CC, 0x49E0, [0xC0, 0xFF, 0xEE, 0x64, 0xCA, 0x8F, 0x5B, 0x90]);
const IID_IACTIVATE_COMPLETION: Guid = guid(0x41D9_49AB, 0x9862, 0x444A, [0x80, 0xF6, 0xC2, 0x61, 0x33, 0x4D, 0xA5, 0xEB]);
const CLSID_MMDEVICE_ENUMERATOR: Guid = guid(0xBCDE_0395, 0xE52F, 0x467C, [0x8E, 0x3D, 0xC4, 0x57, 0x92, 0x91, 0x69, 0x2E]);
const IID_IMMDEVICE_ENUMERATOR: Guid = guid(0xA956_64D2, 0x9614, 0x4F35, [0xA7, 0x46, 0xDE, 0x8D, 0xB6, 0x36, 0x17, 0xE6]);
const IID_IAUDIO_CLIENT: Guid = guid(0x1CB9_AD4C, 0xDBFA, 0x4C32, [0xB1, 0x78, 0xC2, 0xF5, 0x68, 0xA7, 0x03, 0xB2]);
const IID_IAUDIO_RENDER_CLIENT: Guid = guid(0xF294_ACFC, 0x3146, 0x4483, [0xA7, 0xBF, 0xAD, 0xDC, 0xA7, 0xC2, 0x60, 0xE2]);
const IID_IAUDIO_CAPTURE_CLIENT: Guid = guid(0xC8AD_BD64, 0xE71E, 0x48A0, [0xA4, 0xDE, 0x18, 0x5C, 0x39, 0x5C, 0xD3, 0x17]);
const IID_IAUDIO_SESSION_MANAGER2: Guid = guid(0x77AA_99A0, 0x1BD6, 0x484F, [0x8B, 0xC7, 0x2C, 0x65, 0x4C, 0x9A, 0x9B, 0x6F]);
const IID_IAUDIO_SESSION_CONTROL2: Guid = guid(0xBFB7_FF88, 0x7239, 0x4FC9, [0x8F, 0xA2, 0x07, 0xC9, 0x50, 0xBE, 0x9C, 0x6D]);
const IID_ISIMPLE_AUDIO_VOLUME: Guid = guid(0x87CE_5498, 0x68D6, 0x44E5, [0x92, 0x15, 0x6D, 0xA4, 0x7E, 0xF8, 0x83, 0xD8]);

const S_OK: Hresult = 0;
const E_NOINTERFACE: Hresult = 0x8000_4002u32 as i32;
const COINIT_MULTITHREADED: u32 = 0x0;
const CLSCTX_ALL: u32 = 23;
const E_RENDER: u32 = 0;
const E_CONSOLE: u32 = 0;
const AUDCLNT_SHAREMODE_SHARED: u32 = 0;
const AUDCLNT_STREAMFLAGS_LOOPBACK: u32 = 0x0002_0000;
const AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM: u32 = 0x8000_0000;
const AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY: u32 = 0x0800_0000;
const AUDCLNT_BUFFERFLAGS_SILENT: u32 = 0x2;
const WAVE_FORMAT_PCM: u16 = 1;
const VT_BLOB: u16 = 65;
const AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK: u32 = 1;
const PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE: u32 = 0;

#[repr(C)]
#[derive(Clone, Copy)]
struct WaveFormatEx {
    w_format_tag: u16,
    n_channels: u16,
    n_samples_per_sec: u32,
    n_avg_bytes_per_sec: u32,
    n_block_align: u16,
    w_bits_per_sample: u16,
    cb_size: u16,
}

fn pcm_format() -> WaveFormatEx {
    let ch = u16::from(AUDIO_CHANNELS);
    let bits = 16u16;
    let align = ch * (bits / 8);
    WaveFormatEx {
        w_format_tag: WAVE_FORMAT_PCM,
        n_channels: ch,
        n_samples_per_sec: AUDIO_SAMPLE_RATE,
        n_avg_bytes_per_sec: AUDIO_SAMPLE_RATE * u32::from(align),
        n_block_align: align,
        w_bits_per_sample: bits,
        cb_size: 0,
    }
}

#[repr(C)]
struct AudioClientProcessLoopbackParams {
    target_process_id: u32,
    process_loopback_mode: u32,
}

#[repr(C)]
struct AudioClientActivationParams {
    activation_type: u32,
    process_loopback_params: AudioClientProcessLoopbackParams,
}

#[repr(C)]
struct Blob {
    cb_size: u32,
    p_blob_data: *mut u8,
}

#[repr(C)]
struct PropVariantBlob {
    vt: u16,
    reserved1: u16,
    reserved2: u16,
    reserved3: u16,
    blob: Blob,
}

#[link(name = "ole32")]
unsafe extern "system" {
    fn CoInitializeEx(reserved: *mut c_void, co_init: u32) -> Hresult;
    fn CoUninitialize();
    fn CoCreateInstance(
        rclsid: *const Guid,
        outer: *mut c_void,
        cls_ctx: u32,
        riid: *const Guid,
        ppv: *mut *mut c_void,
    ) -> Hresult;
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetCurrentProcessId() -> u32;
    fn LoadLibraryW(name: *const u16) -> *mut c_void;
    fn GetProcAddress(module: *mut c_void, name: *const u8) -> *mut c_void;
    fn CreateEventW(attrs: *mut c_void, manual_reset: i32, initial: i32, name: *const u16) -> Handle;
    fn SetEvent(handle: Handle) -> i32;
    fn WaitForSingleObject(handle: Handle, ms: u32) -> u32;
    fn CloseHandle(handle: Handle) -> i32;
}

#[inline]
unsafe fn vtbl(obj: *mut c_void) -> *const *const c_void {
    unsafe { *(obj as *const *const *const c_void) }
}

unsafe fn com_query(obj: *mut c_void, iid: *const Guid, out: *mut *mut c_void) -> Hresult {
    type Fn = unsafe extern "system" fn(*mut c_void, *const Guid, *mut *mut c_void) -> Hresult;
    let f: Fn = unsafe { std::mem::transmute(*vtbl(obj).add(0)) };
    unsafe { f(obj, iid, out) }
}

unsafe fn com_release(obj: *mut c_void) {
    if obj.is_null() {
        return;
    }
    type Fn = unsafe extern "system" fn(*mut c_void) -> u32;
    let f: Fn = unsafe { std::mem::transmute(*vtbl(obj).add(2)) };
    let _ = unsafe { f(obj) };
}

unsafe fn enum_default_endpoint(enumerator: *mut c_void, flow: u32, role: u32) -> Result<*mut c_void, Hresult> {
    type Fn = unsafe extern "system" fn(*mut c_void, u32, u32, *mut *mut c_void) -> Hresult;
    let f: Fn = unsafe { std::mem::transmute(*vtbl(enumerator).add(4)) };
    let mut dev = std::ptr::null_mut();
    let hr = unsafe { f(enumerator, flow, role, &mut dev) };
    if hr == S_OK && !dev.is_null() { Ok(dev) } else { Err(hr) }
}

unsafe fn device_activate(device: *mut c_void, iid: *const Guid) -> Result<*mut c_void, Hresult> {
    type Fn = unsafe extern "system" fn(*mut c_void, *const Guid, u32, *mut c_void, *mut *mut c_void) -> Hresult;
    let f: Fn = unsafe { std::mem::transmute(*vtbl(device).add(3)) };
    let mut out = std::ptr::null_mut();
    let hr = unsafe { f(device, iid, CLSCTX_ALL, std::ptr::null_mut(), &mut out) };
    if hr == S_OK && !out.is_null() { Ok(out) } else { Err(hr) }
}

unsafe fn ac_initialize(
    client: *mut c_void,
    mode: u32,
    flags: u32,
    buf_duration: i64,
    periodicity: i64,
    fmt: *const WaveFormatEx,
    session_guid: *const Guid,
) -> Hresult {
    type Fn = unsafe extern "system" fn(*mut c_void, u32, u32, i64, i64, *const WaveFormatEx, *const Guid) -> Hresult;
    let f: Fn = unsafe { std::mem::transmute(*vtbl(client).add(3)) };
    unsafe { f(client, mode, flags, buf_duration, periodicity, fmt, session_guid) }
}

unsafe fn ac_buffer_size(client: *mut c_void) -> Result<u32, Hresult> {
    type Fn = unsafe extern "system" fn(*mut c_void, *mut u32) -> Hresult;
    let f: Fn = unsafe { std::mem::transmute(*vtbl(client).add(4)) };
    let mut frames = 0u32;
    let hr = unsafe { f(client, &mut frames) };
    if hr == S_OK { Ok(frames) } else { Err(hr) }
}

unsafe fn ac_padding(client: *mut c_void) -> Result<u32, Hresult> {
    type Fn = unsafe extern "system" fn(*mut c_void, *mut u32) -> Hresult;
    let f: Fn = unsafe { std::mem::transmute(*vtbl(client).add(6)) };
    let mut pad = 0u32;
    let hr = unsafe { f(client, &mut pad) };
    if hr == S_OK { Ok(pad) } else { Err(hr) }
}

unsafe fn ac_start(client: *mut c_void) -> Hresult {
    type Fn = unsafe extern "system" fn(*mut c_void) -> Hresult;
    let f: Fn = unsafe { std::mem::transmute(*vtbl(client).add(10)) };
    unsafe { f(client) }
}

unsafe fn ac_stop(client: *mut c_void) -> Hresult {
    type Fn = unsafe extern "system" fn(*mut c_void) -> Hresult;
    let f: Fn = unsafe { std::mem::transmute(*vtbl(client).add(11)) };
    unsafe { f(client) }
}

unsafe fn ac_get_service(client: *mut c_void, iid: *const Guid) -> Result<*mut c_void, Hresult> {
    type Fn = unsafe extern "system" fn(*mut c_void, *const Guid, *mut *mut c_void) -> Hresult;
    let f: Fn = unsafe { std::mem::transmute(*vtbl(client).add(14)) };
    let mut out = std::ptr::null_mut();
    let hr = unsafe { f(client, iid, &mut out) };
    if hr == S_OK && !out.is_null() { Ok(out) } else { Err(hr) }
}

unsafe fn cap_next_packet_size(cap: *mut c_void) -> Result<u32, Hresult> {
    type Fn = unsafe extern "system" fn(*mut c_void, *mut u32) -> Hresult;
    let f: Fn = unsafe { std::mem::transmute(*vtbl(cap).add(5)) };
    let mut frames = 0u32;
    let hr = unsafe { f(cap, &mut frames) };
    if hr == S_OK { Ok(frames) } else { Err(hr) }
}

unsafe fn cap_get_buffer(cap: *mut c_void) -> Result<(*mut u8, u32, u32), Hresult> {
    type Fn = unsafe extern "system" fn(*mut c_void, *mut *mut u8, *mut u32, *mut u32, *mut u64, *mut u64) -> Hresult;
    let f: Fn = unsafe { std::mem::transmute(*vtbl(cap).add(3)) };
    let mut data = std::ptr::null_mut();
    let mut frames = 0u32;
    let mut flags = 0u32;
    let hr = unsafe { f(cap, &mut data, &mut frames, &mut flags, std::ptr::null_mut(), std::ptr::null_mut()) };
    if hr == S_OK { Ok((data, frames, flags)) } else { Err(hr) }
}

unsafe fn cap_release_buffer(cap: *mut c_void, frames: u32) {
    type Fn = unsafe extern "system" fn(*mut c_void, u32) -> Hresult;
    let f: Fn = unsafe { std::mem::transmute(*vtbl(cap).add(4)) };
    let _ = unsafe { f(cap, frames) };
}

unsafe fn ren_get_buffer(ren: *mut c_void, frames: u32) -> Result<*mut u8, Hresult> {
    type Fn = unsafe extern "system" fn(*mut c_void, u32, *mut *mut u8) -> Hresult;
    let f: Fn = unsafe { std::mem::transmute(*vtbl(ren).add(3)) };
    let mut data = std::ptr::null_mut();
    let hr = unsafe { f(ren, frames, &mut data) };
    if hr == S_OK && !data.is_null() { Ok(data) } else { Err(hr) }
}

unsafe fn ren_release_buffer(ren: *mut c_void, frames: u32, flags: u32) {
    type Fn = unsafe extern "system" fn(*mut c_void, u32, u32) -> Hresult;
    let f: Fn = unsafe { std::mem::transmute(*vtbl(ren).add(4)) };
    let _ = unsafe { f(ren, frames, flags) };
}

unsafe fn op_get_activate_result(op: *mut c_void) -> Result<(Hresult, *mut c_void), Hresult> {
    type Fn = unsafe extern "system" fn(*mut c_void, *mut Hresult, *mut *mut c_void) -> Hresult;
    let f: Fn = unsafe { std::mem::transmute(*vtbl(op).add(3)) };
    let mut inner_hr = 0i32;
    let mut unk = std::ptr::null_mut();
    let hr = unsafe { f(op, &mut inner_hr, &mut unk) };
    if hr == S_OK { Ok((inner_hr, unk)) } else { Err(hr) }
}

// ---- Completion handler for ActivateAudioInterfaceAsync --------------------

#[repr(C)]
struct CompletionVtbl {
    query_interface: unsafe extern "system" fn(*mut CompletionHandler, *const Guid, *mut *mut c_void) -> Hresult,
    add_ref: unsafe extern "system" fn(*mut CompletionHandler) -> u32,
    release: unsafe extern "system" fn(*mut CompletionHandler) -> u32,
    activate_completed: unsafe extern "system" fn(*mut CompletionHandler, *mut c_void) -> Hresult,
}

#[repr(C)]
struct CompletionHandler {
    vtbl: *const CompletionVtbl,
    refs: AtomicU32,
    event: Handle,
    hr: AtomicI32,
    client: AtomicPtr<c_void>,
}

impl Drop for CompletionHandler {
    fn drop(&mut self) {
        if !self.event.is_null() {
            unsafe { CloseHandle(self.event) };
            self.event = std::ptr::null_mut();
        }
    }
}

static COMPLETION_VTBL: CompletionVtbl = CompletionVtbl {
    query_interface: ch_qi,
    add_ref: ch_add_ref,
    release: ch_release,
    activate_completed: ch_completed,
};

unsafe extern "system" fn ch_qi(this: *mut CompletionHandler, iid: *const Guid, out: *mut *mut c_void) -> Hresult {
    if out.is_null() || iid.is_null() {
        return E_NOINTERFACE;
    }
    let want = unsafe { *iid };
    if want == IID_IUNKNOWN || want == IID_IACTIVATE_COMPLETION || want == IID_IAGILE_OBJECT {
        unsafe { *out = this as *mut c_void };
        unsafe { ch_add_ref(this) };
        S_OK
    } else {
        unsafe { *out = std::ptr::null_mut() };
        E_NOINTERFACE
    }
}

unsafe extern "system" fn ch_add_ref(this: *mut CompletionHandler) -> u32 {
    unsafe { (*this).refs.fetch_add(1, Ordering::Relaxed) + 1 }
}

unsafe extern "system" fn ch_release(this: *mut CompletionHandler) -> u32 {
    let prev = unsafe { (*this).refs.fetch_sub(1, Ordering::Release) };
    if prev == 1 {
        std::sync::atomic::fence(Ordering::Acquire);
        unsafe { drop(Box::from_raw(this)) };
    }
    prev - 1
}

unsafe extern "system" fn ch_completed(this: *mut CompletionHandler, op: *mut c_void) -> Hresult {
    let me = unsafe { &*this };
    match unsafe { op_get_activate_result(op) } {
        Ok((inner_hr, unk)) => {
            if inner_hr == S_OK && !unk.is_null() {
                let mut ac = std::ptr::null_mut();
                let qhr = unsafe { com_query(unk, &IID_IAUDIO_CLIENT, &mut ac) };
                unsafe { com_release(unk) };
                if qhr == S_OK && !ac.is_null() {
                    me.client.store(ac, Ordering::Release);
                    me.hr.store(S_OK, Ordering::Release);
                } else {
                    me.hr.store(qhr, Ordering::Release);
                }
            } else {
                me.hr.store(inner_hr, Ordering::Release);
            }
        }
        Err(hr) => me.hr.store(hr, Ordering::Release),
    }
    unsafe { SetEvent(me.event) };
    S_OK
}

struct ComGuard {
    init: bool,
}

impl ComGuard {
    fn new() -> ComGuard {
        let hr = unsafe { CoInitializeEx(std::ptr::null_mut(), COINIT_MULTITHREADED) };
        ComGuard { init: hr == S_OK || hr == 1 }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.init {
            unsafe { CoUninitialize() };
        }
    }
}

fn activate_process_loopback() -> Result<*mut c_void, String> {
    type FnActivate = unsafe extern "system" fn(
        *const u16,
        *const Guid,
        *const PropVariantBlob,
        *mut c_void,
        *mut *mut c_void,
    ) -> Hresult;

    let dll: Vec<u16> = "mmdevapi.dll".encode_utf16().chain(Some(0)).collect();
    let module = unsafe { LoadLibraryW(dll.as_ptr()) };
    if module.is_null() {
        return Err("mmdevapi.dll missing".into());
    }
    let sym = unsafe { GetProcAddress(module, b"ActivateAudioInterfaceAsync\0".as_ptr()) };
    if sym.is_null() {
        return Err("ActivateAudioInterfaceAsync unavailable".into());
    }
    let activate: FnActivate = unsafe { std::mem::transmute(sym) };

    let event = unsafe { CreateEventW(std::ptr::null_mut(), 1, 0, std::ptr::null()) };
    if event.is_null() {
        return Err("CreateEventW failed".into());
    }
    let handler = Box::into_raw(Box::new(CompletionHandler {
        vtbl: &COMPLETION_VTBL,
        refs: AtomicU32::new(1),
        event,
        hr: AtomicI32::new(-1),
        client: AtomicPtr::new(std::ptr::null_mut()),
    }));

    let mut params = AudioClientActivationParams {
        activation_type: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
        process_loopback_params: AudioClientProcessLoopbackParams {
            target_process_id: unsafe { GetCurrentProcessId() },
            process_loopback_mode: PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE,
        },
    };
    let pv = PropVariantBlob {
        vt: VT_BLOB,
        reserved1: 0,
        reserved2: 0,
        reserved3: 0,
        blob: Blob {
            cb_size: std::mem::size_of::<AudioClientActivationParams>() as u32,
            p_blob_data: (&mut params as *mut AudioClientActivationParams) as *mut u8,
        },
    };
    let device_id: Vec<u16> = "VAD\\Process_Loopback".encode_utf16().chain(Some(0)).collect();
    let mut op = std::ptr::null_mut();
    let hr = unsafe { activate(device_id.as_ptr(), &IID_IAUDIO_CLIENT, &pv, handler as *mut c_void, &mut op) };
    if hr != S_OK {
        unsafe { ch_release(handler) };
        return Err(format!("ActivateAudioInterfaceAsync failed: 0x{hr:08X}"));
    }

    let wait = unsafe { WaitForSingleObject(event, 2000) };
    if !op.is_null() {
        unsafe { com_release(op) };
    }
    let (res_hr, client) = unsafe {
        let r = (*handler).hr.load(Ordering::Acquire);
        let c = (*handler).client.swap(std::ptr::null_mut(), Ordering::AcqRel);
        ch_release(handler);
        (r, c)
    };
    if wait != 0 || res_hr != S_OK || client.is_null() {
        if !client.is_null() {
            unsafe { com_release(client) };
        }
        return Err(format!("process loopback activation failed (wait={wait}, hr=0x{res_hr:08X})"));
    }
    Ok(client)
}

fn open_default_device(flow: u32) -> Result<*mut c_void, String> {
    let mut enumerator = std::ptr::null_mut();
    let hr = unsafe {
        CoCreateInstance(
            &CLSID_MMDEVICE_ENUMERATOR,
            std::ptr::null_mut(),
            CLSCTX_ALL,
            &IID_IMMDEVICE_ENUMERATOR,
            &mut enumerator,
        )
    };
    if hr != S_OK || enumerator.is_null() {
        return Err(format!("IMMDeviceEnumerator failed: 0x{hr:08X}"));
    }
    let dev_res = unsafe { enum_default_endpoint(enumerator, flow, E_CONSOLE) };
    unsafe { com_release(enumerator) };
    dev_res.map_err(|e| format!("GetDefaultAudioEndpoint failed: 0x{e:08X}"))
}

fn open_default_client(flow: u32) -> Result<*mut c_void, String> {
    let device = open_default_device(flow)?;
    let ac_res = unsafe { device_activate(device, &IID_IAUDIO_CLIENT) };
    unsafe { com_release(device) };
    ac_res.map_err(|e| format!("IMMDevice::Activate failed: 0x{e:08X}"))
}

// ---- Host Audio Capturer ---------------------------------------------------

pub struct AudioCapturer {
    _com: ComGuard,
    client: *mut c_void,
    capture: *mut c_void,
    mode: &'static str,
}

unsafe impl Send for AudioCapturer {}

impl AudioCapturer {
    pub fn new() -> Result<AudioCapturer, String> {
        let com = ComGuard::new();
        let fmt = pcm_format();

        // Try echo-free process loopback first (never captures Discord).
        let (client, mode) = match activate_process_loopback() {
            Ok(c) => {
                // Note: GetMixFormat returns E_NOTIMPL on process loopback, and
                // process loopback rejects AUTOCONVERTPCM with E_INVALIDARG.
                let hr = unsafe {
                    ac_initialize(
                        c,
                        AUDCLNT_SHAREMODE_SHARED,
                        AUDCLNT_STREAMFLAGS_LOOPBACK,
                        200_000, // 20 ms
                        0,
                        &fmt,
                        std::ptr::null(),
                    )
                };
                if hr == S_OK {
                    (c, "process-loopback")
                } else {
                    unsafe { com_release(c) };
                    let fallback = open_default_client(E_RENDER)?;
                    (fallback, "system-loopback")
                }
            }
            Err(_) => {
                let fallback = open_default_client(E_RENDER)?;
                (fallback, "system-loopback")
            }
        };

        if mode == "system-loopback" {
            let hr = unsafe {
                ac_initialize(
                    client,
                    AUDCLNT_SHAREMODE_SHARED,
                    AUDCLNT_STREAMFLAGS_LOOPBACK
                        | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
                        | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
                    500_000, // 50 ms
                    0,
                    &fmt,
                    std::ptr::null(),
                )
            };
            if hr != S_OK {
                unsafe { com_release(client) };
                return Err(format!("loopback IAudioClient::Initialize failed: 0x{hr:08X}"));
            }
        }

        let capture = match unsafe { ac_get_service(client, &IID_IAUDIO_CAPTURE_CLIENT) } {
            Ok(cap) => cap,
            Err(hr) => {
                unsafe { com_release(client) };
                return Err(format!("IAudioCaptureClient unavailable: 0x{hr:08X}"));
            }
        };
        let hr = unsafe { ac_start(client) };
        if hr != S_OK {
            unsafe { com_release(capture) };
            unsafe { com_release(client) };
            return Err(format!("capture IAudioClient::Start failed: 0x{hr:08X}"));
        }
        Ok(AudioCapturer { _com: com, client, capture, mode })
    }

    pub fn mode_name(&self) -> &'static str {
        self.mode
    }

    /// Drains all queued capture packets as interleaved stereo 16-bit PCM frames.
    pub fn read_pcm(&mut self, out: &mut Vec<i16>) -> Result<usize, String> {
        let ch = usize::from(AUDIO_CHANNELS);
        let mut total_frames = 0usize;
        loop {
            let next = unsafe { cap_next_packet_size(self.capture) }
                .map_err(|e| format!("GetNextPacketSize failed: 0x{e:08X}"))?;
            if next == 0 {
                break;
            }
            let (ptr, frames, flags) = unsafe { cap_get_buffer(self.capture) }
                .map_err(|e| format!("capture GetBuffer failed: 0x{e:08X}"))?;
            let samples = frames as usize * ch;
            if flags & AUDCLNT_BUFFERFLAGS_SILENT != 0 || ptr.is_null() {
                out.resize(out.len() + samples, 0);
            } else {
                let bytes = unsafe { std::slice::from_raw_parts(ptr, samples * 2) };
                for pair in bytes.chunks_exact(2) {
                    out.push(i16::from_le_bytes([pair[0], pair[1]]));
                }
            }
            unsafe { cap_release_buffer(self.capture, frames) };
            total_frames += frames as usize;
        }
        Ok(total_frames)
    }
}

impl Drop for AudioCapturer {
    fn drop(&mut self) {
        if !self.client.is_null() {
            unsafe { ac_stop(self.client) };
        }
        unsafe { com_release(self.capture) };
        unsafe { com_release(self.client) };
    }
}

// ---- Client Audio Player ---------------------------------------------------

pub struct AudioPlayer {
    _com: ComGuard,
    client: *mut c_void,
    render: *mut c_void,
    buffer_frames: u32,
}

unsafe impl Send for AudioPlayer {}

impl AudioPlayer {
    pub fn new() -> Result<AudioPlayer, String> {
        let com = ComGuard::new();
        let client = open_default_client(E_RENDER)?;
        let fmt = pcm_format();
        let hr = unsafe {
            ac_initialize(
                client,
                AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
                1_000_000, // 100 ms ring
                0,
                &fmt,
                &VICELAN_AUDIO_SESSION_GUID,
            )
        };
        if hr != S_OK {
            unsafe { com_release(client) };
            return Err(format!("render IAudioClient::Initialize failed: 0x{hr:08X}"));
        }
        let buffer_frames = unsafe { ac_buffer_size(client) }.unwrap_or(4800);
        let render = match unsafe { ac_get_service(client, &IID_IAUDIO_RENDER_CLIENT) } {
            Ok(r) => r,
            Err(e) => {
                unsafe { com_release(client) };
                return Err(format!("IAudioRenderClient unavailable: 0x{e:08X}"));
            }
        };
        let hr = unsafe { ac_start(client) };
        if hr != S_OK {
            unsafe { com_release(render) };
            unsafe { com_release(client) };
            return Err(format!("render IAudioClient::Start failed: 0x{hr:08X}"));
        }
        Ok(AudioPlayer { _com: com, client, render, buffer_frames })
    }

    /// Writes interleaved stereo 16-bit PCM frames, dropping excess if behind.
    pub fn write_pcm(&mut self, pcm: &[i16]) -> Result<(), String> {
        let ch = usize::from(AUDIO_CHANNELS);
        let in_frames = (pcm.len() / ch) as u32;
        if in_frames == 0 {
            return Ok(());
        }
        let pad = unsafe { ac_padding(self.client) }
            .map_err(|e| format!("GetCurrentPadding failed: 0x{e:08X}"))?;
        let avail = self.buffer_frames.saturating_sub(pad);
        if avail == 0 {
            return Ok(());
        }
        let to_write = in_frames.min(avail);
        let dst = unsafe { ren_get_buffer(self.render, to_write) }
            .map_err(|e| format!("render GetBuffer failed: 0x{e:08X}"))?;
        let sample_count = to_write as usize * ch;
        unsafe {
            std::ptr::copy_nonoverlapping(pcm.as_ptr() as *const u8, dst, sample_count * 2);
            ren_release_buffer(self.render, to_write, 0);
        }
        Ok(())
    }
}

impl Drop for AudioPlayer {
    fn drop(&mut self) {
        if !self.client.is_null() {
            unsafe { ac_stop(self.client) };
        }
        unsafe { com_release(self.render) };
        unsafe { com_release(self.client) };
    }
}

// ---- Client Local Game Audio Mute ------------------------------------------

pub struct LocalAudioMute {
    _com: ComGuard,
    muted: bool,
}

unsafe impl Send for LocalAudioMute {}

impl LocalAudioMute {
    pub fn new() -> LocalAudioMute {
        LocalAudioMute { _com: ComGuard::new(), muted: false }
    }

    #[allow(dead_code)]
    pub fn is_muted(&self) -> bool {
        self.muted
    }

    pub fn set_muted(&mut self, mute: bool) {
        if self.muted == mute {
            return;
        }
        self.apply_process_mute(mute);
        self.muted = mute;
    }

    fn apply_process_mute(&self, mute: bool) {
        let my_pid = unsafe { GetCurrentProcessId() };
        let Ok(device) = open_default_device(E_RENDER) else { return };
        let mgr_res = unsafe { device_activate(device, &IID_IAUDIO_SESSION_MANAGER2) };
        unsafe { com_release(device) };
        let Ok(mgr) = mgr_res else { return };

        type FnGetEnum = unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> Hresult;
        type FnGetCount = unsafe extern "system" fn(*mut c_void, *mut i32) -> Hresult;
        type FnGetSession = unsafe extern "system" fn(*mut c_void, i32, *mut *mut c_void) -> Hresult;
        type FnGetGrouping = unsafe extern "system" fn(*mut c_void, *mut Guid) -> Hresult;
        type FnGetPid = unsafe extern "system" fn(*mut c_void, *mut u32) -> Hresult;
        type FnSetMute = unsafe extern "system" fn(*mut c_void, i32, *const Guid) -> Hresult;

        let get_enum: FnGetEnum = unsafe { std::mem::transmute(*vtbl(mgr).add(5)) };
        let mut session_enum = std::ptr::null_mut();
        if unsafe { get_enum(mgr, &mut session_enum) } == S_OK && !session_enum.is_null() {
            let get_count: FnGetCount = unsafe { std::mem::transmute(*vtbl(session_enum).add(3)) };
            let get_session: FnGetSession = unsafe { std::mem::transmute(*vtbl(session_enum).add(4)) };
            let mut count = 0i32;
            if unsafe { get_count(session_enum, &mut count) } == S_OK {
                for i in 0..count {
                    let mut ctrl = std::ptr::null_mut();
                    if unsafe { get_session(session_enum, i, &mut ctrl) } != S_OK || ctrl.is_null() {
                        continue;
                    }
                    let mut ctrl2 = std::ptr::null_mut();
                    if unsafe { com_query(ctrl, &IID_IAUDIO_SESSION_CONTROL2, &mut ctrl2) } == S_OK && !ctrl2.is_null() {
                        let get_pid: FnGetPid = unsafe { std::mem::transmute(*vtbl(ctrl2).add(14)) };
                        let get_group: FnGetGrouping = unsafe { std::mem::transmute(*vtbl(ctrl2).add(8)) };
                        let mut pid = 0u32;
                        let mut group = Guid::default();
                        let ok_pid = unsafe { get_pid(ctrl2, &mut pid) } == S_OK;
                        let _ = unsafe { get_group(ctrl2, &mut group) };
                        if ok_pid && pid == my_pid && group != VICELAN_AUDIO_SESSION_GUID {
                            let mut vol = std::ptr::null_mut();
                            if unsafe { com_query(ctrl, &IID_ISIMPLE_AUDIO_VOLUME, &mut vol) } == S_OK && !vol.is_null() {
                                let set_mute: FnSetMute = unsafe { std::mem::transmute(*vtbl(vol).add(5)) };
                                let _ = unsafe { set_mute(vol, i32::from(mute), std::ptr::null()) };
                                unsafe { com_release(vol) };
                            }
                        }
                        unsafe { com_release(ctrl2) };
                    }
                    unsafe { com_release(ctrl) };
                }
            }
            unsafe { com_release(session_enum) };
        }
        unsafe { com_release(mgr) };
    }
}

impl Drop for LocalAudioMute {
    fn drop(&mut self) {
        if self.muted {
            self.apply_process_mute(false);
            self.muted = false;
        }
    }
}
