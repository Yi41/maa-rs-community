use std::cell::Cell;
use std::ffi::c_void;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use super::apply_capture_strategy_outcome;

use maa_types::error::{MaaCode, MaaError};
use maa_types::frame::Frame;
use serde_json::json;
use windows_sys::core::BOOL;
use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_ACCESS_DENIED, HANDLE, HWND, LPARAM, POINT, RECT, WPARAM,
};
use windows_sys::Win32::Graphics::Gdi::{
    BitBlt, ClientToScreen, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC,
    ReleaseDC, SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HBITMAP, HDC,
    HGDIOBJ, SRCCOPY,
};
use windows_sys::Win32::Security::{
    GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY,
};
use windows_sys::Win32::Storage::Xps::PrintWindow;
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentProcessId, OpenProcess, OpenProcessToken,
    PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYEVENTF_KEYUP,
    MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MOVE,
    MOUSEEVENTF_VIRTUALDESK, MOUSEINPUT,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    EnumChildWindows, EnumWindows, GetClientRect, GetForegroundWindow, GetSystemMetrics,
    GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId, IsHungAppWindow, IsIconic,
    IsWindow, IsWindowVisible, PostMessageW, SendMessageTimeoutW, SMTO_ABORTIFHUNG, SMTO_BLOCK,
    SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, WM_KEYDOWN,
    WM_KEYUP, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_NULL,
};

use super::{
    bgra_top_down_to_rgba, crop_rgba_subrect, evaluate_uipi_elevation, interpolate_drag_steps,
    map_key_to_vk, normalize_virtual_desktop_point, pack_win32_client_lparam,
    select_embedded_render_child, select_window, uipi_mismatch_message, UipiElevationStatus,
    VirtualDesktopBounds, Win32CaptureStrategy, Win32ChildCandidate, Win32WindowCandidate,
    Win32WindowSelector,
};

const MK_LBUTTON_WPARAM: WPARAM = 0x0001;
const WM_KEYUP_LPARAM: LPARAM = 0xC000_0001u32 as isize;
use crate::pc_window::{
    is_frame_all_black, MappedPcPoint, PcClientRect, PcInputMode, PcWindowBackend, PcWindowMetrics,
};
use crate::surface::{
    InputDispatchResult, SurfaceTarget, WindowFocus, WindowState, WindowVisibility,
};

/// `PW_CLIENTONLY` (Win32 `WinUser.h`): copy only the client area (excludes OS titlebar & borders).
const PW_CLIENTONLY: u32 = 0x0000_0001;
/// `PW_RENDERFULLCONTENT` (Windows 8.1+): asks DWM to render hardware-accelerated content.
const PW_RENDERFULLCONTENT: u32 = 0x0000_0002;
/// Combined flags for client-sized DIB capture so non-client OS chrome never shifts or clips frames.
const PW_CLIENT_FULL_CONTENT: u32 = PW_CLIENTONLY | PW_RENDERFULLCONTENT;
/// Maximum time spent probing a target window's message loop before skipping `PrintWindow`.
const PRINT_WINDOW_PREFLIGHT_TIMEOUT_MS: u32 = 300;

struct WindowDcGuard {
    hwnd: HWND,
    hdc: HDC,
}
impl Drop for WindowDcGuard {
    fn drop(&mut self) {
        if !self.hdc.is_null() {
            unsafe {
                ReleaseDC(self.hwnd, self.hdc);
            }
        }
    }
}

/// Reusable top-down 32-bit DIB capture surface cached by `(width, height)` inside
/// `Win32WindowBackend` to avoid per-frame GDI DC/bitmap allocation churn.
struct CachedDibBuffer {
    mem_dc: HDC,
    bmp: HBITMAP,
    old_bmp: HGDIOBJ,
    bits: *mut c_void,
    width: u32,
    height: u32,
    byte_len: usize,
}

// SAFETY: `CachedDibBuffer` is exclusively owned behind a `Mutex` inside `Win32WindowBackend`,
// never shared concurrently across threads, and its GDI handles are freed on `Drop`.
unsafe impl Send for CachedDibBuffer {}

impl CachedDibBuffer {
    fn new(window_dc: HDC, width: u32, height: u32) -> Result<Self, MaaError> {
        let byte_len = (width as usize)
            .checked_mul(height as usize)
            .and_then(|px| px.checked_mul(4))
            .ok_or_else(|| MaaError::new(MaaCode::DeviceError, "capture buffer overflow"))?;

        let mem_dc = unsafe { CreateCompatibleDC(window_dc) };
        if mem_dc.is_null() {
            return Err(MaaError::new(
                MaaCode::DeviceError,
                "Win32 CreateCompatibleDC returned null",
            ));
        }
        // Wrap `mem_dc` in RAII `Self` immediately so any subsequent error path automatically
        // releases `bmp` (if created) and `mem_dc` via `Drop`.
        let mut dib = Self {
            mem_dc,
            bmp: null_mut(),
            old_bmp: null_mut(),
            bits: null_mut(),
            width,
            height,
            byte_len,
        };

        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width as i32,
                biHeight: -(height as i32), // top-down DIB
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                biSizeImage: 0,
                biXPelsPerMeter: 0,
                biYPelsPerMeter: 0,
                biClrUsed: 0,
                biClrImportant: 0,
            },
            bmiColors: [Default::default()],
        };

        let mut bits: *mut c_void = null_mut();
        let bmp =
            unsafe { CreateDIBSection(dib.mem_dc, &bmi, DIB_RGB_COLORS, &mut bits, null_mut(), 0) };
        dib.bmp = bmp;
        if dib.bmp.is_null() || bits.is_null() {
            return Err(MaaError::new(
                MaaCode::DeviceError,
                "Win32 CreateDIBSection failed",
            ));
        }
        dib.bits = bits;

        let old_bmp = unsafe { SelectObject(dib.mem_dc, dib.bmp as HGDIOBJ) };
        if super::is_invalid_gdi_handle_addr(old_bmp as usize) {
            return Err(MaaError::new(
                MaaCode::DeviceError,
                "Win32 SelectObject failed for DIB bitmap",
            ));
        }
        dib.old_bmp = old_bmp;
        Ok(dib)
    }

    fn as_slice(&self) -> &[u8] {
        unsafe { std::slice::from_raw_parts(self.bits as *const u8, self.byte_len) }
    }
}

impl Drop for CachedDibBuffer {
    fn drop(&mut self) {
        unsafe {
            if !super::is_invalid_gdi_handle_addr(self.old_bmp as usize) && !self.mem_dc.is_null() {
                SelectObject(self.mem_dc, self.old_bmp);
            }
            if !self.bmp.is_null() {
                DeleteObject(self.bmp as HGDIOBJ);
            }
            if !self.mem_dc.is_null() {
                DeleteDC(self.mem_dc);
            }
        }
    }
}

struct OwnedHandle(HANDLE);
impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
}

fn query_process_elevation(process: HANDLE) -> Result<bool, u32> {
    let mut token: HANDLE = null_mut();
    let ok = unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) };
    if ok == 0 || token.is_null() {
        return Err(unsafe { GetLastError() });
    }
    let _token_guard = OwnedHandle(token);
    let mut elevation = TOKEN_ELEVATION { TokenIsElevated: 0 };
    let mut returned: u32 = 0;
    let info_ok = unsafe {
        GetTokenInformation(
            token,
            TokenElevation,
            (&mut elevation as *mut TOKEN_ELEVATION).cast::<c_void>(),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut returned,
        )
    };
    if info_ok == 0 {
        return Err(unsafe { GetLastError() });
    }
    Ok(elevation.TokenIsElevated != 0)
}

fn check_hwnd_uipi_status(hwnd: HWND) -> UipiElevationStatus {
    let self_elevated = match query_process_elevation(unsafe { GetCurrentProcess() }) {
        Ok(v) => v,
        Err(_) => return UipiElevationStatus::Unknown,
    };
    if self_elevated {
        return UipiElevationStatus::Compatible;
    }
    let mut target_pid: u32 = 0;
    unsafe {
        GetWindowThreadProcessId(hwnd, &mut target_pid);
    }
    if target_pid == 0 {
        return UipiElevationStatus::Unknown;
    }
    if target_pid == unsafe { GetCurrentProcessId() } {
        return UipiElevationStatus::Compatible;
    }
    let target_proc = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, target_pid) };
    if target_proc.is_null() {
        let err = unsafe { GetLastError() };
        return evaluate_uipi_elevation(false, None, err == ERROR_ACCESS_DENIED);
    }
    let _proc_guard = OwnedHandle(target_proc);
    match query_process_elevation(target_proc) {
        Ok(elev) => evaluate_uipi_elevation(false, Some(elev), false),
        Err(err) => evaluate_uipi_elevation(false, None, err == ERROR_ACCESS_DENIED),
    }
}

fn ensure_uipi_compatible(hwnd: HWND, mode: PcInputMode) -> Result<(), InputDispatchResult> {
    if check_hwnd_uipi_status(hwnd) == UipiElevationStatus::TargetElevatedMismatch {
        return Err(InputDispatchResult::permission_denied(
            uipi_mismatch_message(mode),
        ));
    }
    Ok(())
}

fn post_msg(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> Result<(), String> {
    let ok = unsafe { PostMessageW(hwnd, msg, wparam, lparam) };
    if ok == 0 {
        Err(format!(
            "Win32 PostMessageW(0x{msg:x}) failed (possibly blocked by UIPI/UAC or invalid window)"
        ))
    } else {
        Ok(())
    }
}

fn read_window_title(hwnd: HWND) -> String {
    unsafe {
        let len = GetWindowTextLengthW(hwnd);
        if len <= 0 {
            return String::new();
        }
        let mut buf = vec![0u16; (len as usize) + 1];
        let copied = GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32);
        if copied <= 0 {
            return String::new();
        }
        String::from_utf16_lossy(&buf[..copied as usize])
    }
}

/// Read a title on capture/metrics hot paths without risking a synchronous `GetWindowTextW`
/// (`WM_GETTEXT`) block when the target window is currently hung.
fn read_window_title_if_responsive(hwnd: HWND) -> Option<String> {
    if unsafe { IsHungAppWindow(hwnd) } != 0 {
        None
    } else {
        Some(read_window_title(hwnd))
    }
}

/// Fast preflight before `PrintWindow`: reject hung windows immediately, then bound the
/// message-loop responsiveness probe with `SendMessageTimeoutW` to avoid wedging the daemon.
fn is_window_responsive(hwnd: HWND, timeout_ms: u32) -> bool {
    if unsafe { IsHungAppWindow(hwnd) } != 0 {
        return false;
    }
    let mut result: usize = 0;
    unsafe {
        SendMessageTimeoutW(
            hwnd,
            WM_NULL,
            0,
            0,
            SMTO_ABORTIFHUNG | SMTO_BLOCK,
            timeout_ms,
            &mut result,
        ) != 0
    }
}

fn read_client_size(hwnd: HWND) -> (u32, u32) {
    let mut rect = RECT {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    let ok = unsafe { GetClientRect(hwnd, &mut rect) };
    if ok == 0 {
        return (0, 0);
    }
    let w = (rect.right - rect.left).max(0) as u32;
    let h = (rect.bottom - rect.top).max(0) as u32;
    (w, h)
}

unsafe extern "system" fn enum_windows_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let out = &mut *(lparam as *mut Vec<Win32WindowCandidate>);
    let visible = IsWindowVisible(hwnd) != 0;
    let title = read_window_title(hwnd);
    if title.is_empty() {
        return 1;
    }
    let (client_width, client_height) = read_client_size(hwnd);
    out.push(Win32WindowCandidate {
        hwnd: hwnd as usize,
        title,
        visible,
        client_width,
        client_height,
    });
    1
}

fn enumerate_candidates() -> Result<Vec<Win32WindowCandidate>, MaaError> {
    let mut list: Vec<Win32WindowCandidate> = Vec::new();
    let ok = unsafe { EnumWindows(Some(enum_windows_cb), (&mut list as *mut _) as LPARAM) };
    if ok == 0 && list.is_empty() {
        return Err(MaaError::new(
            MaaCode::DeviceError,
            "Win32 EnumWindows failed",
        ));
    }
    Ok(list)
}

struct ChildEnumCtx {
    parent_origin: POINT,
    list: Vec<Win32ChildCandidate>,
}

unsafe extern "system" fn enum_child_windows_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let ctx = unsafe { &mut *(lparam as *mut ChildEnumCtx) };
    let visible = unsafe { IsWindowVisible(hwnd) } != 0;
    if !visible {
        return 1;
    }
    let (width, height) = read_client_size(hwnd);
    if width < 320 || height < 180 {
        return 1;
    }
    let mut origin = POINT { x: 0, y: 0 };
    if unsafe { ClientToScreen(hwnd, &mut origin) } == 0 {
        return 1;
    }
    ctx.list.push(Win32ChildCandidate {
        hwnd: hwnd as usize,
        rel_x: origin.x - ctx.parent_origin.x,
        rel_y: origin.y - ctx.parent_origin.y,
        width,
        height,
        visible,
    });
    1
}

fn find_embedded_render_child(
    top_hwnd: HWND,
    parent_origin: POINT,
    parent_w: u32,
    parent_h: u32,
) -> Option<Win32ChildCandidate> {
    if u64::from(parent_w) * 9 == u64::from(parent_h) * 16 {
        return None;
    }
    let mut ctx = ChildEnumCtx {
        parent_origin,
        list: Vec::new(),
    };
    unsafe {
        EnumChildWindows(
            top_hwnd,
            Some(enum_child_windows_cb),
            (&mut ctx as *mut _) as LPARAM,
        );
    }
    select_embedded_render_child(parent_w, parent_h, &ctx.list).cloned()
}

fn resolve_background_target_hwnd(top_hwnd: HWND) -> HWND {
    let (pw, ph) = read_client_size(top_hwnd);
    let mut origin = POINT { x: 0, y: 0 };
    if unsafe { ClientToScreen(top_hwnd, &mut origin) } != 0 {
        if let Some(child) = find_embedded_render_child(top_hwnd, origin, pw, ph) {
            return child.hwnd as HWND;
        }
    }
    top_hwnd
}

fn resolve_hwnd(window_id: &str) -> Result<HWND, MaaError> {
    let selector = Win32WindowSelector::parse(window_id)?;
    match selector {
        Win32WindowSelector::Hwnd(raw) => {
            let hwnd = raw as HWND;
            let valid = unsafe { IsWindow(hwnd) } != 0;
            if !valid {
                return Err(MaaError::new(
                    MaaCode::NotFound,
                    format!("pc window hwnd:0x{raw:x} is no longer valid"),
                )
                .context(json!({ "reason_code": "window_not_found" })));
            }
            Ok(hwnd)
        }
        Win32WindowSelector::Title(_) => {
            let candidates = enumerate_candidates()?;
            let matched = select_window(&candidates, &selector)?;
            Ok(matched.hwnd as HWND)
        }
    }
}

fn virtual_desktop_bounds() -> VirtualDesktopBounds {
    unsafe {
        VirtualDesktopBounds {
            left: GetSystemMetrics(SM_XVIRTUALSCREEN),
            top: GetSystemMetrics(SM_YVIRTUALSCREEN),
            width: GetSystemMetrics(SM_CXVIRTUALSCREEN),
            height: GetSystemMetrics(SM_CYVIRTUALSCREEN),
        }
    }
}

fn mouse_input(dx: i32, dy: i32, flags: u32) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx,
                dy,
                mouseData: 0,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

fn send_inputs(inputs: &[INPUT]) -> Result<(), String> {
    let expected = inputs.len() as u32;
    let sent = unsafe {
        SendInput(
            expected,
            inputs.as_ptr(),
            std::mem::size_of::<INPUT>() as i32,
        )
    };
    if sent != expected {
        return Err(format!(
            "Win32 SendInput dispatched {sent}/{expected} events (possibly blocked by UIPI/UAC)"
        ));
    }
    Ok(())
}

/// Live Windows desktop backend implementing [`PcWindowBackend`] via GDI (`PrintWindow` with
/// `BitBlt` fallback + reusable DIB buffer cache) and either foreground `SendInput` (default)
/// or background `PostMessageW`.
pub struct Win32WindowBackend {
    frame_seq: AtomicU64,
    input_mode: PcInputMode,
    foreground_fallback: AtomicBool,
    dib_cache: Mutex<Option<CachedDibBuffer>>,
    /// Cached `(window_id, hwnd)` for O(1) lookup without per-frame `EnumWindows`, with
    /// automatic self-healing re-resolution when `IsWindow(hwnd) == 0`.
    hwnd_cache: Mutex<Option<(String, usize)>>,
    /// Sticky per-window capture strategy (`PrintWindowFirst` vs `BitBltFirst`).
    capture_strategy: Mutex<Win32CaptureStrategy>,
}

impl std::fmt::Debug for Win32WindowBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Win32WindowBackend")
            .field("frame_seq", &self.frame_seq.load(Ordering::Relaxed))
            .field("input_mode", &self.input_mode)
            .field(
                "foreground_fallback",
                &self.foreground_fallback.load(Ordering::Relaxed),
            )
            .finish()
    }
}

impl Default for Win32WindowBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl Win32WindowBackend {
    pub fn new() -> Self {
        Self::with_input_mode(PcInputMode::ForegroundOnly)
    }

    pub fn with_input_mode(input_mode: PcInputMode) -> Self {
        super::ensure_windows_dpi_awareness();
        Self {
            frame_seq: AtomicU64::new(0),
            input_mode,
            foreground_fallback: AtomicBool::new(false),
            dib_cache: Mutex::new(None),
            hwnd_cache: Mutex::new(None),
            capture_strategy: Mutex::new(Win32CaptureStrategy::PrintWindowFirst),
        }
    }

    /// Resolve `window_id` to a live `HWND` using the cached handle when still valid,
    /// automatically self-healing by re-enumerating title-selected windows if the previous
    /// handle became invalid (for example after game restart or launcher-to-client handoff).
    fn resolve_hwnd_cached(&self, window_id: &str) -> Result<HWND, MaaError> {
        let selector = Win32WindowSelector::parse(window_id)?;
        if let Win32WindowSelector::Hwnd(_) = selector {
            let hwnd = resolve_hwnd(window_id)?;
            let mut cache = self.hwnd_cache.lock().unwrap_or_else(|e| e.into_inner());
            let mut strat = self
                .capture_strategy
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            super::update_cached_hwnd_and_strategy(
                &mut cache,
                &mut strat,
                window_id,
                hwnd as usize,
            );
            return Ok(hwnd);
        }
        {
            let guard = self.hwnd_cache.lock().unwrap_or_else(|e| e.into_inner());
            if let Some((cached_id, cached_raw)) = guard.as_ref() {
                if cached_id == window_id {
                    let hwnd = *cached_raw as HWND;
                    let valid = unsafe { IsWindow(hwnd) } != 0;
                    let visible = valid && unsafe { IsWindowVisible(hwnd) } != 0;
                    if visible {
                        let title_matches = match read_window_title_if_responsive(hwnd) {
                            Some(title) => selector.matches_title(&title),
                            // Hung but valid/visible cached HWND: keep the cache so capture
                            // preflight can fail fast with the explicit unresponsive error.
                            None => true,
                        };
                        if title_matches {
                            return Ok(hwnd);
                        }
                    }
                }
            }
        }
        // Cache miss or stale HWND -> self-heal via fresh enumeration and reset sticky capture strategy.
        let hwnd = resolve_hwnd(window_id)?;
        let mut cache = self.hwnd_cache.lock().unwrap_or_else(|e| e.into_inner());
        let mut strat = self
            .capture_strategy
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        super::update_cached_hwnd_and_strategy(&mut cache, &mut strat, window_id, hwnd as usize);
        Ok(hwnd)
    }

    pub fn input_mode(&self) -> PcInputMode {
        self.input_mode
    }

    fn effective_input_mode(&self) -> PcInputMode {
        match self.input_mode {
            PcInputMode::AutoFallback => {
                if self.foreground_fallback.load(Ordering::Acquire) {
                    PcInputMode::ForegroundOnly
                } else {
                    PcInputMode::BackgroundSupported
                }
            }
            other => other,
        }
    }

    fn ensure_foreground_focus(hwnd: HWND) -> Result<(), InputDispatchResult> {
        let fg = unsafe { GetForegroundWindow() };
        if fg != hwnd {
            return Err(InputDispatchResult::dropped(
                "target window is not foreground; refusing SendInput",
            ));
        }
        Ok(())
    }

    /// Check whether the target window is running at a higher UIPI privilege level than this
    /// process, which would silently block `SendInput` and `PostMessageW`.
    pub fn check_uipi_elevation(&self, window_id: &str) -> Result<UipiElevationStatus, MaaError> {
        let hwnd = resolve_hwnd(window_id)?;
        Ok(check_hwnd_uipi_status(hwnd))
    }
}

impl PcWindowBackend for Win32WindowBackend {
    fn discover_windows(&self) -> Result<Vec<SurfaceTarget>, MaaError> {
        let candidates = enumerate_candidates()?;
        Ok(candidates
            .into_iter()
            .filter(|c| c.visible && c.client_width > 0 && c.client_height > 0)
            .map(|c| SurfaceTarget {
                surface_id: format!("hwnd:0x{:x}", c.hwnd),
                provider: "pc_window".to_string(),
                address: Some(format!("hwnd:0x{:x}", c.hwnd)),
                label: Some(c.title),
            })
            .collect())
    }

    fn query_metrics(&self, window_id: &str) -> Result<PcWindowMetrics, MaaError> {
        let hwnd = self.resolve_hwnd_cached(window_id)?;
        let (width, height) = read_client_size(hwnd);
        let mut origin = POINT { x: 0, y: 0 };
        let origin_ok = unsafe { ClientToScreen(hwnd, &mut origin) };
        if origin_ok == 0 {
            return Err(MaaError::new(
                MaaCode::DeviceError,
                "Win32 ClientToScreen failed",
            ));
        }
        let dpi = unsafe { GetDpiForWindow(hwnd) };
        let dpi = if dpi == 0 { 96 } else { dpi };
        let visible = unsafe { IsWindowVisible(hwnd) } != 0;
        let minimized = unsafe { IsIconic(hwnd) } != 0;
        let focused = unsafe { GetForegroundWindow() } == hwnd;
        let title = read_window_title_if_responsive(hwnd).unwrap_or_default();
        let client_rect =
            if let Some(child) = find_embedded_render_child(hwnd, origin, width, height) {
                PcClientRect::new(
                    origin.x + child.rel_x,
                    origin.y + child.rel_y,
                    child.width,
                    child.height,
                    dpi,
                )
            } else {
                PcClientRect::new(origin.x, origin.y, width, height, dpi)
            };

        Ok(PcWindowMetrics {
            window_id: format!("hwnd:0x{:x}", hwnd as usize),
            title,
            client_rect,
            window_state: WindowState {
                visibility: if visible {
                    WindowVisibility::Visible
                } else {
                    WindowVisibility::Hidden
                },
                focus: if focused {
                    WindowFocus::Focused
                } else {
                    WindowFocus::Unfocused
                },
                minimized: Some(minimized),
            },
            input_mode: self.input_mode,
            key_input_supported: true,
        })
    }

    fn capture_client_rgba(&self, window_id: &str) -> Result<Frame, MaaError> {
        let hwnd = self.resolve_hwnd_cached(window_id)?;
        let (width, height) = read_client_size(hwnd);
        if width == 0 || height == 0 {
            return Err(MaaError::new(
                MaaCode::DeviceError,
                format!("cannot capture zero-sized window client area {width}x{height}"),
            ));
        }

        let window_dc = unsafe { GetDC(hwnd) };
        if window_dc.is_null() {
            return Err(MaaError::new(
                MaaCode::DeviceError,
                "Win32 GetDC returned null",
            ));
        }
        let _window_dc_guard = WindowDcGuard {
            hwnd,
            hdc: window_dc,
        };

        let mut cache = self.dib_cache.lock().unwrap_or_else(|e| e.into_inner());
        let need_realloc = match cache.as_ref() {
            Some(buf) => buf.width != width || buf.height != height,
            None => true,
        };
        if need_realloc {
            *cache = None;
            *cache = Some(CachedDibBuffer::new(window_dc, width, height)?);
        }
        let dib = cache
            .as_ref()
            .ok_or_else(|| MaaError::new(MaaCode::DeviceError, "DIB cache unavailable"))?;

        let seq = self.frame_seq.fetch_add(1, Ordering::Relaxed) + 1;
        let frame_id = format!("win32-{seq}");
        let strategy = *self
            .capture_strategy
            .lock()
            .unwrap_or_else(|e| e.into_inner());

        let pw_skipped_unresponsive = Cell::new(false);
        let run_print = |dib: &CachedDibBuffer| -> Result<(bool, bool, Option<Frame>), MaaError> {
            if !is_window_responsive(hwnd, PRINT_WINDOW_PREFLIGHT_TIMEOUT_MS) {
                pw_skipped_unresponsive.set(true);
                return Ok((false, true, None));
            }
            let ok = unsafe { PrintWindow(hwnd, dib.mem_dc, PW_CLIENT_FULL_CONTENT) } != 0;
            if !ok {
                return Ok((false, true, None));
            }
            let rgba = bgra_top_down_to_rgba(dib.as_slice(), width, height)?;
            let f = Frame::new(frame_id.clone(), width, height, rgba);
            let black = is_frame_all_black(&f);
            Ok((true, black, Some(f)))
        };
        let run_bitblt = |dib: &CachedDibBuffer| -> Result<(bool, bool, Option<Frame>), MaaError> {
            let ok = unsafe {
                BitBlt(
                    dib.mem_dc,
                    0,
                    0,
                    width as i32,
                    height as i32,
                    window_dc,
                    0,
                    0,
                    SRCCOPY,
                )
            } != 0;
            if !ok {
                return Ok((false, true, None));
            }
            let rgba = bgra_top_down_to_rgba(dib.as_slice(), width, height)?;
            let f = Frame::new(frame_id.clone(), width, height, rgba);
            let black = is_frame_all_black(&f);
            Ok((true, black, Some(f)))
        };
        // Third fallback for DirectX/Vulkan/Unity windows where both PrintWindow and
        // window-DC BitBlt return black: read the visible client rect from the DWM desktop DC.
        let run_desktop_bitblt =
            |dib: &CachedDibBuffer| -> Result<(bool, bool, Option<Frame>), MaaError> {
                if unsafe { IsIconic(hwnd) != 0 || IsWindowVisible(hwnd) == 0 } {
                    return Ok((false, true, None));
                }
                let mut origin = POINT { x: 0, y: 0 };
                if unsafe { ClientToScreen(hwnd, &mut origin) } == 0 {
                    return Ok((false, true, None));
                }
                let screen_dc = unsafe { GetDC(null_mut()) };
                if screen_dc.is_null() {
                    return Ok((false, true, None));
                }
                let _screen_dc_guard = WindowDcGuard {
                    hwnd: null_mut(),
                    hdc: screen_dc,
                };
                let ok = unsafe {
                    BitBlt(
                        dib.mem_dc,
                        0,
                        0,
                        width as i32,
                        height as i32,
                        screen_dc,
                        origin.x,
                        origin.y,
                        SRCCOPY,
                    )
                } != 0;
                if !ok {
                    return Ok((false, true, None));
                }
                let rgba = bgra_top_down_to_rgba(dib.as_slice(), width, height)?;
                let f = Frame::new(frame_id.clone(), width, height, rgba);
                let black = is_frame_all_black(&f);
                Ok((true, black, Some(f)))
            };

        let (pw_ok, pw_black, blt_ok, blt_black, mut desk_ok, mut desk_black, mut frame) =
            match strategy {
                Win32CaptureStrategy::PrintWindowFirst => {
                    let (pw_ok, pw_black, mut f) = run_print(dib)?;
                    if !pw_ok || pw_black {
                        let (blt_ok, blt_black, bf) = run_bitblt(dib)?;
                        if blt_ok && (!blt_black || f.is_none()) {
                            f = bf;
                        }
                        (pw_ok, pw_black, blt_ok, blt_black, false, true, f)
                    } else {
                        (pw_ok, pw_black, false, true, false, true, f)
                    }
                }
                Win32CaptureStrategy::BitBltFirst => {
                    let (blt_ok, blt_black, mut f) = run_bitblt(dib)?;
                    if !blt_ok || blt_black {
                        let (pw_ok, pw_black, pf) = run_print(dib)?;
                        if pw_ok && (!pw_black || f.is_none()) {
                            f = pf;
                        }
                        (pw_ok, pw_black, blt_ok, blt_black, false, true, f)
                    } else {
                        (false, true, blt_ok, blt_black, false, true, f)
                    }
                }
                Win32CaptureStrategy::DesktopBitBltFirst => {
                    let (d_ok, d_black, mut f) = run_desktop_bitblt(dib)?;
                    if !d_ok || d_black {
                        let (pw_ok, pw_black, pf) = run_print(dib)?;
                        if pw_ok && !pw_black {
                            f = pf;
                            (pw_ok, pw_black, false, true, d_ok, d_black, f)
                        } else {
                            let (blt_ok, blt_black, bf) = run_bitblt(dib)?;
                            if blt_ok && !blt_black {
                                f = bf;
                            } else if f.is_none() {
                                f = pf.or(bf);
                            }
                            (pw_ok, pw_black, blt_ok, blt_black, d_ok, d_black, f)
                        }
                    } else {
                        (false, true, false, true, d_ok, d_black, f)
                    }
                }
            };

        let still_black = frame.as_ref().map(is_frame_all_black).unwrap_or(true);
        if still_black && strategy != Win32CaptureStrategy::DesktopBitBltFirst {
            if let Ok((d_ok, d_black, df)) = run_desktop_bitblt(dib) {
                desk_ok = d_ok;
                desk_black = d_black;
                if d_ok && (!d_black || frame.is_none()) {
                    frame = df;
                }
            }
        }

        apply_capture_strategy_outcome(
            &mut self
                .capture_strategy
                .lock()
                .unwrap_or_else(|e| e.into_inner()),
            pw_skipped_unresponsive.get(),
            (pw_ok, pw_black, blt_ok, blt_black, desk_ok, desk_black),
        );

        if frame.is_none() && pw_skipped_unresponsive.get() {
            return Err(MaaError::new(
                MaaCode::DeviceError,
                "PC window is not responding (PrintWindow skipped to avoid blocking daemon)",
            ));
        }
        let captured = frame.ok_or_else(|| {
            MaaError::new(MaaCode::DeviceError, "Win32 capture produced no frame")
        })?;
        let mut origin = POINT { x: 0, y: 0 };
        if unsafe { ClientToScreen(hwnd, &mut origin) } != 0 {
            if let Some(child) = find_embedded_render_child(hwnd, origin, width, height) {
                return Ok(crop_rgba_subrect(
                    captured,
                    child.rel_x as u32,
                    child.rel_y as u32,
                    child.width,
                    child.height,
                ));
            }
        }
        Ok(captured)
    }

    fn send_tap(&self, window_id: &str, point: MappedPcPoint) -> InputDispatchResult {
        let hwnd = match self.resolve_hwnd_cached(window_id) {
            Ok(h) => h,
            Err(e) => return InputDispatchResult::dropped(e.message),
        };
        if let Err(denied) = ensure_uipi_compatible(hwnd, self.input_mode) {
            return denied;
        }
        if self.effective_input_mode() == PcInputMode::BackgroundSupported {
            let target_hwnd = resolve_background_target_hwnd(hwnd);
            let Some(lparam) = pack_win32_client_lparam(point.client_x, point.client_y) else {
                return InputDispatchResult::dropped(format!(
                    "client point ({}, {}) out of Win32 LPARAM range",
                    point.client_x, point.client_y
                ));
            };
            if let Err(msg) = post_msg(target_hwnd, WM_MOUSEMOVE, 0, lparam)
                .and_then(|()| post_msg(target_hwnd, WM_LBUTTONDOWN, MK_LBUTTON_WPARAM, lparam))
            {
                return InputDispatchResult::permission_denied(msg);
            }
            std::thread::sleep(Duration::from_millis(super::DEFAULT_TAP_DWELL_MS));
            return match post_msg(target_hwnd, WM_LBUTTONUP, 0, lparam) {
                Ok(()) => InputDispatchResult::accepted(),
                Err(msg) => InputDispatchResult::unknown(msg),
            };
        }

        if let Err(dropped) = Self::ensure_foreground_focus(hwnd) {
            return dropped;
        }
        let bounds = virtual_desktop_bounds();
        let Some((nx, ny)) =
            normalize_virtual_desktop_point(point.desktop_x, point.desktop_y, bounds)
        else {
            return InputDispatchResult::dropped(format!(
                "screen point ({}, {}) outside virtual desktop {:?}",
                point.desktop_x, point.desktop_y, bounds
            ));
        };
        let move_flags = MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK;
        if let Err(msg) = send_inputs(&[
            mouse_input(nx, ny, move_flags),
            mouse_input(nx, ny, MOUSEEVENTF_LEFTDOWN),
        ]) {
            return InputDispatchResult::permission_denied(msg);
        }
        std::thread::sleep(Duration::from_millis(super::DEFAULT_TAP_DWELL_MS));
        match send_inputs(&[mouse_input(nx, ny, MOUSEEVENTF_LEFTUP)]) {
            Ok(()) => InputDispatchResult::accepted(),
            Err(msg) => InputDispatchResult::unknown(msg),
        }
    }

    fn send_swipe(
        &self,
        window_id: &str,
        from: MappedPcPoint,
        to: MappedPcPoint,
        duration_ms: u64,
    ) -> InputDispatchResult {
        let hwnd = match self.resolve_hwnd_cached(window_id) {
            Ok(h) => h,
            Err(e) => return InputDispatchResult::dropped(e.message),
        };
        if let Err(denied) = ensure_uipi_compatible(hwnd, self.input_mode) {
            return denied;
        }
        if self.effective_input_mode() == PcInputMode::BackgroundSupported {
            let target_hwnd = resolve_background_target_hwnd(hwnd);
            let Some(from_lp) = pack_win32_client_lparam(from.client_x, from.client_y) else {
                return InputDispatchResult::dropped("swipe start out of Win32 LPARAM range");
            };
            let Some(to_lp) = pack_win32_client_lparam(to.client_x, to.client_y) else {
                return InputDispatchResult::dropped("swipe end out of Win32 LPARAM range");
            };
            if let Err(msg) = post_msg(target_hwnd, WM_MOUSEMOVE, 0, from_lp)
                .and_then(|()| post_msg(target_hwnd, WM_LBUTTONDOWN, MK_LBUTTON_WPARAM, from_lp))
            {
                return InputDispatchResult::permission_denied(msg);
            }
            let steps = interpolate_drag_steps(
                (from.client_x, from.client_y),
                (to.client_x, to.client_y),
                duration_ms,
            );
            return match super::run_drag_steps_with_release(
                steps,
                |((sx, sy), sleep_ms)| {
                    if sleep_ms > 0 {
                        std::thread::sleep(Duration::from_millis(sleep_ms));
                    }
                    let lp = pack_win32_client_lparam(sx, sy).ok_or_else(|| {
                        format!("swipe waypoint ({sx}, {sy}) out of Win32 LPARAM range")
                    })?;
                    post_msg(target_hwnd, WM_MOUSEMOVE, MK_LBUTTON_WPARAM, lp)
                },
                || post_msg(target_hwnd, WM_LBUTTONUP, 0, to_lp),
            ) {
                Ok(()) => InputDispatchResult::accepted(),
                Err(msg) => InputDispatchResult::unknown(msg),
            };
        }

        if let Err(dropped) = Self::ensure_foreground_focus(hwnd) {
            return dropped;
        }
        let bounds = virtual_desktop_bounds();
        let Some((fx, fy)) =
            normalize_virtual_desktop_point(from.desktop_x, from.desktop_y, bounds)
        else {
            return InputDispatchResult::dropped("swipe start outside virtual desktop");
        };
        let Some((tx, ty)) = normalize_virtual_desktop_point(to.desktop_x, to.desktop_y, bounds)
        else {
            return InputDispatchResult::dropped("swipe end outside virtual desktop");
        };
        let move_flags = MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK;
        if let Err(msg) = send_inputs(&[
            mouse_input(fx, fy, move_flags),
            mouse_input(fx, fy, MOUSEEVENTF_LEFTDOWN),
        ]) {
            return InputDispatchResult::permission_denied(msg);
        }
        let up_flags = super::combine_absolute_mouse_up_flags(move_flags, MOUSEEVENTF_LEFTUP);
        let steps = interpolate_drag_steps(
            (from.desktop_x, from.desktop_y),
            (to.desktop_x, to.desktop_y),
            duration_ms,
        );
        match super::run_drag_steps_with_release(
            steps,
            |((sx, sy), sleep_ms)| {
                if sleep_ms > 0 {
                    std::thread::sleep(Duration::from_millis(sleep_ms));
                }
                let (nx, ny) =
                    normalize_virtual_desktop_point(sx, sy, bounds).ok_or_else(|| {
                        format!("swipe waypoint ({sx}, {sy}) outside virtual desktop")
                    })?;
                send_inputs(&[mouse_input(nx, ny, move_flags)])
            },
            || send_inputs(&[mouse_input(tx, ty, up_flags)]),
        ) {
            Ok(()) => InputDispatchResult::accepted(),
            Err(msg) => InputDispatchResult::unknown(msg),
        }
    }

    fn send_key(&self, window_id: &str, key: &str) -> InputDispatchResult {
        let Some(vk) = map_key_to_vk(key) else {
            return InputDispatchResult::unsupported(format!("unsupported Win32 key `{key}`"));
        };
        let hwnd = match self.resolve_hwnd_cached(window_id) {
            Ok(h) => h,
            Err(e) => return InputDispatchResult::dropped(e.message),
        };
        if let Err(denied) = ensure_uipi_compatible(hwnd, self.input_mode) {
            return denied;
        }
        if self.effective_input_mode() == PcInputMode::BackgroundSupported {
            let target_hwnd = resolve_background_target_hwnd(hwnd);
            if let Err(msg) = post_msg(target_hwnd, WM_KEYDOWN, WPARAM::from(vk), 1) {
                return InputDispatchResult::permission_denied(msg);
            }
            std::thread::sleep(Duration::from_millis(super::DEFAULT_KEY_DWELL_MS));
            return match post_msg(target_hwnd, WM_KEYUP, WPARAM::from(vk), WM_KEYUP_LPARAM) {
                Ok(()) => InputDispatchResult::accepted(),
                Err(msg) => InputDispatchResult::unknown(msg),
            };
        }

        if let Err(dropped) = Self::ensure_foreground_focus(hwnd) {
            return dropped;
        }
        let down = INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: vk,
                    wScan: 0,
                    dwFlags: 0,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        };
        let up = INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: vk,
                    wScan: 0,
                    dwFlags: KEYEVENTF_KEYUP,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        };
        if let Err(msg) = send_inputs(&[down]) {
            return InputDispatchResult::permission_denied(msg);
        }
        std::thread::sleep(Duration::from_millis(super::DEFAULT_KEY_DWELL_MS));
        match send_inputs(&[up]) {
            Ok(()) => InputDispatchResult::accepted(),
            Err(msg) => InputDispatchResult::unknown(msg),
        }
    }

    fn request_foreground_fallback(&self) {
        self.foreground_fallback.store(true, Ordering::Release);
    }

    fn reset_foreground_fallback(&self) {
        self.foreground_fallback.store(false, Ordering::Release);
    }

    fn probe_uipi_status(&self, window_id: &str) -> Option<UipiElevationStatus> {
        self.resolve_hwnd_cached(window_id)
            .ok()
            .map(check_hwnd_uipi_status)
    }
}

#[cfg(test)]
mod tests {
    use super::is_window_responsive;

    #[test]
    fn is_window_responsive_rejects_null_hwnd() {
        assert!(!is_window_responsive(std::ptr::null_mut(), 50));
    }
}
