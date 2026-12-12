use crate::desktop::{cursor, wide};
use std::{cell::Cell, ptr::null_mut};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, WPARAM},
    Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateBitmap, CreateDIBSection, DIB_RGB_COLORS,
        DeleteObject,
    },
    UI::{
        HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi},
        Shell::{
            DefSubclassProc, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY,
            NOTIFYICONDATAW, RemoveWindowSubclass, SetWindowSubclass, Shell_NotifyIconW,
        },
        WindowsAndMessaging::*,
    },
};

const TRAY_MESSAGE: u32 = WM_APP + 21;
const SUBCLASS: usize = 2;
thread_local! {
    static EVENT: Cell<Option<bool>> = const { Cell::new(None) };
    static RESTART: Cell<bool> = const { Cell::new(false) };
    static TASKBAR_CREATED: Cell<u32> = const { Cell::new(0) };
}

pub struct Tray {
    handle: HWND,
    icon: HICON,
    display: Option<([u8; 3], String, i32)>,
}

impl Tray {
    pub fn new(handle: HWND) -> Option<Self> {
        TASKBAR_CREATED.set(unsafe { RegisterWindowMessageW(wide("TaskbarCreated").as_ptr()) });
        (unsafe { SetWindowSubclass(handle, Some(tray_proc), SUBCLASS, 0) } != 0).then_some(Self {
            handle,
            icon: null_mut(),
            display: None,
        })
    }

    pub fn take_event(&self) -> Option<bool> {
        EVENT.take()
    }

    pub fn update(&mut self, tone: [u8; 3], tip: String) {
        let restarted = RESTART.replace(false);
        let size = unsafe { GetSystemMetricsForDpi(SM_CXSMICON, GetDpiForWindow(self.handle)) }
            .clamp(16, 128);
        if !restarted
            && self
                .display
                .as_ref()
                .is_some_and(|(color, text, px)| *color == tone && *text == tip && *px == size)
        {
            return;
        }
        let icon = make_icon(tone, size);
        let mut data = self.data();
        data.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP;
        data.uCallbackMessage = TRAY_MESSAGE;
        data.hIcon = if icon.is_null() {
            unsafe { LoadIconW(null_mut(), IDI_APPLICATION) }
        } else {
            icon
        };
        for (slot, unit) in data.szTip[..127].iter_mut().zip(tip.encode_utf16()) {
            *slot = unit;
        }
        let message = if restarted || self.display.is_none() {
            NIM_ADD
        } else {
            NIM_MODIFY
        };
        if unsafe { Shell_NotifyIconW(message, &data) } != 0 {
            if !self.icon.is_null() {
                unsafe { DestroyIcon(self.icon) };
            }
            self.icon = icon;
            self.display = Some((tone, tip, size));
        } else if !icon.is_null() {
            unsafe { DestroyIcon(icon) };
        }
    }

    fn data(&self) -> NOTIFYICONDATAW {
        NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.handle,
            uID: 1,
            ..Default::default()
        }
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        unsafe {
            Shell_NotifyIconW(NIM_DELETE, &self.data());
            RemoveWindowSubclass(self.handle, Some(tray_proc), SUBCLASS);
            if !self.icon.is_null() {
                DestroyIcon(self.icon);
            }
        }
    }
}

unsafe extern "system" fn tray_proc(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    _: usize,
    _: usize,
) -> LRESULT {
    if msg == TRAY_MESSAGE {
        match lp as u32 {
            WM_RBUTTONUP => EVENT.set(Some(true)),
            WM_LBUTTONUP => EVENT.set(Some(false)),
            _ => {}
        }
    } else if msg != 0 && TASKBAR_CREATED.get() == msg {
        RESTART.set(true);
    }
    unsafe { DefSubclassProc(hwnd, msg, wp, lp) }
}

fn make_icon(tone: [u8; 3], size: i32) -> HICON {
    let Some(image) = crate::icon::pixels(size as u32) else {
        return null_mut();
    };
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: size,
            biHeight: -size,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            ..Default::default()
        },
        ..Default::default()
    };
    unsafe {
        let mut pixels = null_mut();
        let bitmap = CreateDIBSection(
            null_mut(),
            &info,
            DIB_RGB_COLORS,
            &mut pixels,
            null_mut(),
            0,
        );
        if bitmap.is_null() {
            return null_mut();
        }
        let out = std::slice::from_raw_parts_mut(pixels.cast::<u32>(), (size * size) as usize);
        let center = size as f32 * 0.805;
        let radius = size as f32 * 0.145;
        for ((x, y, pixel), dst) in image.enumerate_pixels().zip(out) {
            let distance = (x as f32 + 0.5 - center).hypot(y as f32 + 0.5 - center);
            // Badge is a tray-only overlay. Keep the original fox and its alpha.
            let [r, g, b, a] = if distance <= radius {
                [tone[0], tone[1], tone[2], 255]
            } else if distance <= radius + size as f32 / 18.0 {
                [255, 255, 255, 255]
            } else {
                pixel.0
            };
            let premultiply = |c: u8| ((u16::from(c) * u16::from(a) + 127) / 255) as u8;
            *dst = u32::from_be_bytes([a, premultiply(r), premultiply(g), premultiply(b)]);
        }
        let mask_bits = vec![0u8; ((size + 15) / 16 * 2 * size) as usize];
        let mask = CreateBitmap(size, size, 1, 1, mask_bits.as_ptr().cast());
        let icon = if mask.is_null() {
            null_mut()
        } else {
            let icon = CreateIconIndirect(&ICONINFO {
                fIcon: 1,
                hbmMask: mask,
                hbmColor: bitmap,
                ..Default::default()
            });
            DeleteObject(mask);
            icon
        };
        DeleteObject(bitmap);
        icon
    }
}

#[cfg(test)]
#[test]
fn tray_icons_support_normal_and_scaled_desktops() {
    for size in [16, 20, 24, 32, 48] {
        let icon = make_icon([190, 79, 64], size);
        assert!(!icon.is_null(), "failed to create {size}px icon");
        unsafe {
            DestroyIcon(icon);
        }
    }
}

pub struct Menu(HMENU);

impl Menu {
    pub fn new() -> Self {
        Self(unsafe { CreatePopupMenu() })
    }

    pub fn item(&self, id: usize, title: &str) {
        unsafe { AppendMenuW(self.0, MF_STRING, id, menu_text(title).as_ptr()) };
    }

    pub fn submenu(&self, title: &str, menu: Self) {
        if unsafe { AppendMenuW(self.0, MF_POPUP, menu.0 as usize, menu_text(title).as_ptr()) } != 0
        {
            // The parent now owns the submenu.
            std::mem::forget(menu);
        }
    }

    pub fn separator(&self) {
        unsafe { AppendMenuW(self.0, MF_SEPARATOR, 0, null_mut()) };
    }

    pub fn choose(&self, owner: HWND) -> usize {
        let Some(point) = cursor() else { return 0 };
        unsafe {
            SetForegroundWindow(owner);
            let action = TrackPopupMenu(
                self.0,
                TPM_RETURNCMD | TPM_RIGHTBUTTON,
                point.x,
                point.y,
                0,
                owner,
                null_mut(),
            );
            PostMessageW(owner, WM_NULL, 0, 0);
            action as usize
        }
    }
}

fn menu_text(title: &str) -> Vec<u16> {
    wide(&title.replace('&', "&&"))
}

impl Drop for Menu {
    fn drop(&mut self) {
        unsafe { DestroyMenu(self.0) };
    }
}
