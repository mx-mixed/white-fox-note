use crate::desktop::LayeredWindow;
use std::ptr::{null, null_mut};
use windows_sys::Win32::{
    Foundation::{LPARAM, RECT},
    Graphics::Gdi::{EnumDisplayMonitors, HDC, HMONITOR},
    Media::Audio::{PlaySoundW, SND_ASYNC, SND_LOOP, SND_MEMORY, SND_NODEFAULT},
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
    windows: Vec<LayeredWindow>,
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
            self.windows = monitors
                .iter()
                .filter_map(|rect| {
                    LayeredWindow::new(rect, |pixels| {
                        paint_border(
                            pixels,
                            (rect.right - rect.left) as usize,
                            (rect.bottom - rect.top) as usize,
                        )
                    })
                })
                .collect();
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
