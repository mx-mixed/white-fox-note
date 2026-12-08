use crate::desktop;
use std::{
    ffi::c_void,
    ptr::{null, null_mut},
};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, POINT, RECT, SIZE},
    Graphics::Gdi::{
        AC_SRC_ALPHA, AC_SRC_OVER, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION,
        CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject,
        EnumDisplayMonitors, HDC, HMONITOR, SelectObject,
    },
    Media::Audio::{PlaySoundW, SND_ASYNC, SND_LOOP, SND_MEMORY, SND_NODEFAULT},
    UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, HWND_TOPMOST, SWP_NOACTIVATE, SWP_SHOWWINDOW, SetWindowPos,
        ULW_ALPHA, UpdateLayeredWindow, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
        WS_EX_TRANSPARENT, WS_POPUP,
    },
};

#[derive(Default)]
pub struct Effects {
    glow: Option<Glow>,
    sound: Option<Sound>,
}

impl Effects {
    pub fn update(&mut self, glow: bool, sound: bool) {
        match (&mut self.glow, glow) {
            (Some(glow), true) => glow.update(),
            (None, true) => self.glow = Some(Glow::new()),
            (_, false) => self.glow = None,
        }
        match (self.sound.is_some(), sound) {
            (false, true) => self.sound = Some(Sound::start()),
            (_, false) => self.sound = None,
            _ => {}
        }
    }
}

struct Glow {
    monitors: Vec<RECT>,
    windows: Vec<GlowWindow>,
}

impl Glow {
    fn new() -> Self {
        let mut glow = Self {
            monitors: Vec::new(),
            windows: Vec::new(),
        };
        glow.update();
        glow
    }

    fn update(&mut self) {
        let mut monitors = Vec::new();
        unsafe {
            EnumDisplayMonitors(
                null_mut(),
                null(),
                Some(collect_monitor),
                (&mut monitors as *mut Vec<RECT>) as LPARAM,
            );
        }
        let coordinates = |rect: &RECT| (rect.left, rect.top, rect.right, rect.bottom);
        if !monitors
            .iter()
            .map(coordinates)
            .eq(self.monitors.iter().map(coordinates))
        {
            self.windows = monitors.iter().filter_map(GlowWindow::new).collect();
            self.monitors = monitors;
        }
    }
}

unsafe extern "system" fn collect_monitor(
    _: HMONITOR,
    _: HDC,
    rect: *mut RECT,
    monitors: LPARAM,
) -> i32 {
    unsafe { (*(monitors as *mut Vec<RECT>)).push(*rect) };
    1
}

struct GlowWindow(HWND);

impl GlowWindow {
    fn new(rect: &RECT) -> Option<Self> {
        let width = rect.right - rect.left;
        let height = rect.bottom - rect.top;
        if width <= 0 || height <= 0 {
            return None;
        }
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_LAYERED | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TRANSPARENT,
                desktop::wide("STATIC").as_ptr(),
                null(),
                WS_POPUP,
                rect.left,
                rect.top,
                width,
                height,
                null_mut(),
                null_mut(),
                null_mut(),
                null(),
            )
        };
        if hwnd.is_null() {
            return None;
        }
        let window = Self(hwnd);
        window.paint(rect, width, height).then_some(window)
    }

    fn paint(&self, rect: &RECT, width: i32, height: i32) -> bool {
        let dc = unsafe { CreateCompatibleDC(null_mut()) };
        if dc.is_null() {
            return false;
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
        let mut pixels: *mut c_void = null_mut();
        let bitmap =
            unsafe { CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut pixels, null_mut(), 0) };
        if bitmap.is_null() {
            unsafe { DeleteDC(dc) };
            return false;
        }
        let pixels = unsafe {
            std::slice::from_raw_parts_mut(pixels.cast(), width as usize * height as usize)
        };
        paint_border(pixels, width as usize, height as usize);
        let success = unsafe {
            let previous = SelectObject(dc, bitmap);
            let painted = UpdateLayeredWindow(
                self.0,
                null_mut(),
                &POINT {
                    x: rect.left,
                    y: rect.top,
                },
                &SIZE {
                    cx: width,
                    cy: height,
                },
                dc,
                &POINT { x: 0, y: 0 },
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
                    self.0,
                    HWND_TOPMOST,
                    0,
                    0,
                    width,
                    height,
                    SWP_NOACTIVATE
                        | SWP_SHOWWINDOW
                        | windows_sys::Win32::UI::WindowsAndMessaging::SWP_NOMOVE,
                ) != 0
        };
        success
    }
}

impl Drop for GlowWindow {
    fn drop(&mut self) {
        unsafe { DestroyWindow(self.0) };
    }
}

fn paint_border(pixels: &mut [u32], width: usize, height: usize) {
    let depth = (width.min(height) / 22).clamp(1, 86);
    for (y, line) in pixels.chunks_exact_mut(width).enumerate() {
        let vertical = y.min(height - 1 - y);
        for (x, pixel) in line.iter_mut().enumerate() {
            let distance = vertical.min(x).min(width - 1 - x);
            let strength = depth.saturating_sub(distance);
            let alpha = 220 * strength * strength / (depth * depth);
            // UpdateLayeredWindow expects premultiplied BGRA.
            *pixel = ((alpha as u32) << 24) | ((alpha as u32) << 16) | ((alpha as u32 / 10) << 8);
        }
    }
}

struct Sound {
    // The WinMM mixer can read the buffer until PlaySoundW is stopped.
    _wav: Vec<i16>,
}

impl Sound {
    fn start() -> Self {
        const SAMPLE_RATE: i32 = 22050;
        let samples = (0..SAMPLE_RATE).map(|sample| {
            let slot = sample % (SAMPLE_RATE / 2);
            let tone = if sample < SAMPLE_RATE / 2 {
                720.0
            } else {
                960.0
            };
            let attack = slot.min(220);
            let release = (SAMPLE_RATE / 3 - slot).clamp(0, 220);
            let envelope = attack.min(release) as f32 / 220.0;
            let phase = sample as f32 * std::f32::consts::TAU * tone / SAMPLE_RATE as f32;
            (phase.sin() * envelope * 5800.0) as i16
        });
        let mut wav = Vec::with_capacity(22 + SAMPLE_RATE as usize);
        wav.extend([0x4952, 0x4646]);
        let append_u32 = |wav: &mut Vec<i16>, value: i32| {
            wav.extend([value as i16, (value >> 16) as i16]);
        };
        append_u32(&mut wav, SAMPLE_RATE * 2 + 36);
        wav.extend([0x4157, 0x4556, 0x6d66, 0x2074, 16, 0, 1, 1]);
        append_u32(&mut wav, SAMPLE_RATE);
        append_u32(&mut wav, SAMPLE_RATE * 2);
        wav.extend([2, 16, 0x6164, 0x6174]);
        append_u32(&mut wav, SAMPLE_RATE * 2);
        wav.extend(samples);
        unsafe {
            PlaySoundW(
                wav.as_ptr().cast(),
                null_mut(),
                SND_MEMORY | SND_ASYNC | SND_LOOP | SND_NODEFAULT,
            )
        };
        Self { _wav: wav }
    }
}

impl Drop for Sound {
    fn drop(&mut self) {
        unsafe { PlaySoundW(null(), null_mut(), 0) };
    }
}
