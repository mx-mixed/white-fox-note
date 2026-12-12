//! Supplement the shell AppBar for windows that ignore the reserved work area.
//! Only move qualifying top-level windows, never change styles, focus or z-order.
use super::{coords, rect};
use std::{
    collections::HashMap,
    mem::size_of,
    ptr::null_mut,
    sync::mpsc::{self, Receiver, RecvTimeoutError, Sender},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, RECT},
    Graphics::{
        Dwm::{DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute},
        Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONULL, MONITORINFO, MonitorFromWindow},
    },
    UI::WindowsAndMessaging::*,
};

type Bounds = [i32; 4];

#[derive(Clone, Copy, PartialEq, Eq)]
struct Layout {
    screen: Bounds,
    work: Bounds,
}

#[derive(Default)]
pub(super) struct Fitter {
    worker: Option<(Sender<Layout>, JoinHandle<()>)>,
    current: Option<Layout>,
}

impl Fitter {
    pub(super) fn running(&self) -> bool {
        self.worker.is_some()
    }

    pub(super) fn update(&mut self, screen: RECT, work: RECT) {
        let layout = Layout {
            screen: coords(screen),
            work: coords(work),
        };
        if work.left >= work.right || work.top >= work.bottom {
            self.release();
            return;
        }
        if self.current == Some(layout) {
            return;
        }
        self.current = Some(layout);
        if let Some((sender, _)) = &self.worker
            && sender.send(layout).is_ok()
        {
            return;
        }
        let (sender, receiver) = mpsc::channel();
        self.worker = thread::Builder::new()
            .name("work-area".into())
            .spawn(move || run(layout, receiver))
            .ok()
            .map(|handle| (sender, handle));
    }

    pub(super) fn release(&mut self) {
        self.current = None;
        if let Some((sender, worker)) = self.worker.take() {
            drop(sender);
            let _ = worker.join();
        }
    }
}

impl Drop for Fitter {
    fn drop(&mut self) {
        self.release();
    }
}

#[derive(Clone, Copy, Hash, PartialEq, Eq)]
struct WindowId {
    hwnd: HWND,
    pid: u32,
    thread: u32,
}

impl WindowId {
    fn read(hwnd: HWND) -> Option<Self> {
        let mut pid = 0;
        let thread = unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
        (thread != 0 && pid > 4 && pid != std::process::id()).then_some(Self { hwnd, pid, thread })
    }

    fn eligible(self) -> bool {
        let hwnd = self.hwnd;
        unsafe {
            if IsWindowVisible(hwnd) == 0
                || IsIconic(hwnd) != 0
                || hwnd == GetShellWindow()
                || !GetWindow(hwnd, GW_OWNER).is_null()
                || GetWindowLongPtrW(hwnd, GWL_STYLE) as u32 & WS_CHILD != 0
                || GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32
                    & (WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT | WS_EX_TOPMOST)
                    != 0
                || GetWindowTextLengthW(hwnd) == 0
            {
                return false;
            }
            let mut cloaked = 0u32;
            DwmGetWindowAttribute(
                hwnd,
                DWMWA_CLOAKED as u32,
                (&mut cloaked as *mut u32).cast(),
                size_of::<u32>() as u32,
            );
            if cloaked != 0 {
                return false;
            }
            let mut name = [0u16; 64];
            let n = GetClassNameW(hwnd, name.as_mut_ptr(), name.len() as i32);
            n > 0
                && !matches!(
                    String::from_utf16_lossy(&name[..n as usize]).as_str(),
                    "Progman"
                        | "WorkerW"
                        | "Shell_TrayWnd"
                        | "Shell_SecondaryTrayWnd"
                        | "#32768"
                        | "tooltips_class32"
                        | "SysShadow"
                )
        }
    }
}

fn layout_of(hwnd: HWND) -> Option<Layout> {
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    let monitor = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONULL) };
    if monitor.is_null() || unsafe { GetMonitorInfoW(monitor, &mut info) } == 0 {
        return None;
    }
    Some(Layout {
        screen: coords(info.rcMonitor),
        work: coords(info.rcWork),
    })
}

fn near(a: Bounds, b: Bounds) -> bool {
    a.into_iter().zip(b).all(|(x, y)| x.abs_diff(y) <= 3)
}

// GetWindowRect can include invisible resizing borders. Align the visible
// frame with rcWork without removing that non-client space.
fn outer_for(outer: Bounds, visible: Bounds, destination: Bounds) -> Bounds {
    std::array::from_fn(|i| destination[i] + (outer[i] - visible[i]).clamp(-64, 64))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Maximized,
    Fullscreen,
}

struct State {
    outer: Bounds,
    visible: Bounds,
    kind: Kind,
}

impl State {
    fn read(hwnd: HWND) -> Option<Self> {
        let kind = if unsafe { IsZoomed(hwnd) } != 0 {
            Kind::Maximized
        } else if unsafe { GetWindowLongPtrW(hwnd, GWL_STYLE) } as u32 & WS_CAPTION == 0 {
            Kind::Fullscreen
        } else {
            return None;
        };
        let outer = coords(rect(hwnd)?);
        let mut frame = RECT::default();
        let ok = unsafe {
            DwmGetWindowAttribute(
                hwnd,
                DWMWA_EXTENDED_FRAME_BOUNDS as u32,
                (&mut frame as *mut RECT).cast(),
                size_of::<RECT>() as u32,
            )
        } == 0;
        let visible = if ok && frame.right > frame.left && frame.bottom > frame.top {
            coords(frame)
        } else {
            outer
        };
        Some(Self {
            outer,
            visible,
            kind,
        })
    }

    fn candidate(&self, layout: Layout, previous: Option<&Adjusted>) -> bool {
        if previous.is_some_and(|p| p.kind == self.kind && near(p.applied, self.outer)) {
            return true;
        }
        match self.kind {
            Kind::Fullscreen => near(self.visible, layout.screen),
            Kind::Maximized => {
                self.visible[0] < layout.work[0] - 3
                    && self.visible[2] > layout.work[0]
                    && self.visible[3] > layout.work[1]
            }
        }
    }
}

fn move_window(hwnd: HWND, [left, top, right, bottom]: Bounds) -> bool {
    right > left
        && bottom > top
        && unsafe {
            SetWindowPos(
                hwnd,
                null_mut(),
                left,
                top,
                right - left,
                bottom - top,
                SWP_NOZORDER
                    | SWP_NOOWNERZORDER
                    | SWP_NOACTIVATE
                    | SWP_ASYNCWINDOWPOS
                    | SWP_NOSENDCHANGING,
            )
        } != 0
}

struct Adjusted {
    kind: Kind,
    applied: Bounds,
    next_attempt: Instant,
    attempts: u8,
}

impl Adjusted {
    fn restore(&self, hwnd: HWND, layout: Layout) {
        let Some(state) = State::read(hwnd) else {
            return;
        };
        // Respect an application that exited fullscreen or was moved manually.
        if self.kind != state.kind || !near(state.outer, self.applied) {
            return;
        }
        let target = match self.kind {
            Kind::Fullscreen => layout.screen,
            Kind::Maximized => layout.work,
        };
        if !near(state.visible, target) {
            move_window(hwnd, outer_for(state.outer, state.visible, target));
        }
    }
}

unsafe extern "system" fn collect(hwnd: HWND, context: LPARAM) -> i32 {
    if let Some(id) = WindowId::read(hwnd) {
        // EnumWindows invokes us synchronously on the worker thread.
        unsafe { (&mut *(context as *mut Vec<WindowId>)).push(id) };
    }
    1
}

fn run(mut layout: Layout, changes: Receiver<Layout>) {
    let mut adjusted = HashMap::<WindowId, Adjusted>::new();
    let mut windows = Vec::<WindowId>::new();
    loop {
        windows.clear();
        unsafe {
            EnumWindows(
                Some(collect),
                (&mut windows as *mut Vec<WindowId>) as LPARAM,
            )
        };
        adjusted.retain(|id, _| WindowId::read(id.hwnd) == Some(*id));
        for &id in &windows {
            let hwnd = id.hwnd;
            if !id.eligible() {
                continue;
            }
            let Some(state) = State::read(hwnd) else {
                adjusted.remove(&id);
                continue;
            };
            if !state.candidate(layout, adjusted.get(&id))
                || !layout_of(hwnd).is_some_and(|l| l.screen == layout.screen)
            {
                adjusted.remove(&id);
                continue;
            }
            if near(state.visible, layout.work) {
                continue;
            }
            let target = outer_for(state.outer, state.visible, layout.work);
            if near(state.outer, target) {
                continue;
            }
            let now = Instant::now();
            let previous = adjusted
                .get(&id)
                .filter(|last| last.kind == state.kind && last.applied == target);
            if previous.is_some_and(|last| last.attempts >= 4 || now < last.next_attempt) {
                continue;
            }
            let attempts = previous.map_or(1, |last| last.attempts + 1);
            if WindowId::read(hwnd) == Some(id) && move_window(hwnd, target) {
                adjusted.insert(
                    id,
                    Adjusted {
                        kind: state.kind,
                        applied: target,
                        next_attempt: now + Duration::from_secs(2),
                        attempts,
                    },
                );
            }
        }
        match changes.recv_timeout(Duration::from_millis(240)) {
            Ok(next) => layout = next,
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
    for (id, entry) in adjusted {
        if WindowId::read(id.hwnd) == Some(id)
            && id.eligible()
            && let Some(current) = layout_of(id.hwnd)
        {
            entry.restore(id.hwnd, current);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layout() -> Layout {
        Layout {
            screen: [0, 0, 1920, 1080],
            work: [216, 0, 1920, 1040],
        }
    }

    #[test]
    fn only_expanded_windows_on_the_managed_screen_are_candidates() {
        let bounds = layout();
        let state = |visible| State {
            outer: visible,
            visible,
            kind: Kind::Fullscreen,
        };
        assert!(state(bounds.screen).candidate(bounds, None));
        assert!(!state([15, 150, 900, 700]).candidate(bounds, None));
        assert!(!state([1920, 0, 3840, 1080]).candidate(bounds, None));
        assert!(!state(bounds.work).candidate(bounds, None));
        let change = Adjusted {
            kind: Kind::Fullscreen,
            applied: bounds.work,
            next_attempt: Instant::now(),
            attempts: 1,
        };
        assert!(state(bounds.work).candidate(bounds, Some(&change)));
        assert!(!state([300, 0, 1024, 800]).candidate(bounds, Some(&change)));
        assert_eq!(
            outer_for([-8, -8, 1928, 1048], [0, 0, 1920, 1040], bounds.work),
            [208, -8, 1928, 1048]
        );
    }

    #[test]
    fn real_popup_restores_only_when_its_fitted_bounds_are_unchanged() {
        use std::ptr::null;
        let hwnd = unsafe {
            CreateWindowExW(
                0,
                super::super::wide("STATIC").as_ptr(),
                null(),
                WS_POPUP,
                0,
                0,
                660,
                480,
                null_mut(),
                null_mut(),
                null_mut(),
                null(),
            )
        };
        assert!(!hwnd.is_null());
        struct Fixture(HWND);
        impl Drop for Fixture {
            fn drop(&mut self) {
                unsafe {
                    DestroyWindow(self.0);
                }
            }
        }
        let _fixture = Fixture(hwnd);
        assert!(
            WindowId::read(hwnd).is_none(),
            "the sidebar must never fit its own windows"
        );
        let layout = Layout {
            screen: [0, 0, 660, 480],
            work: [150, 0, 660, 440],
        };
        let adjusted = Adjusted {
            kind: Kind::Fullscreen,
            applied: layout.work,
            next_attempt: Instant::now(),
            attempts: 1,
        };
        assert!(move_window(hwnd, layout.work));
        assert_eq!(coords(rect(hwnd).unwrap()), layout.work);
        adjusted.restore(hwnd, layout);
        assert_eq!(coords(rect(hwnd).unwrap()), layout.screen);
        let manual = [250, 110, 600, 400];
        assert!(move_window(hwnd, manual));
        adjusted.restore(hwnd, layout);
        assert_eq!(coords(rect(hwnd).unwrap()), manual);
    }
}
