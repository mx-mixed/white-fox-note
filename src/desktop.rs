mod fit;

use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::{
    cell::Cell,
    io,
    mem::size_of,
    ptr::{null, null_mut},
    sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed},
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM},
    Graphics::Gdi::{
        AC_SRC_ALPHA, AC_SRC_OVER, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION,
        ClientToScreen, CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC,
        DeleteObject, GetMonitorInfoW, MONITOR_DEFAULTTOPRIMARY, MONITORINFOEXW, MonitorFromPoint,
        SelectObject,
    },
    System::LibraryLoader::GetModuleHandleW,
    UI::{
        HiDpi::GetDpiForWindow,
        Shell::{
            ABE_LEFT, ABM_NEW, ABM_QUERYPOS, ABM_REMOVE, ABM_SETPOS, ABN_POSCHANGED, APPBARDATA,
            DefSubclassProc, RemoveWindowSubclass, SHAppBarMessage, SetWindowSubclass,
        },
        WindowsAndMessaging::*,
    },
};

const BAR_MESSAGE: u32 = WM_APP + 17;
const BAR_WIDTH: i32 = 216;
static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);
static BAR_CHANGED: AtomicBool = AtomicBool::new(false);
static SHELL_RESTARTED: AtomicBool = AtomicBool::new(false);

pub fn hwnd(window: &slint::Window) -> Option<HWND> {
    match window.window_handle().window_handle().ok()?.as_raw() {
        RawWindowHandle::Win32(handle) => Some(handle.hwnd.get() as HWND),
        _ => None,
    }
}

fn tool_style(style: u32) -> u32 {
    (style & !WS_EX_APPWINDOW) | WS_EX_TOOLWINDOW
}

unsafe extern "system" fn tool_window_proc(
    handle: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    _: usize,
) -> LRESULT {
    // winit rewrites the extended styles when hiding and showing an existing HWND.
    if message == WM_STYLECHANGING && wparam as i32 == GWL_EXSTYLE {
        let styles = unsafe { &mut *(lparam as *mut STYLESTRUCT) };
        styles.styleNew = tool_style(styles.styleNew);
    } else if message == WM_NCDESTROY {
        unsafe { RemoveWindowSubclass(handle, Some(tool_window_proc), id) };
    }
    unsafe { DefSubclassProc(handle, message, wparam, lparam) }
}

pub fn tool_window(handle: HWND, owner: HWND) {
    unsafe {
        let style = GetWindowLongW(handle, GWL_EXSTYLE) as u32;
        let desired = tool_style(style);
        // Slint can defer HWND creation until after show(). The shell removes an
        // existing taskbar button only while the original style is still active.
        let restore = style != desired && IsWindowVisible(handle) != 0;
        let active = restore && GetForegroundWindow() == handle;
        if restore {
            ShowWindow(handle, SW_HIDE);
        }
        SetWindowSubclass(handle, Some(tool_window_proc), 1, 0);
        if style != desired {
            SetWindowLongW(handle, GWL_EXSTYLE, desired as i32);
        }
        if !owner.is_null() && GetWindow(handle, GW_OWNER) != owner {
            SetWindowLongPtrW(handle, GWLP_HWNDPARENT, owner as isize);
        }
        if restore {
            ShowWindow(handle, if active { SW_SHOW } else { SW_SHOWNOACTIVATE });
        }
    }
}

pub fn rect(handle: HWND) -> Option<RECT> {
    let mut bounds = RECT::default();
    (unsafe { GetWindowRect(handle, &mut bounds) } != 0).then_some(bounds)
}

pub fn scale(handle: HWND, dip: i32) -> i32 {
    let dpi = unsafe { GetDpiForWindow(handle) }.max(96);
    (dip * dpi as i32 + 48) / 96
}

pub fn place(handle: HWND, bounds: RECT, show: bool) -> bool {
    let flags = SWP_NOACTIVATE | if show { SWP_SHOWWINDOW } else { 0 };
    (unsafe {
        SetWindowPos(
            handle,
            HWND_TOPMOST,
            bounds.left,
            bounds.top,
            bounds.right - bounds.left,
            bounds.bottom - bounds.top,
            flags,
        )
    }) != 0
}

pub fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(Some(0)).collect()
}

pub fn cursor() -> Option<POINT> {
    let mut point = POINT::default();
    (unsafe { GetCursorPos(&mut point) } != 0).then_some(point)
}

pub fn client_origin(handle: HWND) -> Option<POINT> {
    let mut point = POINT::default();
    (unsafe { ClientToScreen(handle, &mut point) } != 0).then_some(point)
}

/// A click-through surface that can be moved without repainting its bitmap.
pub struct LayeredWindow {
    handle: HWND,
    position: POINT,
}

impl LayeredWindow {
    pub fn new(bounds: &RECT, paint: impl FnOnce(&mut [u32])) -> Option<Self> {
        let width = bounds.right - bounds.left;
        let height = bounds.bottom - bounds.top;
        if width <= 0 || height <= 0 {
            return None;
        }
        let handle = unsafe {
            CreateWindowExW(
                WS_EX_LAYERED | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TRANSPARENT,
                wide("STATIC").as_ptr(),
                null(),
                WS_POPUP,
                bounds.left,
                bounds.top,
                width,
                height,
                null_mut(),
                null_mut(),
                null_mut(),
                null(),
            )
        };
        if handle.is_null() {
            return None;
        }
        let window = Self {
            handle,
            position: POINT {
                x: bounds.left,
                y: bounds.top,
            },
        };
        let dc = unsafe { CreateCompatibleDC(null_mut()) };
        if dc.is_null() {
            return None;
        }
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut pixels = null_mut();
        let bitmap =
            unsafe { CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut pixels, null_mut(), 0) };
        if bitmap.is_null() {
            unsafe { DeleteDC(dc) };
            return None;
        }
        paint(unsafe {
            std::slice::from_raw_parts_mut(pixels.cast(), width as usize * height as usize)
        });
        let ok = unsafe {
            let previous = SelectObject(dc, bitmap);
            let painted = UpdateLayeredWindow(
                handle,
                null_mut(),
                &window.position,
                &SIZE {
                    cx: width,
                    cy: height,
                },
                dc,
                &POINT::default(),
                0,
                &BLENDFUNCTION {
                    BlendOp: AC_SRC_OVER as u8,
                    BlendFlags: 0,
                    SourceConstantAlpha: 255,
                    AlphaFormat: AC_SRC_ALPHA as u8,
                },
                ULW_ALPHA,
            ) != 0;
            SelectObject(dc, previous);
            DeleteObject(bitmap);
            DeleteDC(dc);
            painted
                && SetWindowPos(
                    handle,
                    HWND_TOPMOST,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOACTIVATE | SWP_SHOWWINDOW | SWP_NOMOVE | SWP_NOSIZE,
                ) != 0
        };
        ok.then_some(window)
    }

    pub fn move_to(&mut self, position: POINT) {
        if (self.position.x, self.position.y) == (position.x, position.y) {
            return;
        }
        let moved = unsafe {
            SetWindowPos(
                self.handle,
                null_mut(),
                position.x,
                position.y,
                0,
                0,
                SWP_NOACTIVATE | SWP_NOZORDER | SWP_NOSIZE,
            )
        } != 0;
        if moved {
            self.position = position;
        }
    }
}

impl Drop for LayeredWindow {
    fn drop(&mut self) {
        unsafe { DestroyWindow(self.handle) };
    }
}

pub fn left_down() -> bool {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON};
    (unsafe { GetAsyncKeyState(i32::from(VK_LBUTTON)) }) < 0
}

pub fn foreground(handle: HWND) {
    unsafe { SetForegroundWindow(handle) };
}

// The software renderer presents an opaque client area. Keep mouse input and
// the live menu on its rounded face, with the shadow on a click-through layer.
pub fn clip_menu(handle: HWND, face: RECT, radius: i32) -> bool {
    use windows_sys::Win32::Graphics::Gdi::{CreateRoundRectRgn, SetWindowRgn};
    unsafe {
        // winit normally hides its caption via WM_NCCALCSIZE. With a custom
        // window region Windows can still paint it on activation.
        let style = GetWindowLongPtrW(handle, GWL_STYLE) as u32;
        SetWindowLongPtrW(
            handle,
            GWL_STYLE,
            ((style & !WS_OVERLAPPEDWINDOW) | WS_POPUP) as isize,
        );
        let extended = GetWindowLongPtrW(handle, GWL_EXSTYLE) as u32;
        SetWindowLongPtrW(handle, GWL_EXSTYLE, (extended & !WS_EX_WINDOWEDGE) as isize);
        SetWindowPos(
            handle,
            null_mut(),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
        );
        let region = CreateRoundRectRgn(
            face.left,
            face.top,
            face.right + 1,
            face.bottom + 1,
            2 * radius,
            2 * radius,
        );
        if region.is_null() {
            return false;
        }
        if SetWindowRgn(handle, region, 1) == 0 {
            DeleteObject(region);
            return false;
        }
        true
    }
}

pub fn detach_window(handle: HWND) {
    if !handle.is_null() {
        unsafe { SetWindowLongPtrW(handle, GWLP_HWNDPARENT, 0) };
    }
}

#[test]
fn tool_window_keeps_taskbar_exclusion_when_the_backend_reapplies_styles() {
    unsafe {
        let handle = CreateWindowExW(
            WS_EX_APPWINDOW,
            wide("STATIC").as_ptr(),
            null(),
            WS_POPUP,
            0,
            0,
            1,
            1,
            null_mut(),
            null_mut(),
            null_mut(),
            null(),
        );
        assert!(!handle.is_null());
        tool_window(handle, null_mut());
        let replacement = WS_EX_APPWINDOW | WS_EX_NOACTIVATE;
        SetWindowLongW(handle, GWL_EXSTYLE, replacement as i32);
        let style = GetWindowLongW(handle, GWL_EXSTYLE) as u32;
        let visible = IsWindowVisible(handle);
        DestroyWindow(handle);
        assert_eq!(visible, 0);
        assert_eq!(style & WS_EX_APPWINDOW, 0);
        assert_ne!(style & WS_EX_TOOLWINDOW, 0);
        assert_ne!(style & WS_EX_NOACTIVATE, 0);
    }
}

thread_local! {
    static POPUP_WINDOWS: Cell<(HWND, HWND)> = const { Cell::new((null_mut(), null_mut())) };
    static DISMISS_POPUP: Cell<bool> = const { Cell::new(false) };
    static LABEL_MENU: Cell<HWND> = const { Cell::new(null_mut()) };
    static DISMISS_MENU: Cell<bool> = const { Cell::new(false) };
}

pub struct ClickAway(HHOOK);

impl ClickAway {
    pub fn watch(sidebar: HWND, popup: HWND) -> Self {
        POPUP_WINDOWS.set((sidebar, popup));
        Self(unsafe {
            SetWindowsHookExW(
                WH_MOUSE_LL,
                Some(watch_click),
                GetModuleHandleW(null_mut()),
                0,
            )
        })
    }

    pub fn take_dismissal(&self) -> bool {
        DISMISS_POPUP.replace(false)
    }

    pub fn set_menu(&self, handle: HWND) {
        LABEL_MENU.set(handle);
        DISMISS_MENU.set(false);
    }

    pub fn menu_dismissed(&self) -> bool {
        let handle = LABEL_MENU.get();
        !handle.is_null()
            && (DISMISS_MENU.replace(false) || unsafe { GetForegroundWindow() } != handle)
    }
}

impl Drop for ClickAway {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                UnhookWindowsHookEx(self.0);
            }
        }
        POPUP_WINDOWS.set((null_mut(), null_mut()));
        DISMISS_POPUP.set(false);
        self.set_menu(null_mut());
    }
}

unsafe extern "system" fn watch_click(code: i32, message: WPARAM, event: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32
        && matches!(
            message as u32,
            WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN
        )
    {
        let point = unsafe { (*(event as *const MSLLHOOKSTRUCT)).pt };
        let (sidebar, popup) = POPUP_WINDOWS.get();
        // Sidebar actions decide whether to dismiss the current panel or replace it.
        let hit = unsafe { GetAncestor(WindowFromPoint(point), GA_ROOT) };
        let menu = LABEL_MENU.get();
        if !menu.is_null() && hit != menu {
            DISMISS_MENU.set(true);
        }
        let owned_by_popup = !hit.is_null() && unsafe { GetWindow(hit, GW_OWNER) } == popup;
        if !popup.is_null() && hit != sidebar && hit != popup && hit != menu && !owned_by_popup {
            DISMISS_POPUP.set(true);
        }
    }
    // The target window still receives the original click.
    unsafe { CallNextHookEx(null_mut(), code, message, event) }
}

fn monitor() -> io::Result<MONITORINFOEXW> {
    let mut info = MONITORINFOEXW::default();
    info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
    let ok = unsafe {
        let primary = MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY);
        GetMonitorInfoW(primary, &mut info.monitorInfo)
    };
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(info)
    }
}

pub fn work_area() -> io::Result<RECT> {
    Ok(monitor()?.monitorInfo.rcWork)
}

#[derive(Clone, Copy)]
pub enum PanelAnchor {
    Top,
    Label(f32),
    SidebarBottom,
}

impl PanelAnchor {
    pub fn bounds(
        self,
        sidebar: RECT,
        area: RECT,
        height_dip: i32,
        scale: impl Fn(i32) -> i32,
    ) -> RECT {
        let width = scale(368).min(area.right - area.left);
        let height = scale(height_dip).min(area.bottom - area.top);
        let left = sidebar.right.min(area.right - width);
        let requested_top = match self {
            Self::Top => area.top + scale(12),
            Self::Label(y) => sidebar.top + scale(y.round() as i32),
            Self::SidebarBottom => sidebar.bottom - height,
        };
        let top = requested_top.clamp(area.top, area.bottom - height);
        RECT {
            left,
            top,
            right: left + width,
            bottom: top + height,
        }
    }
}

pub struct Bar {
    handle: HWND,
    registered: bool,
    observed: Option<([i32; 4], [i32; 4], i32, bool)>,
    bounds: RECT,
    fitter: fit::Fitter,
    visible: bool,
    edge_since: Option<Instant>,
    left_since: Option<Instant>,
    retry_at: Instant,
}

impl Bar {
    pub fn new(handle: HWND) -> Self {
        tool_window(handle, null_mut());
        unsafe {
            TASKBAR_CREATED.store(
                RegisterWindowMessageW(wide("TaskbarCreated").as_ptr()),
                Relaxed,
            );
            SetWindowSubclass(handle, Some(bar_proc), 1, 0);
        }
        Self {
            handle,
            registered: false,
            observed: None,
            bounds: RECT::default(),
            fitter: fit::Fitter::default(),
            visible: true,
            edge_since: None,
            left_since: None,
            retry_at: Instant::now(),
        }
    }

    pub fn handle(&self) -> HWND {
        self.handle
    }

    pub fn work_area_hint(&self, auto_hide: bool) -> &'static str {
        if auto_hide {
            "自动隐藏时应用可使用整个屏幕"
        } else if !self.registered {
            "等待 Windows 分配侧栏空间"
        } else if self.fitter.running() {
            "已为侧栏预留空间，支持的无边框全屏窗口会适应右侧工作区"
        } else {
            "已为侧栏预留空间，未能启用无边框窗口调整"
        }
    }

    pub fn update(
        &mut self,
        auto_hide: bool,
        panel: Option<HWND>,
        keep_open: bool,
    ) -> io::Result<bool> {
        let info = monitor()?;
        let area = info.monitorInfo.rcWork;
        let screen = info.monitorInfo.rcMonitor;
        let width = scale(self.handle, BAR_WIDTH).min((area.right - screen.left - 1).max(1));
        let now = Instant::now();
        if SHELL_RESTARTED.swap(false, Relaxed) {
            self.registered = false;
            self.observed = None;
        }
        let previous_mode = self.observed.map(|(_, _, _, mode)| mode);
        let observed = (coords(screen), coords(area), width, auto_hide);
        let dirty = BAR_CHANGED.swap(false, Relaxed) || self.observed != Some(observed);
        if auto_hide {
            self.release();
        } else if !self.registered && now >= self.retry_at {
            self.retry_at = now + Duration::from_secs(1);
            let mut data = self.appbar();
            self.registered = unsafe { SHAppBarMessage(ABM_NEW, &mut data) } != 0;
            self.observed = None;
        }

        if dirty || self.observed.is_none() {
            let mut bounds = RECT {
                left: area.left,
                top: area.top,
                right: area.left + width,
                bottom: area.bottom,
            };
            if self.registered {
                let mut data = self.appbar();
                data.rc = RECT {
                    left: screen.left,
                    top: screen.top,
                    right: screen.left + width,
                    bottom: screen.bottom,
                };
                unsafe {
                    SHAppBarMessage(ABM_QUERYPOS, &mut data);
                    data.rc.right = data.rc.left + width;
                    if SHAppBarMessage(ABM_SETPOS, &mut data) != 0 {
                        bounds = data.rc;
                    } else {
                        self.release();
                    }
                }
            }
            self.observed = Some(observed);
            if coords(bounds) != coords(self.bounds) {
                self.bounds = bounds;
                if !place(self.handle, bounds, false) {
                    return Err(io::Error::last_os_error());
                }
            }
        }

        if self.registered {
            let mut usable = area;
            usable.left = usable.left.max(self.bounds.right);
            self.fitter.update(screen, usable);
        }
        if !auto_hide || keep_open {
            self.set_visible(true);
            self.edge_since = None;
            self.left_since = None;
            return Ok(false);
        }

        if previous_mode != Some(true) {
            self.set_visible(false);
            self.edge_since = None;
            self.left_since = None;
            return Ok(true);
        }
        let mut pointer = POINT::default();
        if unsafe { GetCursorPos(&mut pointer) } == 0 {
            return Ok(false);
        }
        if self.visible {
            let over_panel = panel
                .and_then(rect)
                .is_some_and(|bounds| contains(bounds, pointer));
            if contains(self.bounds, pointer) || over_panel {
                self.left_since = None;
            } else if now.duration_since(*self.left_since.get_or_insert(now))
                >= Duration::from_millis(420)
            {
                self.set_visible(false);
                self.edge_since = None;
                return Ok(true);
            }
        } else if pointer.x >= screen.left
            && pointer.x < screen.left + 3
            && pointer.y >= self.bounds.top
            && pointer.y < self.bounds.bottom
        {
            if now.duration_since(*self.edge_since.get_or_insert(now)) >= Duration::from_millis(170)
            {
                self.set_visible(true);
                self.left_since = None;
            }
        } else {
            self.edge_since = None;
        }
        Ok(!self.visible)
    }

    pub fn position_panel(
        &self,
        panel: HWND,
        anchor: PanelAnchor,
        height_dip: i32,
    ) -> io::Result<()> {
        let area = monitor()?.monitorInfo.rcWork;
        let bounds = anchor.bounds(self.bounds, area, height_dip, |dip| scale(self.handle, dip));
        if rect(panel).is_some_and(|current| coords(current) == coords(bounds))
            || place(panel, bounds, true)
        {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }

    fn appbar(&self) -> APPBARDATA {
        APPBARDATA {
            cbSize: size_of::<APPBARDATA>() as u32,
            hWnd: self.handle,
            uCallbackMessage: BAR_MESSAGE,
            uEdge: ABE_LEFT,
            ..APPBARDATA::default()
        }
    }

    fn set_visible(&mut self, visible: bool) {
        if visible != self.visible {
            if visible {
                unsafe {
                    ShowWindow(self.handle, SW_SHOWNOACTIVATE);
                    SetWindowPos(
                        self.handle,
                        HWND_TOPMOST,
                        0,
                        0,
                        0,
                        0,
                        SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                    );
                }
            } else {
                unsafe {
                    ShowWindow(self.handle, SW_HIDE);
                }
            }
            self.visible = visible;
        }
    }

    fn release(&mut self) {
        if self.registered {
            unsafe {
                SHAppBarMessage(ABM_REMOVE, &mut self.appbar());
            }
            self.registered = false;
            self.fitter.release();
        }
    }
}

impl Drop for Bar {
    fn drop(&mut self) {
        self.release();
        unsafe {
            RemoveWindowSubclass(self.handle, Some(bar_proc), 1);
        }
    }
}

fn coords(bounds: RECT) -> [i32; 4] {
    [bounds.left, bounds.top, bounds.right, bounds.bottom]
}

fn contains(bounds: RECT, point: POINT) -> bool {
    point.x >= bounds.left
        && point.x < bounds.right
        && point.y >= bounds.top
        && point.y < bounds.bottom
}

unsafe extern "system" fn bar_proc(
    handle: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _: usize,
    _: usize,
) -> LRESULT {
    if message == BAR_MESSAGE && wparam == ABN_POSCHANGED as usize {
        BAR_CHANGED.store(true, Relaxed);
    } else if message == TASKBAR_CREATED.load(Relaxed) && message != 0 {
        SHELL_RESTARTED.store(true, Relaxed);
    }
    unsafe { DefSubclassProc(handle, message, wparam, lparam) }
}
