use crate::desktop::{cursor, wide};
use std::{cell::Cell, ptr::null_mut};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, WPARAM},
    Graphics::Gdi::{CreateBitmap, DeleteObject},
    UI::{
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
    display: Option<([u8; 3], String)>,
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
        if !restarted
            && self
                .display
                .as_ref()
                .is_some_and(|(color, text)| *color == tone && *text == tip)
        {
            return;
        }
        let icon = make_icon(tone);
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
            self.display = Some((tone, tip));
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

fn make_icon([red, green, blue]: [u8; 3]) -> HICON {
    let mut pixels = [0u32; 256];
    let color = u32::from_be_bytes([255, red, green, blue]);
    for y in 1usize..15 {
        for x in 1usize..15 {
            let center = x.abs_diff(7).min(x.abs_diff(8)) + y.abs_diff(7).min(y.abs_diff(8));
            if center < 11 {
                pixels[y * 16 + x] = color;
            }
        }
    }
    for (x, y) in [(5, 9), (6, 9), (9, 9), (10, 9), (7, 5), (8, 5)] {
        pixels[y * 16 + x] = 0xfffff8e2;
    }
    unsafe {
        let bitmap = CreateBitmap(16, 16, 1, 32, pixels.as_ptr().cast());
        let mask = CreateBitmap(16, 16, 1, 1, [0u8; 32].as_ptr().cast());
        let icon = if bitmap.is_null() || mask.is_null() {
            null_mut()
        } else {
            CreateIconIndirect(&ICONINFO {
                fIcon: 1,
                hbmMask: mask,
                hbmColor: bitmap,
                ..Default::default()
            })
        };
        DeleteObject(bitmap);
        DeleteObject(mask);
        icon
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
