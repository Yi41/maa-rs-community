//! Windows implementation of the PC Window Surface PoC.
//!
//! Explicitly isolated from the default ADB provider: nothing in `maa-core` registers this
//! code. It discovers a native window by process/class/title, captures with WGC (with
//! PrintWindow/BitBlt fallbacks), supervises window state, and offers non-cursor-moving input
//! channels (window messages and Windows touch injection) for feasibility testing.

use std::ffi::c_void;
use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use maa_controller::surface::{
    FrameSource, FrameSourceHealth, InputSink, Supervisor, SupervisorReport, SurfaceAvailability,
    SurfaceCapabilities, SurfaceGeometry, SurfaceInfo, SurfaceLifecycle, SurfaceSession,
    WindowFocus, WindowState, WindowVisibility,
};
use maa_types::error::{MaaCode, MaaError};
use maa_types::frame::Frame;
use serde::{Deserialize, Serialize};
use serde_json::json;
use windows::core::{factory, Interface, BOOL, PCWSTR, PWSTR};
use windows::Graphics::Capture::{
    Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession,
};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Win32::Foundation::{
    CloseHandle, HMODULE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM,
};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_11_0};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D, D3D11_CPU_ACCESS_READ,
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ, D3D11_SDK_VERSION,
    D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::Dwm::{
    DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, GetDC, GetDIBits,
    ReleaseDC, SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HDC, SRCCOPY,
};
use windows::Win32::Storage::Xps::{PrintWindow, PRINT_WINDOW_FLAGS};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::System::WinRT::Direct3D11::{
    CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::UI::HiDpi::{
    AdjustWindowRectExForDpi, GetDpiForWindow, SetProcessDpiAwarenessContext,
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled;
use windows::Win32::UI::Input::Pointer::{
    InitializeTouchInjection, InjectTouchInput, POINTER_FLAG_DOWN, POINTER_FLAG_INCONTACT,
    POINTER_FLAG_INRANGE, POINTER_FLAG_UP, POINTER_INFO, POINTER_TOUCH_INFO, TOUCH_FEEDBACK_NONE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, EnumWindows, GetAncestor,
    GetClassNameW, GetClientRect, GetCursorPos, GetForegroundWindow, GetSystemMetrics,
    GetWindowLongW, GetWindowRect, GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindow,
    IsWindowVisible, PeekMessageW, PostMessageW, RegisterClassW, SetWindowPos, ShowWindow,
    TranslateMessage, UnregisterClassW, WindowFromPoint, CS_HREDRAW, CS_VREDRAW, GA_ROOT,
    GWL_EXSTYLE, GWL_STYLE, HWND_TOPMOST, MSG, PM_REMOVE, PT_TOUCH, SM_CXVIRTUALSCREEN,
    SM_CYVIRTUALSCREEN, SM_DIGITIZER, SM_MAXIMUMTOUCHES, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
    SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW, SW_RESTORE, SW_SHOW,
    SW_SHOWMINNOACTIVE, SW_SHOWNOACTIVATE, TOUCH_MASK_CONTACTAREA, TOUCH_MASK_ORIENTATION,
    TOUCH_MASK_PRESSURE, WINDOW_EX_STYLE, WINDOW_STYLE, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE,
    WM_POINTERDOWN, WM_POINTERUP, WNDCLASSW, WS_DISABLED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_OVERLAPPEDWINDOW, WS_POPUP, WS_VISIBLE,
};

use crate::model::{
    analyze_rgba, changed_pixel_ratio, client_to_screen, frame_issues, mean_abs_diff,
    point_in_client, CaptureAttempt, CaptureReport, CaptureSample, InputReport, IssueCode,
    OcclusionSample, SurfaceIssue, WindowGeometry, WindowQuery, WindowSnapshot,
    WindowStateTestReport,
};

static DPI_AWARENESS: OnceLock<Result<(), String>> = OnceLock::new();

/// Make the PoC process per-monitor DPI aware so all Win32 coordinates are physical pixels.
pub fn enable_dpi_awareness() -> Result<(), String> {
    DPI_AWARENESS
        .get_or_init(|| unsafe {
            SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)
                .map_err(|e| format!("SetProcessDpiAwarenessContext: {e}"))
        })
        .clone()
}

pub fn hwnd_from_u64(value: u64) -> HWND {
    HWND(value as *mut c_void)
}

pub fn u64_from_hwnd(hwnd: HWND) -> u64 {
    hwnd.0 as usize as u64
}

fn hwnd_is_same(a: HWND, b: HWND) -> bool {
    a.0 == b.0
}

fn wide_string(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn window_text(hwnd: HWND) -> String {
    let mut buf = vec![0u16; 512];
    let len = unsafe { GetWindowTextW(hwnd, &mut buf) };
    if len <= 0 {
        String::new()
    } else {
        String::from_utf16_lossy(&buf[..len as usize])
    }
}

fn class_name(hwnd: HWND) -> String {
    let mut buf = vec![0u16; 256];
    let len = unsafe { GetClassNameW(hwnd, &mut buf) };
    if len <= 0 {
        String::new()
    } else {
        String::from_utf16_lossy(&buf[..len as usize])
    }
}

fn process_path(pid: u32) -> Option<String> {
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = vec![0u16; 1024];
        let mut len = buf.len() as u32;
        let result = QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        );
        let _ = CloseHandle(handle);
        result
            .ok()
            .map(|_| String::from_utf16_lossy(&buf[..len as usize]))
    }
}

fn process_name_from_path(path: &str) -> String {
    std::path::Path::new(path)
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| path.to_string())
}

fn cursor_position() -> [i32; 2] {
    let mut point = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut point);
    }
    [point.x, point.y]
}

fn root_window(hwnd: HWND) -> HWND {
    unsafe { GetAncestor(hwnd, GA_ROOT) }
}

fn window_at_screen_point(x: i32, y: i32) -> HWND {
    unsafe {
        let hit = WindowFromPoint(POINT { x, y });
        if hit.0.is_null() {
            HWND::default()
        } else {
            root_window(hit)
        }
    }
}

fn rect_to_array(rect: RECT) -> [i32; 4] {
    [
        rect.left,
        rect.top,
        rect.right - rect.left,
        rect.bottom - rect.top,
    ]
}

fn virtual_screen_rect() -> [i32; 4] {
    unsafe {
        let x = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let y = GetSystemMetrics(SM_YVIRTUALSCREEN);
        let w = GetSystemMetrics(SM_CXVIRTUALSCREEN);
        let h = GetSystemMetrics(SM_CYVIRTUALSCREEN);
        [x, y, w, h]
    }
}

fn is_cloaked(hwnd: HWND) -> bool {
    let mut cloaked: u32 = 0;
    let result = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            &mut cloaked as *mut u32 as *mut c_void,
            std::mem::size_of::<u32>() as u32,
        )
    };
    result.is_ok() && cloaked != 0
}

fn top_level_windows() -> Vec<HWND> {
    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let list = unsafe { &mut *(lparam.0 as *mut Vec<HWND>) };
        list.push(hwnd);
        BOOL(1)
    }
    let mut list: Vec<HWND> = Vec::new();
    let ptr = &mut list as *mut Vec<HWND> as isize;
    unsafe {
        let _ = EnumWindows(Some(enum_proc), LPARAM(ptr));
    }
    list
}

/// Build a full window snapshot (state, geometry, DPI, occlusion samples).
pub fn snapshot_window(hwnd: HWND) -> Option<WindowSnapshot> {
    if !unsafe { IsWindow(Some(hwnd)) }.as_bool() {
        return None;
    }
    let mut pid: u32 = 0;
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
    }
    let path = process_path(pid);
    let process_name = path
        .as_deref()
        .map(process_name_from_path)
        .unwrap_or_else(|| format!("pid-{pid}"));

    let mut win_rect = RECT::default();
    let mut client_rect = RECT::default();
    let win_ok = unsafe { GetWindowRect(hwnd, &mut win_rect) }.is_ok();
    let client_ok = unsafe { GetClientRect(hwnd, &mut client_rect) }.is_ok();
    if !win_ok || !client_ok {
        return None;
    }
    let mut client_origin = POINT { x: 0, y: 0 };
    let _ = unsafe { windows::Win32::Graphics::Gdi::ClientToScreen(hwnd, &mut client_origin) };
    let client_w = (client_rect.right - client_rect.left).max(0) as u32;
    let client_h = (client_rect.bottom - client_rect.top).max(0) as u32;
    let dpi = unsafe { GetDpiForWindow(hwnd) }.max(1);
    let scale = f64::from(dpi) / 96.0;
    let style = unsafe { GetWindowLongW(hwnd, GWL_STYLE) } as u32;
    let ex_style = unsafe { GetWindowLongW(hwnd, GWL_EXSTYLE) } as u32;
    let visible = unsafe { IsWindowVisible(hwnd) }.as_bool();
    let minimized = unsafe { IsIconic(hwnd) }.as_bool();
    let focused = hwnd_is_same(unsafe { GetForegroundWindow() }, hwnd);
    let enabled = unsafe { IsWindowEnabled(hwnd) }.as_bool() && (style & WS_DISABLED.0 == 0);
    let cloaked = is_cloaked(hwnd);
    let title = window_text(hwnd);
    let class_name_value = class_name(hwnd);
    let client_origin_arr = [client_origin.x, client_origin.y];
    let target_root = root_window(hwnd);

    // Sample five points inside the client area (avoid exact edges).
    let sample_points: Vec<[i32; 2]> = if client_w > 2 && client_h > 2 {
        let points = [
            [2, 2],
            [client_w as i32 / 2, 2],
            [2, client_h as i32 / 2],
            [client_w as i32 / 2, client_h as i32 / 2],
            [client_w as i32 - 3, client_h as i32 - 3],
        ];
        points
            .into_iter()
            .filter(|p| point_in_client(p[0], p[1], client_w, client_h))
            .collect()
    } else {
        Vec::new()
    };
    let mut occlusion = Vec::new();
    for point in sample_points {
        let screen = client_to_screen(client_origin_arr, point);
        let top = window_at_screen_point(screen[0], screen[1]);
        let covered_by_target = !top.0.is_null() && hwnd_is_same(top, target_root);
        let (top_pid, top_class, top_title) = if top.0.is_null() || covered_by_target {
            (None, None, None)
        } else {
            let mut top_pid_value: u32 = 0;
            unsafe {
                GetWindowThreadProcessId(top, Some(&mut top_pid_value));
            }
            (Some(top_pid_value), Some(class_name(top)), {
                let t = window_text(top);
                (!t.is_empty()).then_some(t)
            })
        };
        occlusion.push(OcclusionSample {
            client_point: point,
            screen_point: screen,
            covered_by_target,
            top_window_hwnd: if top.0.is_null() {
                0
            } else {
                u64_from_hwnd(top)
            },
            top_window_pid: top_pid,
            top_window_class: top_class,
            top_window_title: top_title,
        });
    }
    let occluded_points = occlusion.iter().filter(|s| !s.covered_by_target).count() as u32;
    let occlusion_ratio = if occlusion.is_empty() {
        0.0
    } else {
        f64::from(occluded_points) / occlusion.len() as f64
    };

    Some(WindowSnapshot {
        hwnd: u64_from_hwnd(hwnd),
        pid,
        process_name,
        process_path: path,
        class_name: class_name_value,
        title,
        style,
        ex_style,
        visible,
        minimized,
        focused,
        cloaked,
        enabled,
        geometry: WindowGeometry {
            window_rect: rect_to_array(win_rect),
            client_rect: [
                client_origin_arr[0],
                client_origin_arr[1],
                client_w as i32,
                client_h as i32,
            ],
            client_width: client_w,
            client_height: client_h,
            dpi,
            scale,
        },
        virtual_screen: virtual_screen_rect(),
        occlusion,
        occluded_points,
        occlusion_ratio,
    })
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiscoveryResult {
    pub query: WindowQuery,
    pub chosen: Option<WindowSnapshot>,
    pub candidates: Vec<WindowSnapshot>,
    pub scanned_top_level_windows: usize,
}

fn candidate_score(snapshot: &WindowSnapshot) -> i64 {
    let mut score = 0i64;
    if snapshot.visible {
        score += 10_000;
    }
    if !snapshot.cloaked {
        score += 2_000;
    }
    if !snapshot.minimized {
        score += 500;
    }
    if !snapshot.title.is_empty() {
        score += 100;
    }
    if snapshot.enabled {
        score += 50;
    }
    let area =
        i64::from(snapshot.geometry.client_width) * i64::from(snapshot.geometry.client_height);
    score += area / 10_000;
    if snapshot.occluded_points == 0 {
        score += 25;
    }
    score
}

/// Discover candidate top-level windows matching process name / class / title substring.
pub fn discover_window(query: &WindowQuery) -> DiscoveryResult {
    let hwnds = top_level_windows();
    let scanned = hwnds.len();
    let mut candidates: Vec<WindowSnapshot> = Vec::new();
    for hwnd in hwnds {
        if let Some(snapshot) = snapshot_window(hwnd) {
            if query.matches(&snapshot) {
                candidates.push(snapshot);
            }
        }
    }
    candidates.sort_by(|a, b| {
        candidate_score(b)
            .cmp(&candidate_score(a))
            .then_with(|| a.hwnd.cmp(&b.hwnd))
    });
    let chosen = candidates.first().cloned();
    DiscoveryResult {
        query: query.clone(),
        chosen,
        candidates,
        scanned_top_level_windows: scanned,
    }
}

/// Resize the window outer rect so its client area becomes `width x height` (physical pixels).
/// Does not move or activate the window.
pub fn resize_client_area(hwnd: HWND, width: u32, height: u32) -> Result<WindowSnapshot, MaaError> {
    if width == 0 || height == 0 {
        return Err(maa_invalid("target client size must be non-zero"));
    }
    let mut win_rect = RECT::default();
    unsafe { GetWindowRect(hwnd, &mut win_rect) }
        .map_err(|e| maa_device(IssueCode::WindowLost, format!("GetWindowRect: {e}")))?;
    let style = WINDOW_STYLE(unsafe { GetWindowLongW(hwnd, GWL_STYLE) } as u32);
    let ex_style = WINDOW_EX_STYLE(unsafe { GetWindowLongW(hwnd, GWL_EXSTYLE) } as u32);
    let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96);
    let mut frame = RECT {
        left: 0,
        top: 0,
        right: width as i32,
        bottom: height as i32,
    };
    unsafe { AdjustWindowRectExForDpi(&mut frame, style, false, ex_style, dpi) }.map_err(|e| {
        maa_device(
            IssueCode::CaptureFailed,
            format!("AdjustWindowRectExForDpi: {e}"),
        )
    })?;
    let outer_w = (frame.right - frame.left).max(1);
    let outer_h = (frame.bottom - frame.top).max(1);
    unsafe {
        SetWindowPos(
            hwnd,
            None,
            win_rect.left,
            win_rect.top,
            outer_w,
            outer_h,
            SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
        )
    }
    .map_err(|e| maa_device(IssueCode::CaptureFailed, format!("SetWindowPos: {e}")))?;

    // Win11 DWM invisible borders can shift AdjustWindowRectExForDpi by a few pixels. Verify and
    // correct once by the measured delta.
    let after = snapshot_window(hwnd)
        .ok_or_else(|| maa_device(IssueCode::WindowLost, "window disappeared after resize"))?;
    let dw = width as i32 - after.geometry.client_width as i32;
    let dh = height as i32 - after.geometry.client_height as i32;
    if dw != 0 || dh != 0 {
        let mut win_rect2 = RECT::default();
        unsafe { GetWindowRect(hwnd, &mut win_rect2) }
            .map_err(|e| maa_device(IssueCode::WindowLost, format!("GetWindowRect: {e}")))?;
        let w2 = (win_rect2.right - win_rect2.left + dw).max(1);
        let h2 = (win_rect2.bottom - win_rect2.top + dh).max(1);
        unsafe {
            SetWindowPos(
                hwnd,
                None,
                win_rect2.left,
                win_rect2.top,
                w2,
                h2,
                SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
            )
        }
        .map_err(|e| {
            maa_device(
                IssueCode::CaptureFailed,
                format!("SetWindowPos adjust: {e}"),
            )
        })?;
    }
    snapshot_window(hwnd)
        .ok_or_else(|| maa_device(IssueCode::WindowLost, "window disappeared after resize"))
}

fn maa_invalid(message: impl Into<String>) -> MaaError {
    MaaError::new(MaaCode::InvalidParams, message.into())
}

fn maa_device(code: IssueCode, message: impl Into<String>) -> MaaError {
    let message = message.into();
    MaaError::new(MaaCode::DeviceError, message.clone()).context(json!({
        "surface_issue_code": code.as_str(),
        "message": message,
    }))
}

#[derive(Debug, Clone)]
pub struct CaptureError {
    pub code: IssueCode,
    pub message: String,
    pub detail: Option<serde_json::Value>,
}

impl CaptureError {
    fn new(code: IssueCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            detail: None,
        }
    }

    fn with_detail(mut self, detail: serde_json::Value) -> Self {
        self.detail = Some(detail);
        self
    }

    fn from_windows(code: IssueCode, context: &str, err: impl std::fmt::Display) -> Self {
        Self::new(code, format!("{context}: {err}")).with_detail(json!({
            "backend": context,
            "hresult_or_error": err.to_string(),
        }))
    }
}

#[derive(Debug, Clone)]
pub struct RawFrame {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    pub fresh: bool,
    pub elapsed_ms: u64,
}

impl RawFrame {
    pub fn into_frame(self, id: impl Into<String>) -> Frame {
        Frame::new(id, self.width, self.height, self.rgba)
    }
}

struct TextureGuard {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    staging: Option<(u32, u32, ID3D11Texture2D)>,
}

impl TextureGuard {
    fn new(device: ID3D11Device, context: ID3D11DeviceContext) -> Self {
        Self {
            device,
            context,
            staging: None,
        }
    }

    fn ensure(&mut self, desc: &D3D11_TEXTURE2D_DESC) -> Result<&ID3D11Texture2D, CaptureError> {
        let needs_new = match &self.staging {
            Some((w, h, _)) => *w != desc.Width || *h != desc.Height,
            None => true,
        };
        if needs_new {
            let stage_desc = D3D11_TEXTURE2D_DESC {
                Width: desc.Width,
                Height: desc.Height,
                MipLevels: 1,
                ArraySize: 1,
                Format: desc.Format,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_STAGING,
                BindFlags: 0,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                MiscFlags: 0,
            };
            let mut texture: Option<ID3D11Texture2D> = None;
            unsafe {
                self.device
                    .CreateTexture2D(&stage_desc, None, Some(&mut texture))
            }
            .map_err(|e| {
                CaptureError::from_windows(IssueCode::CaptureFailed, "CreateTexture2D", e)
            })?;
            let texture = texture.ok_or_else(|| {
                CaptureError::new(IssueCode::CaptureFailed, "CreateTexture2D returned null")
            })?;
            self.staging = Some((desc.Width, desc.Height, texture));
        }
        Ok(&self.staging.as_ref().expect("staging present").2)
    }

    fn copy_and_read(
        &mut self,
        source: &ID3D11Texture2D,
        desc: &D3D11_TEXTURE2D_DESC,
    ) -> Result<Vec<u8>, CaptureError> {
        let staging = self.ensure(desc)?.clone();
        unsafe {
            self.context
                .CopySubresourceRegion(&staging, 0, 0, 0, 0, source, 0, None);
        }
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        unsafe {
            self.context
                .Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
        }
        .map_err(|e| {
            CaptureError::from_windows(IssueCode::CaptureFailed, "Map staging texture", e)
        })?;

        let width = desc.Width as usize;
        let height = desc.Height as usize;
        let row_pitch = mapped.RowPitch as usize;
        let bytes = unsafe {
            std::slice::from_raw_parts(mapped.pData as *const u8, row_pitch.saturating_mul(height))
        };
        let mut rgba = vec![0u8; width * height * 4];
        for y in 0..height {
            let src_row = &bytes[y * row_pitch..y * row_pitch + width * 4];
            let dst_row = &mut rgba[y * width * 4..(y + 1) * width * 4];
            for x in 0..width {
                let s = &src_row[x * 4..x * 4 + 4];
                // DXGI B8G8R8A8_UNORM is little-endian BGRA in memory.
                dst_row[x * 4] = s[2];
                dst_row[x * 4 + 1] = s[1];
                dst_row[x * 4 + 2] = s[0];
                dst_row[x * 4 + 3] = 255;
            }
        }
        unsafe {
            self.context.Unmap(&staging, 0);
        }
        Ok(rgba)
    }
}

/// Windows Graphics Capture (WGC) per-window capturer.
pub struct WgcCapturer {
    hwnd_raw: u64,
    session: GraphicsCaptureSession,
    frame_pool: Direct3D11CaptureFramePool,
    textures: TextureGuard,
    last_frame: Option<(Vec<u8>, u32, u32)>,
}

fn extended_frame_bounds(hwnd: HWND) -> Option<RECT> {
    let mut rect = RECT::default();
    let result = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            &mut rect as *mut RECT as *mut c_void,
            std::mem::size_of::<RECT>() as u32,
        )
    };
    result.ok().map(|_| rect)
}

/// WGC `CreateForWindow` returns the DWM extended frame (which includes the title bar/non-client
/// frame on Windows 11). Crop it to the window's client rectangle so the surface frame matches
/// the client-area coordinate space used by discovery, input and 1280x720 tasks.
fn crop_wgc_to_client(
    hwnd: HWND,
    rgba: Vec<u8>,
    source_w: u32,
    source_h: u32,
) -> Result<(Vec<u8>, u32, u32), CaptureError> {
    let snapshot = snapshot_window(hwnd)
        .ok_or_else(|| CaptureError::new(IssueCode::WindowLost, "window lost during crop"))?;
    let client_w = snapshot.geometry.client_width;
    let client_h = snapshot.geometry.client_height;
    if client_w == 0 || client_h == 0 {
        return Err(CaptureError::new(
            IssueCode::InvalidFrame,
            format!(
                "window client area is {}x{} (minimized or hidden) during WGC crop",
                client_w, client_h
            ),
        )
        .with_detail(json!({
            "client_size": [client_w, client_h],
            "minimized": snapshot.minimized,
            "visible": snapshot.visible,
        })));
    }
    if client_w == source_w && client_h == source_h {
        return Ok((rgba, source_w, source_h));
    }
    let bounds = extended_frame_bounds(hwnd).unwrap_or_else(|| {
        let r = snapshot.geometry.window_rect;
        RECT {
            left: r[0],
            top: r[1],
            right: r[0] + r[2],
            bottom: r[1] + r[3],
        }
    });
    let client = snapshot.geometry.client_rect;
    let crop_x = client[0] - bounds.left;
    let crop_y = client[1] - bounds.top;
    if crop_x < 0
        || crop_y < 0
        || crop_x as u32 + client_w > source_w
        || crop_y as u32 + client_h > source_h
    {
        return Err(
            CaptureError::new(
                IssueCode::SizeChanged,
                format!(
                    "WGC frame {source_w}x{source_h} cannot be cropped to client {client_w}x{client_h} at offset ({crop_x},{crop_y})"
                ),
            )
            .with_detail(json!({
                "source": [source_w, source_h],
                "client": [client_w, client_h],
                "crop_offset": [crop_x, crop_y],
                "extended_frame": [bounds.left, bounds.top, bounds.right - bounds.left, bounds.bottom - bounds.top],
            })),
        );
    }
    let src_stride = source_w as usize * 4;
    let dst_stride = client_w as usize * 4;
    let mut out = vec![0u8; dst_stride * client_h as usize];
    for y in 0..client_h as usize {
        let sy = crop_y as usize + y;
        let sx = crop_x as usize;
        let src_start = sy * src_stride + sx * 4;
        let dst_start = y * dst_stride;
        out[dst_start..dst_start + dst_stride]
            .copy_from_slice(&rgba[src_start..src_start + dst_stride]);
    }
    Ok((out, client_w, client_h))
}

impl WgcCapturer {
    pub fn new(hwnd: HWND) -> Result<Self, CaptureError> {
        let supported = GraphicsCaptureSession::IsSupported().map_err(|e| {
            CaptureError::from_windows(IssueCode::CaptureUnavailable, "WGC.IsSupported", e)
        })?;
        if !supported {
            return Err(CaptureError::new(
                IssueCode::CaptureUnavailable,
                "Windows.Graphics.Capture is not supported on this system",
            ));
        }
        let item: GraphicsCaptureItem = unsafe {
            let interop =
                factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>().map_err(|e| {
                    CaptureError::from_windows(IssueCode::Unsupported, "WGC factory", e)
                })?;
            interop.CreateForWindow(hwnd).map_err(|e| {
                let code = if e.code().0 == windows::Win32::Foundation::E_ACCESSDENIED.0 {
                    IssueCode::PermissionDenied
                } else {
                    IssueCode::CaptureUnavailable
                };
                CaptureError::from_windows(code, "IGraphicsCaptureItemInterop::CreateForWindow", e)
            })?
        };
        let size = item.Size().map_err(|e| {
            CaptureError::from_windows(IssueCode::CaptureFailed, "GraphicsCaptureItem.Size", e)
        })?;
        if size.Width <= 0 || size.Height <= 0 {
            return Err(CaptureError::new(
                IssueCode::CaptureFailed,
                format!(
                    "capture item has invalid size {}x{}",
                    size.Width, size.Height
                ),
            ));
        }

        let mut device: Option<ID3D11Device> = None;
        let mut feature_level = D3D_FEATURE_LEVEL_11_0;
        let mut context: Option<ID3D11DeviceContext> = None;
        unsafe {
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&[D3D_FEATURE_LEVEL_11_0]),
                D3D11_SDK_VERSION,
                Some(&mut device),
                Some(&mut feature_level),
                Some(&mut context),
            )
        }
        .map_err(|e| {
            CaptureError::from_windows(IssueCode::CaptureFailed, "D3D11CreateDevice", e)
        })?;
        let device = device.ok_or_else(|| {
            CaptureError::new(
                IssueCode::CaptureFailed,
                "D3D11CreateDevice returned null device",
            )
        })?;
        let context = context.ok_or_else(|| {
            CaptureError::new(
                IssueCode::CaptureFailed,
                "D3D11CreateDevice returned null context",
            )
        })?;

        let dxgi_device: IDXGIDevice = device.cast().map_err(|e| {
            CaptureError::from_windows(IssueCode::CaptureFailed, "ID3D11Device -> IDXGIDevice", e)
        })?;
        let inspectable =
            unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi_device) }.map_err(|e| {
                CaptureError::from_windows(
                    IssueCode::CaptureFailed,
                    "CreateDirect3D11DeviceFromDXGIDevice",
                    e,
                )
            })?;
        let winrt_device: IDirect3DDevice = inspectable.cast().map_err(|e| {
            CaptureError::from_windows(IssueCode::CaptureFailed, "IDirect3DDevice cast", e)
        })?;

        let frame_pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
            &winrt_device,
            DirectXPixelFormat::B8G8R8A8UIntNormalized,
            2,
            size,
        )
        .map_err(|e| {
            CaptureError::from_windows(
                IssueCode::CaptureFailed,
                "Direct3D11CaptureFramePool::CreateFreeThreaded",
                e,
            )
        })?;
        let session = frame_pool.CreateCaptureSession(&item).map_err(|e| {
            CaptureError::from_windows(
                IssueCode::CaptureFailed,
                "Direct3D11CaptureFramePool::CreateCaptureSession",
                e,
            )
        })?;
        // Best-effort: border/cursor settings can fail on older builds; capture still works.
        let _ = session.SetIsCursorCaptureEnabled(false);
        let _ = session.SetIsBorderRequired(false);
        session.StartCapture().map_err(|e| {
            CaptureError::from_windows(
                IssueCode::PermissionDenied,
                "GraphicsCaptureSession::StartCapture",
                e,
            )
        })?;

        Ok(Self {
            hwnd_raw: u64_from_hwnd(hwnd),
            session,
            frame_pool,
            textures: TextureGuard::new(device, context),
            last_frame: None,
        })
    }

    /// Capture one frame, polling `TryGetNextFrame` until `timeout`. If no new frame arrives but a
    /// previously captured frame exists, returns it with `fresh=false`. Returns `CaptureTimeout`
    /// if no frame was ever received.
    pub fn capture(&mut self, timeout: Duration) -> Result<RawFrame, CaptureError> {
        let started = Instant::now();
        let mut incoming: Option<windows::Graphics::Capture::Direct3D11CaptureFrame> = None;
        loop {
            match self.frame_pool.TryGetNextFrame() {
                Ok(frame) => {
                    incoming = Some(frame);
                    break;
                }
                Err(_) => {
                    if started.elapsed() >= timeout {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(4));
                }
            }
        }
        if let Some(frame) = incoming {
            let surface = frame.Surface().map_err(|e| {
                CaptureError::from_windows(
                    IssueCode::CaptureFailed,
                    "Direct3D11CaptureFrame.Surface",
                    e,
                )
            })?;
            let access: IDirect3DDxgiInterfaceAccess = surface.cast().map_err(|e| {
                CaptureError::from_windows(
                    IssueCode::CaptureFailed,
                    "Surface -> DxgiInterfaceAccess",
                    e,
                )
            })?;
            let texture: ID3D11Texture2D = unsafe { access.GetInterface() }.map_err(|e| {
                CaptureError::from_windows(
                    IssueCode::CaptureFailed,
                    "DxgiInterfaceAccess::GetInterface",
                    e,
                )
            })?;
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            unsafe { texture.GetDesc(&mut desc) };
            if desc.Width == 0 || desc.Height == 0 {
                return Err(CaptureError::new(
                    IssueCode::InvalidFrame,
                    "WGC source texture has zero dimensions",
                ));
            }
            if desc.Format != DXGI_FORMAT_B8G8R8A8_UNORM {
                return Err(CaptureError::new(
                    IssueCode::Unsupported,
                    format!("unsupported WGC texture format {:?}", desc.Format),
                ));
            }
            let rgba = self.textures.copy_and_read(&texture, &desc)?;
            let (rgba, width, height) =
                crop_wgc_to_client(hwnd_from_u64(self.hwnd_raw), rgba, desc.Width, desc.Height)?;
            drop(frame);
            self.last_frame = Some((rgba.clone(), width, height));
            let elapsed_ms = started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64;
            Ok(RawFrame {
                width,
                height,
                rgba,
                fresh: true,
                elapsed_ms,
            })
        } else if let Some((rgba, width, height)) = &self.last_frame {
            let elapsed_ms = started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64;
            Ok(RawFrame {
                width: *width,
                height: *height,
                rgba: rgba.clone(),
                fresh: false,
                elapsed_ms,
            })
        } else {
            Err(CaptureError::new(
                IssueCode::CaptureTimeout,
                format!("WGC delivered no frame within {} ms", timeout.as_millis()),
            )
            .with_detail(json!({"timeout_ms": timeout.as_millis() as u64})))
        }
    }
}

impl Drop for WgcCapturer {
    fn drop(&mut self) {
        let _ = self.session.Close();
        let _ = self.frame_pool.Close();
    }
}

struct GdiObjects {
    source_dc: HDC,
    source_hwnd: HWND,
    mem_dc: HDC,
    bitmap: windows::Win32::Graphics::Gdi::HBITMAP,
}

impl GdiObjects {
    fn new(hwnd: HWND, width: u32, height: u32) -> Result<Self, CaptureError> {
        let source_dc = unsafe { GetDC(Some(hwnd)) };
        if source_dc.0.is_null() {
            return Err(CaptureError::new(
                IssueCode::CaptureFailed,
                "GetDC(window) returned null",
            ));
        }
        let mem_dc = unsafe { CreateCompatibleDC(Some(source_dc)) };
        if mem_dc.0.is_null() {
            unsafe {
                ReleaseDC(Some(hwnd), source_dc);
            }
            return Err(CaptureError::new(
                IssueCode::CaptureFailed,
                "CreateCompatibleDC returned null",
            ));
        }
        let bitmap = unsafe { CreateCompatibleBitmap(source_dc, width as i32, height as i32) };
        if bitmap.0.is_null() {
            unsafe {
                let _ = DeleteDC(mem_dc);
                ReleaseDC(Some(hwnd), source_dc);
            }
            return Err(CaptureError::new(
                IssueCode::CaptureFailed,
                "CreateCompatibleBitmap returned null",
            ));
        }
        Ok(Self {
            source_dc,
            source_hwnd: hwnd,
            mem_dc,
            bitmap,
        })
    }

    fn read_bgra(&self, width: u32, height: u32) -> Result<Vec<u8>, CaptureError> {
        let mut info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width as i32,
                biHeight: -(height as i32), // top-down rows
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut raw = vec![0u8; width as usize * height as usize * 4];
        let lines = unsafe {
            GetDIBits(
                self.mem_dc,
                self.bitmap,
                0,
                height,
                Some(raw.as_mut_ptr() as *mut c_void),
                &mut info,
                DIB_RGB_COLORS,
            )
        };
        if lines <= 0 {
            return Err(CaptureError::new(
                IssueCode::CaptureFailed,
                "GetDIBits returned no scan lines",
            ));
        }
        let mut rgba = vec![0u8; raw.len()];
        for (s, d) in raw
            .as_chunks::<4>()
            .0
            .iter()
            .zip(rgba.as_chunks_mut::<4>().0.iter_mut())
        {
            d[0] = s[2];
            d[1] = s[1];
            d[2] = s[0];
            d[3] = 255;
        }
        Ok(rgba)
    }
}

impl Drop for GdiObjects {
    fn drop(&mut self) {
        unsafe {
            let _ = DeleteObject(self.bitmap.into());
            let _ = DeleteDC(self.mem_dc);
            ReleaseDC(Some(self.source_hwnd), self.source_dc);
        }
    }
}

/// GDI PrintWindow capture using both PW_CLIENTONLY (1) and PW_RENDERFULLCONTENT (2).
pub fn capture_printwindow(hwnd: HWND) -> Result<RawFrame, CaptureError> {
    let started = Instant::now();
    let snapshot = snapshot_window(hwnd)
        .ok_or_else(|| CaptureError::new(IssueCode::WindowLost, "window no longer exists"))?;
    let width = snapshot.geometry.client_width;
    let height = snapshot.geometry.client_height;
    if width == 0 || height == 0 {
        return Err(CaptureError::new(
            IssueCode::InvalidFrame,
            format!("window has empty client area {width}x{height}"),
        ));
    }
    let gdi = GdiObjects::new(hwnd, width, height)?;
    let previous = unsafe { SelectObject(gdi.mem_dc, gdi.bitmap.into()) };
    let ok = unsafe { PrintWindow(hwnd, gdi.mem_dc, PRINT_WINDOW_FLAGS(1 | 2)) };
    unsafe {
        SelectObject(gdi.mem_dc, previous);
    }
    if !ok.as_bool() {
        return Err(CaptureError::new(
            IssueCode::CaptureFailed,
            "PrintWindow(PW_CLIENTONLY|PW_RENDERFULLCONTENT) returned false",
        ));
    }
    let rgba = gdi.read_bgra(width, height)?;
    Ok(RawFrame {
        width,
        height,
        rgba,
        fresh: true,
        elapsed_ms: started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64,
    })
}

/// GDI BitBlt capture from the window DC (some GPU-rendered windows return black; recorded as a
/// structured frame result rather than treated as success).
pub fn capture_bitblt(hwnd: HWND) -> Result<RawFrame, CaptureError> {
    let started = Instant::now();
    let snapshot = snapshot_window(hwnd)
        .ok_or_else(|| CaptureError::new(IssueCode::WindowLost, "window no longer exists"))?;
    let width = snapshot.geometry.client_width;
    let height = snapshot.geometry.client_height;
    if width == 0 || height == 0 {
        return Err(CaptureError::new(
            IssueCode::InvalidFrame,
            format!("window has empty client area {width}x{height}"),
        ));
    }
    let gdi = GdiObjects::new(hwnd, width, height)?;
    let previous = unsafe { SelectObject(gdi.mem_dc, gdi.bitmap.into()) };
    let result = unsafe {
        BitBlt(
            gdi.mem_dc,
            0,
            0,
            width as i32,
            height as i32,
            Some(gdi.source_dc),
            0,
            0,
            SRCCOPY,
        )
    };
    unsafe {
        SelectObject(gdi.mem_dc, previous);
    }
    result.map_err(|e| CaptureError::from_windows(IssueCode::CaptureFailed, "BitBlt", e))?;
    let rgba = gdi.read_bgra(width, height)?;
    Ok(RawFrame {
        width,
        height,
        rgba,
        fresh: true,
        elapsed_ms: started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureBackend {
    Auto,
    Wgc,
    PrintWindow,
    BitBlt,
}

impl CaptureBackend {
    pub fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "auto" => Some(Self::Auto),
            "wgc" => Some(Self::Wgc),
            "printwindow" | "print_window" | "print" => Some(Self::PrintWindow),
            "bitblt" | "bit_blt" | "gdi" => Some(Self::BitBlt),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Wgc => "wgc",
            Self::PrintWindow => "printwindow",
            Self::BitBlt => "bitblt",
        }
    }
}

fn preflight_window(hwnd: HWND) -> Result<WindowSnapshot, CaptureError> {
    let snapshot = snapshot_window(hwnd)
        .ok_or_else(|| CaptureError::new(IssueCode::WindowLost, "window no longer exists"))?;
    if !snapshot.visible {
        return Err(CaptureError::new(
            IssueCode::WindowHidden,
            "window is hidden",
        ));
    }
    if snapshot.minimized {
        return Err(CaptureError::new(
            IssueCode::WindowMinimized,
            "window is minimized; rendering is suspended",
        ));
    }
    Ok(snapshot)
}

fn capture_once(
    hwnd: HWND,
    candidate: CaptureBackend,
    timeout: Duration,
    wgc: &mut Option<WgcCapturer>,
) -> Result<RawFrame, CaptureError> {
    match candidate {
        CaptureBackend::Wgc => {
            if wgc.is_none() {
                *wgc = Some(WgcCapturer::new(hwnd)?);
            }
            wgc.as_mut()
                .ok_or_else(|| CaptureError::new(IssueCode::CaptureFailed, "WGC missing"))?
                .capture(timeout)
        }
        CaptureBackend::PrintWindow => capture_printwindow(hwnd),
        CaptureBackend::BitBlt => capture_bitblt(hwnd),
        CaptureBackend::Auto => Err(CaptureError::new(
            IssueCode::InternalError,
            "capture_once called with Auto",
        )),
    }
}

/// Capture frames using the requested backend. `Auto` tries WGC, then PrintWindow, then BitBlt,
/// recording every attempt; a black/solid frame is an error and triggers the next fallback in
/// Auto mode. Additional samples reuse the selected backend and are timed individually.
pub fn capture_window_samples(
    hwnd: HWND,
    backend: CaptureBackend,
    timeout_ms: u64,
    sample_count: u32,
    expected_size: Option<(u32, u32)>,
) -> (Option<RawFrame>, CaptureReport) {
    let started_all = Instant::now();
    let timeout = Duration::from_millis(timeout_ms.max(1));
    let sample_count = sample_count.max(1);
    let mut report = CaptureReport {
        requested_backend: backend.as_str().to_string(),
        selected_backend: None,
        ok: false,
        timeout_ms,
        first_frame_ms: None,
        width: None,
        height: None,
        frame_stats: None,
        samples: Vec::new(),
        attempts: Vec::new(),
        issues: Vec::new(),
        frame_path: None,
    };
    let mut wgc: Option<WgcCapturer> = None;

    if let Err(err) = preflight_window(hwnd) {
        let issue = SurfaceIssue::error(err.code, err.message.clone())
            .with_detail(err.detail.clone().unwrap_or(json!(null)));
        report.attempts.push(CaptureAttempt {
            backend: backend.as_str().to_string(),
            ok: false,
            elapsed_ms: 0,
            fresh: None,
            width: None,
            height: None,
            frame_stats: None,
            error_code: Some(err.code.as_str().to_string()),
            error_message: Some(err.message),
            issues: vec![issue.clone()],
        });
        report.issues.push(issue);
        return (None, report);
    }

    let order: Vec<CaptureBackend> = match backend {
        CaptureBackend::Auto => vec![
            CaptureBackend::Wgc,
            CaptureBackend::PrintWindow,
            CaptureBackend::BitBlt,
        ],
        other => vec![other],
    };
    let mut selected_raw: Option<RawFrame> = None;
    let mut selected_backend: Option<CaptureBackend> = None;

    for candidate in order {
        let started = Instant::now();
        let result = capture_once(hwnd, candidate, timeout, &mut wgc);
        let elapsed_ms = started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64;
        match result {
            Ok(raw) => {
                let stats = analyze_rgba(&raw.rgba, raw.width, raw.height);
                let issues = frame_issues(&stats, raw.fresh, expected_size, None);
                let hard_error = issues.iter().any(|i| {
                    matches!(
                        i.code,
                        IssueCode::InvalidFrame | IssueCode::BlackFrame | IssueCode::SolidFrame
                    )
                });
                let attempt = CaptureAttempt {
                    backend: candidate.as_str().to_string(),
                    ok: !hard_error,
                    elapsed_ms,
                    fresh: Some(raw.fresh),
                    width: Some(raw.width),
                    height: Some(raw.height),
                    frame_stats: Some(stats.clone()),
                    error_code: issues
                        .iter()
                        .find(|i| i.is_error())
                        .map(|i| i.code.as_str().to_string()),
                    error_message: issues
                        .iter()
                        .find(|i| i.is_error())
                        .map(|i| i.message.clone()),
                    issues: issues.clone(),
                };
                report.attempts.push(attempt);
                if hard_error {
                    if backend != CaptureBackend::Auto {
                        report.issues.extend(issues);
                        report.width = Some(raw.width);
                        report.height = Some(raw.height);
                        report.frame_stats = Some(stats);
                        report.selected_backend = Some(candidate.as_str().to_string());
                        report.first_frame_ms = Some(elapsed_ms);
                    }
                    continue;
                }
                report.samples.push(CaptureSample {
                    index: 0,
                    backend: candidate.as_str().to_string(),
                    elapsed_ms,
                    fresh: raw.fresh,
                    sha256: stats.sha256.clone(),
                    is_black: stats.is_black,
                    is_solid_color: stats.is_solid_color,
                    width: raw.width,
                    height: raw.height,
                });
                report.selected_backend = Some(candidate.as_str().to_string());
                report.first_frame_ms = Some(started_all.elapsed().as_millis() as u64);
                report.width = Some(raw.width);
                report.height = Some(raw.height);
                report.frame_stats = Some(stats);
                report.issues.extend(issues);
                selected_backend = Some(candidate);
                selected_raw = Some(raw);
                break;
            }
            Err(err) => {
                let issue = SurfaceIssue::error(err.code, err.message.clone())
                    .with_detail(err.detail.clone().unwrap_or(json!(null)));
                report.attempts.push(CaptureAttempt {
                    backend: candidate.as_str().to_string(),
                    ok: false,
                    elapsed_ms,
                    fresh: None,
                    width: None,
                    height: None,
                    frame_stats: None,
                    error_code: Some(err.code.as_str().to_string()),
                    error_message: Some(err.message),
                    issues: vec![issue.clone()],
                });
                report.issues.push(issue);
                if backend != CaptureBackend::Auto {
                    break;
                }
            }
        }
    }

    let Some(chosen) = selected_backend else {
        return (None, report);
    };
    report.ok = true;

    let mut fresh_count = report.samples.iter().filter(|s| s.fresh).count() as u32;
    if sample_count > 1 {
        for index in 1..sample_count {
            let started = Instant::now();
            match capture_once(hwnd, chosen, timeout, &mut wgc) {
                Ok(raw) => {
                    let elapsed_ms = started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64;
                    let stats = analyze_rgba(&raw.rgba, raw.width, raw.height);
                    let old_size = report.width.zip(report.height);
                    let issues = frame_issues(&stats, raw.fresh, expected_size, old_size);
                    if let Some(issue) = issues.iter().find(|i| i.code == IssueCode::SizeChanged) {
                        report.issues.push(issue.clone());
                    }
                    if raw.fresh {
                        fresh_count += 1;
                    }
                    report.samples.push(CaptureSample {
                        index,
                        backend: chosen.as_str().to_string(),
                        elapsed_ms,
                        fresh: raw.fresh,
                        sha256: stats.sha256.clone(),
                        is_black: stats.is_black,
                        is_solid_color: stats.is_solid_color,
                        width: raw.width,
                        height: raw.height,
                    });
                    if stats.is_black || stats.is_solid_color || !stats.valid_rgba {
                        report.ok = false;
                        report.issues.extend(
                            issues
                                .into_iter()
                                .filter(|i| i.is_error() || i.code == IssueCode::BlackFrame),
                        );
                        break;
                    }
                }
                Err(err) => {
                    report.ok = false;
                    report.issues.push(
                        SurfaceIssue::error(err.code, err.message.clone())
                            .with_detail(err.detail.unwrap_or(json!(null))),
                    );
                    break;
                }
            }
        }
    }
    if fresh_count == 0 {
        let total_ms = started_all.elapsed().as_millis() as u64;
        if total_ms >= 5000 {
            report.issues.push(SurfaceIssue::warning(
                IssueCode::FrameStalled,
                format!("no fresh frame arrived across {sample_count} samples in {total_ms} ms"),
            ));
        } else if !report
            .issues
            .iter()
            .any(|i| i.code == IssueCode::FrameNotFresh || i.code == IssueCode::FrameStalled)
        {
            report.issues.push(SurfaceIssue::warning(
                IssueCode::FrameNotFresh,
                "backend returned cached frames during sampling (window content did not change)",
            ));
        }
    }
    (selected_raw, report)
}

// ---------------------------------------------------------------------------
// Input PoC: window messages + Windows touch injection
// ---------------------------------------------------------------------------

fn lparam_client_point(x: i32, y: i32) -> LPARAM {
    LPARAM((((y as u32 & 0xFFFF) << 16) | (x as u32 & 0xFFFF)) as isize)
}

/// Send a mouse click to a window through PostMessage (does not move the real cursor).
pub fn post_message_tap(hwnd: HWND, x: i32, y: i32) -> Result<(), CaptureError> {
    let lp = lparam_client_point(x, y);
    unsafe {
        PostMessageW(Some(hwnd), WM_MOUSEMOVE, WPARAM(0), lp).map_err(|e| {
            CaptureError::from_windows(IssueCode::InputNotDelivered, "PostMessage WM_MOUSEMOVE", e)
        })?;
        PostMessageW(Some(hwnd), WM_LBUTTONDOWN, WPARAM(1), lp).map_err(|e| {
            CaptureError::from_windows(
                IssueCode::InputNotDelivered,
                "PostMessage WM_LBUTTONDOWN",
                e,
            )
        })?;
        PostMessageW(Some(hwnd), WM_LBUTTONUP, WPARAM(0), lp).map_err(|e| {
            CaptureError::from_windows(IssueCode::InputNotDelivered, "PostMessage WM_LBUTTONUP", e)
        })?;
    }
    Ok(())
}

fn touch_flags(flags: windows::Win32::UI::Input::Pointer::POINTER_FLAGS) -> POINTER_INFO {
    POINTER_INFO {
        pointerType: PT_TOUCH,
        pointerId: 0,
        frameId: 0,
        pointerFlags: flags,
        hwndTarget: HWND::default(),
        ..Default::default()
    }
}

fn touch_info(screen_x: i32, screen_y: i32, down: bool) -> POINTER_TOUCH_INFO {
    let flags = if down {
        POINTER_FLAG_DOWN | POINTER_FLAG_INRANGE | POINTER_FLAG_INCONTACT
    } else {
        POINTER_FLAG_UP | POINTER_FLAG_INRANGE
    };
    let contact = RECT {
        left: screen_x - 2,
        top: screen_y - 2,
        right: screen_x + 2,
        bottom: screen_y + 2,
    };
    POINTER_TOUCH_INFO {
        pointerInfo: touch_flags(flags),
        touchFlags: 0,
        // Windows requires contact area, orientation and pressure masks on every injected touch.
        touchMask: TOUCH_MASK_CONTACTAREA | TOUCH_MASK_ORIENTATION | TOUCH_MASK_PRESSURE,
        rcContact: contact,
        rcContactRaw: contact,
        orientation: 90,
        pressure: if down { 32000 } else { 0 },
    }
}

/// Digitizer capability metrics reported by Windows before any touch-injection API is called.
pub fn digitizer_metrics() -> (i32, i32) {
    unsafe {
        (
            GetSystemMetrics(SM_DIGITIZER),
            GetSystemMetrics(SM_MAXIMUMTOUCHES),
        )
    }
}

static BASELINE_DIGITIZER: OnceLock<(i32, i32)> = OnceLock::new();

/// Baseline digitizer metrics captured before `InitializeTouchInjection` so a synthetic touch
/// injection session does not mask the machine's native digitizer capability.
pub fn baseline_digitizer_metrics() -> (i32, i32) {
    *BASELINE_DIGITIZER.get_or_init(digitizer_metrics)
}

fn touch_inject_error(action: &str, err: windows::core::Error) -> CaptureError {
    let hresult = err.code().0;
    let (digitizer, max_touches) = baseline_digitizer_metrics();
    if hresult == windows::Win32::Foundation::E_INVALIDARG.0 && digitizer == 0 {
        return CaptureError::new(
            IssueCode::DriverOrServiceRequired,
            format!(
                "{action}: Windows reported no native touch digitizer before initialization (SM_DIGITIZER={digitizer}, SM_MAXIMUMTOUCHES={max_touches}); InjectTouchInput still failed with E_INVALIDARG, so a touch digitizer or virtual HID touch device/driver is required (not installed): {err}"
            ),
        )
        .with_detail(json!({
            "backend": action,
            "hresult": format!("0x{:08X}", hresult as u32),
            "sm_digitizer_before_init": digitizer,
            "sm_maximum_touches_before_init": max_touches,
            "requires": "virtual HID touch digitizer or driver (not installed by this PoC)",
        }));
    }
    let code = if hresult == windows::Win32::Foundation::E_ACCESSDENIED.0 {
        IssueCode::PermissionDenied
    } else {
        IssueCode::InputNotDelivered
    };
    CaptureError::from_windows(code, action, err)
}

/// Inject a single touch contact at physical screen coordinates (does not move the mouse cursor).
/// Uses `InitializeTouchInjection` once per process; no driver install is required by this code.
pub fn touch_inject_tap(screen_x: i32, screen_y: i32) -> Result<(), CaptureError> {
    let _ = baseline_digitizer_metrics();
    static TOUCH_INIT: OnceLock<Result<(), String>> = OnceLock::new();
    let init = TOUCH_INIT.get_or_init(|| unsafe {
        InitializeTouchInjection(1, TOUCH_FEEDBACK_NONE).map_err(|e| format!("{e}"))
    });
    if let Err(err) = init {
        return Err(CaptureError::new(
            IssueCode::Unsupported,
            format!("InitializeTouchInjection failed: {err}"),
        )
        .with_detail(json!({"error": err})));
    }
    let down = touch_info(screen_x, screen_y, true);
    let up = touch_info(screen_x, screen_y, false);
    if let Err(e) = unsafe { InjectTouchInput(&[down]) } {
        return Err(touch_inject_error("InjectTouchInput(down)", e));
    }
    std::thread::sleep(Duration::from_millis(40));
    if let Err(e) = unsafe { InjectTouchInput(&[up]) } {
        return Err(touch_inject_error("InjectTouchInput(up)", e));
    }
    Ok(())
}

/// Point a coordinate at a target window/client point, verifying it is actually on the target
/// window and not covered by a foreign window. Refuses with `InputBlocked` otherwise.
pub fn resolve_safe_client_point(
    hwnd: HWND,
    snapshot: &WindowSnapshot,
    x: i32,
    y: i32,
) -> Result<(i32, i32), CaptureError> {
    if !point_in_client(
        x,
        y,
        snapshot.geometry.client_width,
        snapshot.geometry.client_height,
    ) {
        return Err(CaptureError::new(
            IssueCode::InputBlocked,
            format!(
                "client point ({x},{y}) is outside {}x{} client area",
                snapshot.geometry.client_width, snapshot.geometry.client_height
            ),
        ));
    }
    let origin = [
        snapshot.geometry.client_rect[0],
        snapshot.geometry.client_rect[1],
    ];
    let screen = client_to_screen(origin, [x, y]);
    let hit = window_at_screen_point(screen[0], screen[1]);
    if hit.0.is_null() || !hwnd_is_same(hit, root_window(hwnd)) {
        return Err(CaptureError::new(
            IssueCode::InputBlocked,
            format!(
                "screen point ({},{}) is covered by another window (hwnd={})",
                screen[0],
                screen[1],
                u64_from_hwnd(hit)
            ),
        )
        .with_detail(json!({"screen_point": screen, "top_hwnd": u64_from_hwnd(hit)})));
    }
    Ok((screen[0], screen[1]))
}

/// Execute one guarded input tap on a target window. `allow_send` must be explicitly true.
/// `before_rgba` may be passed to compute a response estimate once the caller fills in the
/// after-frame via [`apply_after_frame`].
#[allow(clippy::too_many_arguments)]
pub fn input_tap_probe(
    hwnd: HWND,
    snapshot: &WindowSnapshot,
    x: i32,
    y: i32,
    channel: &str,
    allow_send: bool,
    before_rgba: Option<(&[u8], u32, u32)>,
) -> InputReport {
    let cursor_before = cursor_position();
    let mut report = InputReport {
        input_channel: channel.to_string(),
        requested_client_point: [x, y],
        screen_point: [0, 0],
        target_hwnd: Some(snapshot.hwnd),
        target_process: Some(snapshot.process_name.clone()),
        window_from_point_is_target: false,
        cursor_before,
        cursor_after: cursor_before,
        cursor_moved: false,
        cursor_delta: [0, 0],
        delivered: false,
        was_foreground: snapshot.focused,
        frame_before_sha256: before_rgba.map(|(rgba, w, h)| analyze_rgba(rgba, w, h).sha256),
        frame_after_sha256: None,
        frame_mean_abs_diff: None,
        frame_changed_ratio: None,
        target_responded: None,
        notes: Vec::new(),
        issues: Vec::new(),
    };
    if !allow_send {
        report.issues.push(SurfaceIssue::error(
            IssueCode::InputBlocked,
            "input send requires explicit --allow-send (dry-run by default)",
        ));
        return report;
    }
    match resolve_safe_client_point(hwnd, snapshot, x, y) {
        Ok((sx, sy)) => {
            report.screen_point = [sx, sy];
            report.window_from_point_is_target = true;
        }
        Err(err) => {
            report.issues.push(
                SurfaceIssue::error(err.code, err.message)
                    .with_detail(err.detail.unwrap_or(json!(null))),
            );
            return report;
        }
    }
    let result = match channel {
        "postmessage" => post_message_tap(hwnd, x, y),
        "touch" | "touch-inject" | "inject" => {
            touch_inject_tap(report.screen_point[0], report.screen_point[1])
        }
        other => Err(CaptureError::new(
            IssueCode::Unsupported,
            format!("unknown input channel `{other}`; use postmessage or touch"),
        )),
    };
    match result {
        Ok(()) => {
            report.delivered = true;
        }
        Err(err) => {
            report.issues.push(
                SurfaceIssue::error(err.code, err.message)
                    .with_detail(err.detail.unwrap_or(json!(null))),
            );
            return report;
        }
    }
    std::thread::sleep(Duration::from_millis(350));
    report.cursor_after = cursor_position();
    report.cursor_delta = [
        report.cursor_after[0] - report.cursor_before[0],
        report.cursor_after[1] - report.cursor_before[1],
    ];
    report.cursor_moved = report.cursor_delta != [0, 0];

    report.notes.push(
        "delivered means the OS accepted the input call; target_responded is inferred from frame diff when before/after frames are captured".to_string(),
    );
    if !unsafe { IsWindow(Some(hwnd)) }.as_bool() {
        report.issues.push(SurfaceIssue::error(
            IssueCode::WindowLost,
            "target window disappeared after input",
        ));
    }
    report
}

/// Compare before/after buffers and fill frame diff fields.
pub fn apply_after_frame_pair(
    report: &mut InputReport,
    before: &[u8],
    after: &[u8],
    width: u32,
    height: u32,
) {
    let after_stats = analyze_rgba(after, width, height);
    report.frame_after_sha256 = Some(after_stats.sha256);
    let diff = mean_abs_diff(before, after, width, height);
    let ratio = changed_pixel_ratio(before, after, width, height, 12);
    report.frame_mean_abs_diff = diff;
    report.frame_changed_ratio = ratio;
    if let Some(diff) = diff {
        let changed = ratio.unwrap_or(0.0) > 0.002 || diff > 2.0;
        report.target_responded = Some(changed);
        if !changed {
            report.notes.push(
                "no significant frame change observed; this does not prove the game accepted the input".to_string(),
            );
        }
    }
}

static SELFTEST_DOWN_COUNT: AtomicU32 = AtomicU32::new(0);
static SELFTEST_UP_COUNT: AtomicU32 = AtomicU32::new(0);
static SELFTEST_POINTER_DOWN_COUNT: AtomicU32 = AtomicU32::new(0);
static SELFTEST_POINTER_UP_COUNT: AtomicU32 = AtomicU32::new(0);

unsafe extern "system" fn selftest_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_LBUTTONDOWN => {
            SELFTEST_DOWN_COUNT.fetch_add(1, Ordering::SeqCst);
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            SELFTEST_UP_COUNT.fetch_add(1, Ordering::SeqCst);
            LRESULT(0)
        }
        WM_POINTERDOWN => {
            SELFTEST_POINTER_DOWN_COUNT.fetch_add(1, Ordering::SeqCst);
            LRESULT(0)
        }
        WM_POINTERUP => {
            SELFTEST_POINTER_UP_COUNT.fetch_add(1, Ordering::SeqCst);
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SelftestChannelResult {
    pub channel: String,
    pub delivered: bool,
    pub down_messages: u32,
    pub up_messages: u32,
    pub pointer_down_messages: u32,
    pub pointer_up_messages: u32,
    pub cursor_before: [i32; 2],
    pub cursor_after: [i32; 2],
    pub cursor_moved: bool,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_code: Option<IssueCode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_detail: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InputSelftestReport {
    pub window_hwnd: u64,
    pub window_class: String,
    pub client_size: [u32; 2],
    pub window_from_point_is_self: bool,
    pub sm_digitizer: i32,
    pub sm_maximum_touches: i32,
    pub sm_digitizer_after_touch_init: i32,
    pub sm_maximum_touches_after_touch_init: i32,
    pub postmessage: SelftestChannelResult,
    pub touch_inject: SelftestChannelResult,
    pub real_cursor_moved: bool,
    pub notes: Vec<String>,
}

fn pump_messages_for(duration: Duration) {
    let deadline = Instant::now() + duration;
    while Instant::now() < deadline {
        let mut msg = MSG::default();
        while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
            unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        std::thread::sleep(Duration::from_millis(4));
    }
}

/// Self-test window: verifies that both PostMessage and InjectTouchInput arrive without moving
/// the real mouse cursor. Only touches a PoC-owned temporary window (never the game).
pub fn run_input_selftest() -> Result<InputSelftestReport, MaaError> {
    let (sm_digitizer, sm_maximum_touches) = baseline_digitizer_metrics();
    unsafe {
        let module = GetModuleHandleW(None)
            .map_err(|e| maa_device(IssueCode::Unsupported, format!("GetModuleHandleW: {e}")))?;
        let hinstance = windows::Win32::Foundation::HINSTANCE(module.0);
        let class_name_wide = wide_string("MaaPcPocInputSelftest");
        let class_name_pcw = PCWSTR::from_raw(class_name_wide.as_ptr());
        let wc = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(selftest_wndproc),
            hInstance: hinstance,
            lpszClassName: class_name_pcw,
            ..Default::default()
        };
        let atom = RegisterClassW(&wc);
        if atom == 0 {
            return Err(maa_device(
                IssueCode::Unsupported,
                "RegisterClassW failed for self-test window",
            ));
        }
        let title_wide = wide_string("MaaPcPocInputSelftest");
        let title_pcw = PCWSTR::from_raw(title_wide.as_ptr());
        let hwnd = match CreateWindowExW(
            WS_EX_NOACTIVATE | WS_EX_TOPMOST,
            class_name_pcw,
            title_pcw,
            WS_OVERLAPPEDWINDOW | WS_VISIBLE,
            40,
            40,
            420,
            320,
            None,
            None,
            Some(hinstance),
            None,
        ) {
            Ok(hwnd) => hwnd,
            Err(e) => {
                let _ = UnregisterClassW(class_name_pcw, Some(hinstance));
                return Err(maa_device(
                    IssueCode::Unsupported,
                    format!("CreateWindowExW self-test window: {e}"),
                ));
            }
        };
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            40,
            40,
            420,
            320,
            SWP_NOACTIVATE | SWP_SHOWWINDOW,
        );
        pump_messages_for(Duration::from_millis(150));

        let snapshot = snapshot_window(hwnd)
            .ok_or_else(|| maa_device(IssueCode::WindowLost, "self-test window snapshot failed"))?;
        let width = snapshot.geometry.client_width;
        let height = snapshot.geometry.client_height;
        let local_x = (width / 2) as i32;
        let local_y = (height / 2) as i32;
        let screen = client_to_screen(
            [
                snapshot.geometry.client_rect[0],
                snapshot.geometry.client_rect[1],
            ],
            [local_x, local_y],
        );
        let hit = window_at_screen_point(screen[0], screen[1]);
        let window_from_point_is_self = hwnd_is_same(hit, hwnd);

        // --- PostMessage channel ---
        let cursor_before = cursor_position();
        SELFTEST_DOWN_COUNT.store(0, Ordering::SeqCst);
        SELFTEST_UP_COUNT.store(0, Ordering::SeqCst);
        SELFTEST_POINTER_DOWN_COUNT.store(0, Ordering::SeqCst);
        SELFTEST_POINTER_UP_COUNT.store(0, Ordering::SeqCst);
        let pm_result = post_message_tap(hwnd, local_x, local_y);
        pump_messages_for(Duration::from_millis(200));
        let cursor_after_pm = cursor_position();
        let pm_down = SELFTEST_DOWN_COUNT.load(Ordering::SeqCst);
        let pm_up = SELFTEST_UP_COUNT.load(Ordering::SeqCst);
        let (pm_error_code, pm_error_detail, pm_error_message) = match &pm_result {
            Ok(()) => (None, None, None),
            Err(e) => (Some(e.code), e.detail.clone(), Some(e.message.clone())),
        };
        let postmessage = SelftestChannelResult {
            channel: "postmessage".to_string(),
            delivered: pm_result.is_ok(),
            down_messages: pm_down,
            up_messages: pm_up,
            pointer_down_messages: SELFTEST_POINTER_DOWN_COUNT.load(Ordering::SeqCst),
            pointer_up_messages: SELFTEST_POINTER_UP_COUNT.load(Ordering::SeqCst),
            cursor_before,
            cursor_after: cursor_after_pm,
            cursor_moved: cursor_after_pm != cursor_before,
            ok: pm_result.is_ok() && pm_down >= 1 && pm_up >= 1 && cursor_after_pm == cursor_before,
            error: pm_error_message,
            error_code: pm_error_code,
            error_detail: pm_error_detail,
        };

        // --- Windows touch injection channel ---
        let cursor_before_touch = cursor_position();
        SELFTEST_DOWN_COUNT.store(0, Ordering::SeqCst);
        SELFTEST_UP_COUNT.store(0, Ordering::SeqCst);
        SELFTEST_POINTER_DOWN_COUNT.store(0, Ordering::SeqCst);
        SELFTEST_POINTER_UP_COUNT.store(0, Ordering::SeqCst);
        let touch_result = touch_inject_tap(screen[0], screen[1]);
        pump_messages_for(Duration::from_millis(500));
        let cursor_after_touch = cursor_position();
        let touch_down = SELFTEST_DOWN_COUNT.load(Ordering::SeqCst);
        let touch_up = SELFTEST_UP_COUNT.load(Ordering::SeqCst);
        let pointer_down = SELFTEST_POINTER_DOWN_COUNT.load(Ordering::SeqCst);
        let pointer_up = SELFTEST_POINTER_UP_COUNT.load(Ordering::SeqCst);
        let touch_delivered = touch_result.is_ok();
        let touch_received = touch_down >= 1 || pointer_down >= 1;
        let touch_up_received = touch_up >= 1 || pointer_up >= 1;
        let (touch_error_code, touch_error_detail, touch_error_message) = match &touch_result {
            Ok(()) => (None, None, None),
            Err(e) => (Some(e.code), e.detail.clone(), Some(e.message.clone())),
        };
        let touch_inject = SelftestChannelResult {
            channel: "touch_inject".to_string(),
            delivered: touch_delivered,
            down_messages: touch_down,
            up_messages: touch_up,
            pointer_down_messages: pointer_down,
            pointer_up_messages: pointer_up,
            cursor_before: cursor_before_touch,
            cursor_after: cursor_after_touch,
            cursor_moved: cursor_after_touch != cursor_before_touch,
            ok: touch_delivered
                && touch_received
                && touch_up_received
                && cursor_after_touch == cursor_before_touch,
            error: touch_error_message,
            error_code: touch_error_code,
            error_detail: touch_error_detail,
        };
        let real_cursor_moved = postmessage.cursor_moved || touch_inject.cursor_moved;
        let (sm_digitizer_after_touch_init, sm_maximum_touches_after_touch_init) =
            digitizer_metrics();

        let _ = DestroyWindow(hwnd);
        let _ = UnregisterClassW(class_name_pcw, Some(hinstance));

        Ok(InputSelftestReport {
            window_hwnd: u64_from_hwnd(hwnd),
            window_class: "MaaPcPocInputSelftest".to_string(),
            client_size: [width, height],
            window_from_point_is_self,
            sm_digitizer,
            sm_maximum_touches,
            sm_digitizer_after_touch_init,
            sm_maximum_touches_after_touch_init,
            postmessage,
            touch_inject,
            real_cursor_moved,
            notes: vec![
                "both channels target a temporary PoC-owned Win32 window at (40,40,420,320)".to_string(),
                "touch injection is promoted to mouse messages for classic Win32 windows unless the app handles WM_POINTER*".to_string(),
                format!(
                    "digitizer metrics before touch init: SM_DIGITIZER={sm_digitizer}, SM_MAXIMUMTOUCHES={sm_maximum_touches}; after InitializeTouchInjection: SM_DIGITIZER={sm_digitizer_after_touch_init}, SM_MAXIMUMTOUCHES={sm_maximum_touches_after_touch_init}. InitializeTouchInjection reported a synthetic digitizer but InjectTouchInput still returned E_INVALIDARG; a virtual HID touch device/driver or touch-enabled system is required (not installed)"
                ),
            ],
        })
    }
}

// ---------------------------------------------------------------------------
// Window state transitions: minimize / offscreen with guaranteed restore
// ---------------------------------------------------------------------------

struct RestoreGuard {
    hwnd: HWND,
    original_rect: [i32; 4],
    was_minimized: bool,
    active: bool,
}

impl RestoreGuard {
    fn new(hwnd: HWND, snapshot: &WindowSnapshot) -> Self {
        Self {
            hwnd,
            original_rect: snapshot.geometry.window_rect,
            was_minimized: snapshot.minimized,
            active: true,
        }
    }

    fn restore_now(&mut self) {
        if !self.active {
            return;
        }
        self.active = false;
        unsafe {
            if self.was_minimized {
                let _ = ShowWindow(self.hwnd, SW_SHOWMINNOACTIVE);
            } else {
                let _ = ShowWindow(self.hwnd, SW_RESTORE);
            }
            let _ = SetWindowPos(
                self.hwnd,
                None,
                self.original_rect[0],
                self.original_rect[1],
                self.original_rect[2],
                self.original_rect[3],
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
            let _ = ShowWindow(self.hwnd, SW_SHOW);
        }
    }
}

impl Drop for RestoreGuard {
    fn drop(&mut self) {
        self.restore_now();
    }
}

/// PoC-owned topmost overlay used only for the `occlude` state test; destroyed on drop.
struct OccluderGuard {
    hwnd: HWND,
    class_name: Vec<u16>,
    hinstance: windows::Win32::Foundation::HINSTANCE,
}

unsafe extern "system" fn occluder_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

impl OccluderGuard {
    fn new(target: &WindowSnapshot) -> Result<Self, MaaError> {
        let module = unsafe { GetModuleHandleW(None) }
            .map_err(|e| maa_device(IssueCode::CaptureFailed, format!("GetModuleHandleW: {e}")))?;
        let hinstance = windows::Win32::Foundation::HINSTANCE(module.0);
        let class_name = wide_string("MaaPcPocOccluderOverlay");
        let class_pcw = PCWSTR::from_raw(class_name.as_ptr());
        let wc = WNDCLASSW {
            lpfnWndProc: Some(occluder_wndproc),
            hInstance: hinstance,
            lpszClassName: class_pcw,
            ..Default::default()
        };
        if unsafe { RegisterClassW(&wc) } == 0 {
            return Err(maa_device(
                IssueCode::CaptureFailed,
                "RegisterClassW failed for PoC occluder overlay",
            ));
        }
        let title = wide_string("MaaPcPocOccluderOverlay");
        let client = target.geometry.client_rect;
        let width = ((client[2] as f64 * 0.7).round() as i32).max(200);
        let height = ((client[3] as f64 * 0.7).round() as i32).max(150);
        let hwnd = match unsafe {
            CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                class_pcw,
                PCWSTR::from_raw(title.as_ptr()),
                WS_POPUP | WS_VISIBLE,
                client[0],
                client[1],
                width,
                height,
                None,
                None,
                Some(hinstance),
                None,
            )
        } {
            Ok(hwnd) => hwnd,
            Err(e) => {
                let _ = unsafe { UnregisterClassW(class_pcw, Some(hinstance)) };
                return Err(maa_device(
                    IssueCode::CaptureFailed,
                    format!("create occluder window: {e}"),
                ));
            }
        };
        let guard = Self {
            hwnd,
            class_name,
            hinstance,
        };
        unsafe {
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        }
        if let Err(e) = unsafe {
            SetWindowPos(
                hwnd,
                Some(HWND_TOPMOST),
                client[0],
                client[1],
                width,
                height,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            )
        } {
            return Err(maa_device(
                IssueCode::CaptureFailed,
                format!("SetWindowPos occluder overlay: {e}"),
            ));
        }
        Ok(guard)
    }
}

impl Drop for OccluderGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.hwnd);
            let _ = UnregisterClassW(
                PCWSTR::from_raw(self.class_name.as_ptr()),
                Some(self.hinstance),
            );
        }
    }
}

/// Save RGBA bytes as PNG (no metadata/sensitive content).
pub fn save_rgba_png(path: &Path, rgba: &[u8], width: u32, height: u32) -> Result<(), MaaError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    image::save_buffer(path, rgba, width, height, image::ColorType::Rgba8)
        .map_err(|e| MaaError::new(MaaCode::Io, format!("save {}: {e}", path.display())))
}

/// Test minimized/offscreen/occluded behavior with a real WGC capture while restoring the
/// window unconditionally. Only the target window is moved/minimized and the overlay is a
/// PoC-owned temporary window; no unrelated window is touched.
pub fn run_window_state_test(
    hwnd: HWND,
    mode: &str,
    save_dir: Option<&Path>,
) -> Result<WindowStateTestReport, MaaError> {
    let before = snapshot_window(hwnd)
        .ok_or_else(|| maa_device(IssueCode::WindowLost, "target window no longer exists"))?;
    let mut restore = RestoreGuard::new(hwnd, &before);
    let mut wgc = WgcCapturer::new(hwnd)
        .map_err(|e| maa_device(e.code, format!("WGC init: {}", e.message)))?;
    let before_raw = wgc.capture(Duration::from_millis(1500)).ok();
    let captured_before = before_raw.is_some();
    let mut frame_before_path = None;
    if let (Some(dir), Some(raw)) = (save_dir, &before_raw) {
        let p = dir.join(format!("state-{mode}-before.png"));
        save_rgba_png(&p, &raw.rgba, raw.width, raw.height)?;
        frame_before_path = Some(p.display().to_string());
    }

    let mut occluder: Option<OccluderGuard> = None;
    match mode {
        "minimize" => unsafe {
            let _ = ShowWindow(hwnd, windows::Win32::UI::WindowsAndMessaging::SW_MINIMIZE);
        },
        "offscreen" => {
            let vs = before.virtual_screen;
            let off_x = vs[0] + vs[2] + 200;
            let off_y = vs[1] + 120;
            unsafe {
                SetWindowPos(
                    hwnd,
                    None,
                    off_x,
                    off_y,
                    before.geometry.window_rect[2],
                    before.geometry.window_rect[3],
                    SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
                )
            }
            .map_err(|e| {
                maa_device(
                    IssueCode::CaptureFailed,
                    format!("SetWindowPos offscreen: {e}"),
                )
            })?;
        }
        "occlude" => {
            occluder = Some(OccluderGuard::new(&before)?);
        }
        other => {
            return Err(maa_invalid(format!(
                "unknown state-test mode `{other}`; use minimize, offscreen or occlude"
            )));
        }
    }
    std::thread::sleep(Duration::from_millis(700));
    let during = snapshot_window(hwnd)
        .ok_or_else(|| maa_device(IssueCode::WindowLost, "window lost during state test"))?;

    // Ask WGC directly, bypassing the minimized preflight, to see whether new frames still arrive.
    let during_frame = wgc.capture(Duration::from_millis(1200));
    let mut frame_during_path = None;
    let (fresh_frame_during_change, frame_during_stats, during_issue) = match &during_frame {
        Ok(raw) => {
            let stats = analyze_rgba(&raw.rgba, raw.width, raw.height);
            if let Some(dir) = save_dir {
                let p = dir.join(format!("state-{mode}-during.png"));
                save_rgba_png(&p, &raw.rgba, raw.width, raw.height)?;
                frame_during_path = Some(p.display().to_string());
            }
            (raw.fresh, Some(stats), None)
        }
        Err(err) => (
            false,
            None,
            Some(SurfaceIssue::error(err.code, err.message.clone())),
        ),
    };

    // Always destroy the PoC overlay before restoring and measuring `after_restore`.
    drop(occluder.take());
    // Restore now so `after_restore` reflects the restored state even if later steps fail.
    restore.restore_now();
    std::thread::sleep(Duration::from_millis(500));
    let after_restore = snapshot_window(hwnd);
    let after_frame = wgc.capture(Duration::from_millis(1500)).ok();
    let captured_after_restore = after_frame.as_ref().is_some_and(|f| f.fresh);
    let mut frame_after_path = None;
    if let (Some(dir), Some(raw)) = (save_dir, &after_frame) {
        let p = dir.join(format!("state-{mode}-after.png"));
        save_rgba_png(&p, &raw.rgba, raw.width, raw.height)?;
        frame_after_path = Some(p.display().to_string());
    }
    let restored = after_restore.as_ref().is_some_and(|s| {
        s.visible
            && !s.minimized
            && s.geometry.window_rect == before.geometry.window_rect
            && (mode != "occlude" || s.occluded_points == 0)
    });

    let mut issues = Vec::new();
    if mode == "minimize" {
        if !during.minimized {
            issues.push(SurfaceIssue::warning(
                IssueCode::Unsupported,
                "window did not report minimized state during test",
            ));
        }
        if !fresh_frame_during_change {
            issues.push(SurfaceIssue::warning(
                IssueCode::FrameStalled,
                "no fresh WGC frame arrived while minimized (rendering suspended)",
            ));
        }
    } else if mode == "offscreen" {
        let expected_off_x = before.virtual_screen[0] + before.virtual_screen[2] + 200;
        if during.geometry.window_rect[0] < expected_off_x - 100 {
            issues.push(SurfaceIssue::warning(
                IssueCode::Unsupported,
                "window was clamped back toward the desktop instead of staying fully offscreen",
            ));
        }
        if !fresh_frame_during_change {
            issues.push(SurfaceIssue::warning(
                IssueCode::FrameStalled,
                "no fresh WGC frame arrived while fully offscreen",
            ));
        }
    } else if mode == "occlude" {
        if during.occluded_points == 0 {
            issues.push(SurfaceIssue::warning(
                IssueCode::Unsupported,
                "PoC overlay window did not register as covering the target client area",
            ));
        }
        if !fresh_frame_during_change {
            issues.push(SurfaceIssue::warning(
                IssueCode::FrameStalled,
                "no fresh WGC frame arrived while the target was partially occluded",
            ));
        }
    }
    if let Some(issue) = during_issue {
        issues.push(SurfaceIssue::warning(issue.code, issue.message));
    }
    if !restored {
        issues.push(SurfaceIssue::error(
            IssueCode::CaptureFailed,
            "window was not restored to its original visible geometry / uncovered state",
        ));
    }
    Ok(WindowStateTestReport {
        mode: mode.to_string(),
        target_hwnd: before.hwnd,
        process_name: before.process_name.clone(),
        before,
        during,
        after_restore,
        captured_before,
        fresh_frame_during_change,
        frame_during_change_sha256: frame_during_stats.as_ref().map(|s| s.sha256.clone()),
        frame_during_change_is_black: frame_during_stats.as_ref().map(|s| s.is_black),
        frame_during_change_is_solid: frame_during_stats.as_ref().map(|s| s.is_solid_color),
        captured_after_restore,
        restored,
        issues,
        report_path: None,
        frame_before_path,
        frame_during_path,
        frame_after_path,
    })
}

// ---------------------------------------------------------------------------
// Surface facet adapter (PoC-only, not registered with core)
// ---------------------------------------------------------------------------

/// PoC adapter implementing the Stage 1 surface facets. Not used by `maa-core`; it exists to
/// prove a PC window can sit behind the same `FrameSource`/`InputSink`/`Supervisor`/
/// `SurfaceLifecycle` traits without touching the default ADB provider.
pub struct PcWindowSurface {
    hwnd_raw: u64,
    input_channel: String,
    connected: std::sync::atomic::AtomicBool,
    wgc: std::sync::Mutex<Option<WgcCapturer>>,
    last_success: std::sync::Mutex<Option<Instant>>,
    health: std::sync::Mutex<FrameSourceHealth>,
    frame_counter: AtomicU32,
}

impl PcWindowSurface {
    pub fn new(hwnd: u64, input_channel: &str) -> Result<Self, MaaError> {
        let hwnd = hwnd_from_u64(hwnd);
        if snapshot_window(hwnd).is_none() {
            return Err(maa_device(
                IssueCode::WindowLost,
                "target window does not exist",
            ));
        }
        Ok(Self {
            hwnd_raw: u64_from_hwnd(hwnd),
            input_channel: input_channel.to_string(),
            connected: std::sync::atomic::AtomicBool::new(true),
            wgc: std::sync::Mutex::new(None),
            last_success: std::sync::Mutex::new(None),
            health: std::sync::Mutex::new(FrameSourceHealth {
                connected: true,
                ..Default::default()
            }),
            frame_counter: AtomicU32::new(0),
        })
    }

    fn hwnd(&self) -> HWND {
        hwnd_from_u64(self.hwnd_raw)
    }

    pub fn into_session(self, process_name: &str, pid: u32) -> Result<SurfaceSession, MaaError> {
        let snapshot = snapshot_window(self.hwnd())
            .ok_or_else(|| maa_device(IssueCode::WindowLost, "target window missing"))?;
        let info = SurfaceInfo {
            surface_id: format!("pc-window-poc:{}:{}", process_name, snapshot.hwnd),
            provider: "pc-window-poc".to_string(),
            address: Some(format!("hwnd:0x{:X}", snapshot.hwnd)),
            geometry: SurfaceGeometry {
                width: snapshot.geometry.client_width,
                height: snapshot.geometry.client_height,
                dpi: Some(snapshot.geometry.dpi),
            },
            capabilities: SurfaceCapabilities {
                capture: true,
                input_tap: true,
                input_swipe: false,
                input_key: false,
                supervisor: true,
            },
        };
        let _ = pid;
        let shared = std::sync::Arc::new(self);
        Ok(SurfaceSession::new(
            info,
            shared.clone(),
            shared.clone(),
            shared.clone(),
            shared,
        ))
    }

    fn capture_raw(&self) -> Result<RawFrame, MaaError> {
        let hwnd = self.hwnd();
        let snapshot = snapshot_window(hwnd)
            .ok_or_else(|| maa_device(IssueCode::WindowLost, "window no longer exists"))?;
        if !snapshot.visible {
            return Err(maa_device(IssueCode::WindowHidden, "window hidden"));
        }
        if snapshot.minimized {
            return Err(maa_device(IssueCode::WindowMinimized, "window minimized"));
        }
        let mut guard = self.wgc.lock().unwrap();
        if guard.is_none() {
            let capturer = WgcCapturer::new(hwnd).map_err(|e| maa_device(e.code, e.message))?;
            *guard = Some(capturer);
        }
        let result = guard
            .as_mut()
            .expect("WGC capturer present")
            .capture(Duration::from_millis(1200))
            .map_err(|e| maa_device(e.code, e.message));
        drop(guard);
        match &result {
            Ok(_) => {
                self.last_success.lock().unwrap().replace(Instant::now());
                let mut h = self.health.lock().unwrap();
                h.captures += 1;
                h.consecutive_failures = 0;
                h.connected = true;
            }
            Err(_) => {
                let mut h = self.health.lock().unwrap();
                h.failures += 1;
                h.consecutive_failures += 1;
            }
        }
        result
    }
}

impl FrameSource for PcWindowSurface {
    fn capture(&self) -> Result<Frame, MaaError> {
        if !self.connected.load(Ordering::SeqCst) {
            return Err(maa_device(IssueCode::WindowLost, "surface disconnected"));
        }
        let started = Instant::now();
        let raw = self.capture_raw()?;
        let ms = started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64;
        {
            let mut h = self.health.lock().unwrap();
            h.last_capture_ms = Some(ms);
            h.last_frame_width = Some(raw.width);
            h.last_frame_height = Some(raw.height);
        }
        let id = format!(
            "pc-window-{}",
            self.frame_counter.fetch_add(1, Ordering::SeqCst)
        );
        Ok(raw.into_frame(id))
    }

    fn health(&self) -> FrameSourceHealth {
        let mut h = self.health.lock().unwrap().clone();
        h.connected = self.connected.load(Ordering::SeqCst);
        h.last_frame_age_ms = self
            .last_success
            .lock()
            .unwrap()
            .map(|t| t.elapsed().as_millis().min(u128::from(u64::MAX)) as u64);
        h
    }
}

impl InputSink for PcWindowSurface {
    fn tap(&self, x: f64, y: f64) -> Result<(), MaaError> {
        let hwnd = self.hwnd();
        let snapshot = snapshot_window(hwnd)
            .ok_or_else(|| maa_device(IssueCode::WindowLost, "window no longer exists"))?;
        let ix = x.round() as i32;
        let iy = y.round() as i32;
        let (sx, sy) = resolve_safe_client_point(hwnd, &snapshot, ix, iy)
            .map_err(|e| maa_device(e.code, e.message))?;
        match self.input_channel.as_str() {
            "postmessage" => {
                post_message_tap(hwnd, ix, iy).map_err(|e| maa_device(e.code, e.message))
            }
            _ => touch_inject_tap(sx, sy).map_err(|e| maa_device(e.code, e.message)),
        }
    }

    fn swipe(&self, _from: (f64, f64), _to: (f64, f64), _duration_ms: u64) -> Result<(), MaaError> {
        Err(MaaError::new(
            MaaCode::InvalidParams,
            "swipe is not implemented in stage 2 PoC",
        )
        .context(json!({"reason_code": "unsupported_capability", "capability": "input:swipe"})))
    }
}

impl Supervisor for PcWindowSurface {
    fn supervise(&self) -> SupervisorReport {
        let health = self.health();
        let snapshot = snapshot_window(self.hwnd());
        let (connected, window_state) = match snapshot {
            Some(snapshot) => (
                self.connected.load(Ordering::SeqCst) && snapshot.visible && !snapshot.minimized,
                WindowState {
                    visibility: if snapshot.minimized {
                        WindowVisibility::Minimized
                    } else if snapshot.visible {
                        WindowVisibility::Visible
                    } else {
                        WindowVisibility::Hidden
                    },
                    focus: if snapshot.focused {
                        WindowFocus::Focused
                    } else {
                        WindowFocus::Unfocused
                    },
                    minimized: Some(snapshot.minimized),
                },
            ),
            None => (
                false,
                WindowState {
                    visibility: WindowVisibility::Hidden,
                    focus: WindowFocus::Unknown,
                    minimized: None,
                },
            ),
        };
        let frame_stalled = health.last_frame_age_ms.is_some_and(|age| age >= 5000);
        let state = if !connected {
            SurfaceAvailability::Disconnected
        } else if health.consecutive_failures > 0 || frame_stalled {
            SurfaceAvailability::Degraded
        } else {
            SurfaceAvailability::Ready
        };
        SupervisorReport {
            state,
            connected,
            window: window_state,
            black_frame: None,
            frame_stalled,
            last_frame_age_ms: health.last_frame_age_ms,
            consecutive_capture_failures: health.consecutive_failures,
            cancel_requested: false,
        }
    }
}

impl SurfaceLifecycle for PcWindowSurface {
    fn is_connected(&self) -> bool {
        self.connected.load(Ordering::SeqCst)
    }

    fn disconnect(&self) {
        self.connected.store(false, Ordering::SeqCst);
        if let Ok(mut guard) = self.wgc.lock() {
            *guard = None;
        }
    }
}

/// Convenience helper for `--json-out` and tests: returns the PoC surface geometry baseline.
pub fn baseline_note() -> &'static str {
    "PC surface PoC targets a 1280x720 client area; no multi-resolution normalization or scaling is performed"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backend_parse_round_trip() {
        assert_eq!(CaptureBackend::parse("auto"), Some(CaptureBackend::Auto));
        assert_eq!(CaptureBackend::parse("WGC"), Some(CaptureBackend::Wgc));
        assert_eq!(
            CaptureBackend::parse("printwindow"),
            Some(CaptureBackend::PrintWindow)
        );
        assert_eq!(
            CaptureBackend::parse("bitblt"),
            Some(CaptureBackend::BitBlt)
        );
        assert_eq!(CaptureBackend::parse("nope"), None);
    }

    #[test]
    fn process_name_extraction() {
        assert_eq!(
            process_name_from_path(r"D:\Games\Arknights\Arknights.exe"),
            "Arknights.exe"
        );
        assert_eq!(process_name_from_path("Arknights.exe"), "Arknights.exe");
    }

    #[test]
    fn touch_info_sets_contact_flags() {
        let info = touch_info(100, 200, true);
        assert_eq!(info.pointerInfo.pointerType, PT_TOUCH);
        assert!(info.pointerInfo.pointerFlags.contains(POINTER_FLAG_DOWN));
        assert!(info
            .pointerInfo
            .pointerFlags
            .contains(POINTER_FLAG_INCONTACT));
        assert_eq!(info.rcContact.left, 98);
        assert_eq!(info.rcContact.right, 102);
        let up = touch_info(100, 200, false);
        assert!(up.pointerInfo.pointerFlags.contains(POINTER_FLAG_UP));
    }

    #[test]
    fn lparam_encodes_client_point() {
        let lp = lparam_client_point(0x1234, 0x5678);
        let raw = lp.0 as u32;
        assert_eq!(raw & 0xFFFF, 0x1234);
        assert_eq!((raw >> 16) & 0xFFFF, 0x5678);
    }
}
