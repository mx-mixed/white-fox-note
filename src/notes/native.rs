use crate::desktop;
use std::{
    cell::Cell,
    io,
    mem::{ManuallyDrop, size_of},
    path::PathBuf,
    ptr::{null, null_mut},
    slice,
};
use windows::Win32::{
    System::Ole::{OleInitialize, OleUninitialize},
    UI::{Controls::RichEdit::*, Shell::SHCreateMemStream},
};
use windows::core::PCWSTR;
use windows_sys::Win32::{
    Foundation::{HANDLE, HMODULE, HWND, LPARAM, LRESULT, RECT, WPARAM},
    System::{
        DataExchange::{CloseClipboard, GetClipboardData, OpenClipboard, RegisterClipboardFormatW},
        LibraryLoader::{GetModuleHandleW, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW},
        Memory::{GlobalLock, GlobalSize, GlobalUnlock},
    },
    UI::{
        Controls::{
            Dialogs::{
                CommDlgExtendedError, FR_DOWN, FR_MATCHCASE, GetOpenFileNameW, OFN_FILEMUSTEXIST,
                OFN_NOCHANGEDIR, OFN_PATHMUSTEXIST, OPENFILENAMEW,
            },
            EM_EMPTYUNDOBUFFER, EM_GETMODIFY, EM_REPLACESEL, EM_SETMARGINS, EM_SETMODIFY,
            EM_SETREADONLY,
        },
        Input::{
            Ime::{
                GCS_COMPSTR, IMN_CHANGECANDIDATE, IMN_CLOSECANDIDATE, IMN_OPENCANDIDATE,
                ImmGetCandidateListW, ImmGetContext, ImmReleaseContext,
            },
            KeyboardAndMouse::{GetKeyState, SetFocus, VK_CONTROL, VK_INSERT, VK_SHIFT, VK_V},
        },
        Shell::{DefSubclassProc, SetWindowSubclass},
        WindowsAndMessaging::*,
    },
};

const STREAM_LIMIT: usize = 128 * 1024 * 1024;
const CF_DIB: u32 = 8;
const CF_UNICODETEXT: u32 = 13;
const CF_DIBV5: u32 = 17;

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Style {
    Bold,
    Italic,
    Strike,
    Bullet,
}

pub(super) struct Control {
    handle: HWND,
    library: HMODULE,
    ole_initialized: bool,
    events: Box<EditEvents>,
}

#[derive(Default)]
struct EditEvents {
    paste: Cell<bool>,
    composing: Cell<bool>,
    candidate_lists: Cell<u32>,
}

impl Control {
    pub fn new(owner: HWND) -> io::Result<Self> {
        let library = unsafe {
            LoadLibraryExW(
                desktop::wide("msftedit.dll").as_ptr(),
                null_mut(),
                LOAD_LIBRARY_SEARCH_SYSTEM32,
            )
        };
        if library.is_null() {
            return Err(io::Error::last_os_error());
        }
        let ole_initialized = unsafe { OleInitialize(None) }.is_ok();
        // Give the editor its own compositor surface above the Slint panel.
        let handle = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW,
                desktop::wide("RICHEDIT50W").as_ptr(),
                desktop::wide("记事正文").as_ptr(),
                WS_POPUP
                    | WS_VSCROLL
                    | ES_MULTILINE as u32
                    | ES_AUTOVSCROLL as u32
                    | ES_NOHIDESEL as u32
                    | ES_WANTRETURN as u32,
                0,
                0,
                1,
                1,
                owner,
                null_mut(),
                GetModuleHandleW(null()),
                null(),
            )
        };
        let control = Self {
            handle,
            library,
            ole_initialized,
            events: Box::default(),
        };
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        if unsafe {
            SetWindowSubclass(
                handle,
                Some(edit_window_proc),
                1,
                (&*control.events as *const EditEvents) as usize,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        control.send(EM_EXLIMITTEXT, 0, super::DOCUMENT_LIMIT as isize);
        control.send(EM_SETBKGNDCOLOR, 0, 0x00fafbff);
        control.send(EM_SETMARGINS, 3, (8 << 16) | 8);
        Ok(control)
    }

    fn send(&self, message: u32, word: WPARAM, parameter: LPARAM) -> LRESULT {
        unsafe { SendMessageW(self.handle, message, word, parameter) }
    }

    pub fn layout(&self, bounds: RECT) -> bool {
        unsafe {
            SetWindowPos(
                self.handle,
                null_mut(),
                bounds.left,
                bounds.top,
                bounds.right - bounds.left,
                bounds.bottom - bounds.top,
                SWP_SHOWWINDOW | SWP_NOACTIVATE | SWP_NOZORDER,
            ) != 0
        }
    }

    pub fn hide(&self) {
        unsafe {
            ShowWindow(self.handle, SW_HIDE);
        }
    }

    #[cfg(test)]
    pub fn handle(&self) -> HWND {
        self.handle
    }

    pub fn focus(&self) {
        unsafe {
            if IsWindowVisible(self.handle) != 0 {
                SetFocus(self.handle);
            }
        }
    }

    pub fn read_only(&self, read_only: bool) {
        self.send(EM_SETREADONLY, usize::from(read_only), 0);
    }

    pub fn clear_history(&self) {
        self.send(EM_EMPTYUNDOBUFFER, 0, 0);
        self.set_modified(false);
    }

    pub fn take_modified(&self) -> bool {
        let modified = self.send(EM_GETMODIFY, 0, 0) != 0;
        if modified {
            self.set_modified(false);
        }
        modified
    }

    fn set_modified(&self, modified: bool) {
        self.send(EM_SETMODIFY, usize::from(modified), 0);
    }

    pub fn take_paste(&self) -> bool {
        self.events.paste.replace(false)
    }

    pub fn is_composing(&self) -> bool {
        if self.events.composing.get() {
            return true;
        }
        let lists = self.events.candidate_lists.get();
        if lists == 0 {
            return false;
        }
        // IMEs such as Sogou can close the candidate list after Escape or
        // Backspace without sending either of the composition-end messages.
        let context = unsafe { ImmGetContext(self.handle) };
        let active = if context.is_null() {
            false
        } else {
            let active = (0..u32::BITS).any(|index| {
                lists & (1 << index) != 0
                    && unsafe { ImmGetCandidateListW(context, index, null_mut(), 0) } != 0
            });
            unsafe {
                ImmReleaseContext(self.handle, context);
            }
            active
        };
        if !active {
            self.events.candidate_lists.set(0);
        }
        active
    }

    pub fn paste_text(&self) {
        self.send(EM_PASTESPECIAL, CF_UNICODETEXT as usize, 0);
    }

    pub fn selection(&self) -> CHARRANGE {
        let mut range = CHARRANGE::default();
        self.send(EM_EXGETSEL, 0, &mut range as *mut _ as isize);
        range
    }

    pub fn select(&self, range: &CHARRANGE) {
        self.send(EM_EXSETSEL, 0, range as *const _ as isize);
    }

    pub fn find(&self, start: i32, text: &str) -> Option<CHARRANGE> {
        let text = desktop::wide(text);
        let mut found = FINDTEXTEXW {
            chrg: CHARRANGE {
                cpMin: start,
                cpMax: -1,
            },
            lpstrText: PCWSTR(text.as_ptr()),
            ..Default::default()
        };
        (self.send(
            EM_FINDTEXTEXW,
            (FR_DOWN | FR_MATCHCASE) as usize,
            &mut found as *mut _ as isize,
        ) >= 0)
            .then_some(found.chrgText)
    }

    pub fn insert_image(
        &self,
        png: &[u8],
        width: u32,
        height: u32,
        description: &str,
    ) -> io::Result<()> {
        let stream = unsafe { SHCreateMemStream(Some(png)) }
            .ok_or_else(|| io::Error::other("无法创建记事图片流"))?;
        let description = desktop::wide(description);
        let image = RICHEDIT_IMAGE_PARAMETERS {
            // Rich Edit takes dimensions in hundredths of a millimetre.
            xWidth: (width * 2540 / 96) as i32,
            yHeight: (height * 2540 / 96) as i32,
            pwszAlternateText: PCWSTR(description.as_ptr()),
            pIStream: ManuallyDrop::new(Some(stream)),
            ..Default::default()
        };
        let result = self.send(EM_INSERTIMAGE, 0, &image as *const _ as isize) as i32;
        drop(ManuallyDrop::into_inner(image.pIStream));
        if result < 0 {
            return Err(io::Error::other(format!(
                "无法显示记事图片 (0x{:08X})",
                result as u32
            )));
        }
        Ok(())
    }

    pub fn text(&self) -> String {
        let length = unsafe { GetWindowTextLengthW(self.handle) }.max(0) as usize;
        let mut text = vec![0; length + 1];
        let read = unsafe { GetWindowTextW(self.handle, text.as_mut_ptr(), text.len() as i32) };
        String::from_utf16_lossy(&text[..read.max(0) as usize]).replace("\r\n", "\n")
    }

    pub fn set_text(&self, text: &str) {
        unsafe {
            SetWindowTextW(self.handle, desktop::wide(text).as_ptr());
        }
    }

    pub fn replace_text(&self, text: &str) {
        self.send(EM_REPLACESEL, 1, desktop::wide(text).as_ptr() as isize);
    }

    pub fn load_rtf(&self, text: &str) -> io::Result<()> {
        let mut bytes = text.as_bytes();
        let mut stream = EDITSTREAM {
            dwCookie: (&mut bytes as *mut &[u8]) as usize,
            dwError: 0,
            pfnCallback: Some(stream_in),
        };
        self.send(
            EM_STREAMIN,
            SF_RTF as usize,
            (&mut stream as *mut EDITSTREAM) as isize,
        );
        stream_result(&stream)
    }

    pub fn rtf(&self, selection: bool) -> io::Result<String> {
        let mut bytes = Vec::<u8>::new();
        let mut stream = EDITSTREAM {
            dwCookie: (&mut bytes as *mut Vec<u8>) as usize,
            dwError: 0,
            pfnCallback: Some(stream_out),
        };
        self.send(
            EM_STREAMOUT,
            SF_RTF as usize | if selection { SFF_SELECTION as usize } else { 0 },
            (&mut stream as *mut EDITSTREAM) as isize,
        );
        stream_result(&stream)?;
        while bytes.last() == Some(&0) {
            bytes.pop();
        }
        String::from_utf8(bytes).map_err(io::Error::other)
    }

    pub fn toggle(&self, style: Style) {
        if style == Style::Bullet {
            let mut format = PARAFORMAT {
                cbSize: size_of::<PARAFORMAT>() as u32,
                ..Default::default()
            };
            self.send(EM_GETPARAFORMAT, 0, &mut format as *mut _ as isize);
            format.wNumbering =
                if format.dwMask.0 & PFM_NUMBERING.0 != 0 && format.wNumbering == PFN_BULLET {
                    PARAFORMAT_NUMBERING(0)
                } else {
                    PFN_BULLET
                };
            format.dwMask = PFM_NUMBERING;
            self.send(EM_SETPARAFORMAT, 0, &format as *const _ as isize);
        } else {
            let mask = match style {
                Style::Bold => CFM_BOLD,
                Style::Italic => CFM_ITALIC,
                Style::Strike => CFM_STRIKEOUT,
                Style::Bullet => unreachable!(),
            };
            let mut format = CHARFORMATW {
                cbSize: size_of::<CHARFORMATW>() as u32,
                ..Default::default()
            };
            self.send(
                EM_GETCHARFORMAT,
                SCF_SELECTION as usize,
                &mut format as *mut _ as isize,
            );
            let enable = format.dwMask.0 & mask.0 == 0 || format.dwEffects.0 & mask.0 == 0;
            format.dwMask = mask;
            format.dwEffects = CFE_EFFECTS(if enable { mask.0 } else { 0 });
            self.send(
                EM_SETCHARFORMAT,
                SCF_SELECTION as usize,
                &format as *const _ as isize,
            );
        }
    }
}

impl Drop for Control {
    fn drop(&mut self) {
        unsafe {
            if !self.handle.is_null() {
                DestroyWindow(self.handle);
            }
            if self.ole_initialized {
                OleUninitialize();
            }
            windows_sys::Win32::Foundation::FreeLibrary(self.library);
        }
    }
}

fn stream_result(stream: &EDITSTREAM) -> io::Result<()> {
    let error = stream.dwError;
    if error == 0 {
        Ok(())
    } else {
        Err(io::Error::other(format!("记事内容流错误 {error}")))
    }
}

unsafe extern "system" fn stream_in(
    cookie: usize,
    buffer: *mut u8,
    available: i32,
    transferred: *mut i32,
) -> u32 {
    let bytes = unsafe { &mut *(cookie as *mut &[u8]) };
    let count = bytes.len().min(available.max(0) as usize);
    let (chunk, rest) = bytes.split_at(count);
    unsafe {
        buffer.copy_from_nonoverlapping(chunk.as_ptr(), count);
        *transferred = count as i32;
    }
    *bytes = rest;
    0
}

unsafe extern "system" fn stream_out(
    cookie: usize,
    buffer: *mut u8,
    available: i32,
    transferred: *mut i32,
) -> u32 {
    let bytes = unsafe { &mut *(cookie as *mut Vec<u8>) };
    let count = available.max(0) as usize;
    if bytes.len() + count > STREAM_LIMIT {
        unsafe { *transferred = 0 };
        return 1;
    }
    bytes.extend_from_slice(unsafe { slice::from_raw_parts(buffer, count) });
    unsafe { *transferred = available };
    0
}

unsafe extern "system" fn edit_window_proc(
    window: HWND,
    message: u32,
    word: WPARAM,
    parameter: LPARAM,
    _: usize,
    data: usize,
) -> LRESULT {
    let events = unsafe { &*(data as *const EditEvents) };
    if message == WM_IME_STARTCOMPOSITION
        || (message == WM_IME_COMPOSITION && parameter & GCS_COMPSTR as LPARAM != 0)
    {
        events.composing.set(true);
    }
    if message == WM_IME_NOTIFY {
        let candidates = events.candidate_lists.get();
        let changed = parameter as u32;
        match word as u32 {
            // Some IMEs show candidates in their own window and send
            // WM_IME_STARTCOMPOSITION only when a candidate is selected.
            IMN_OPENCANDIDATE | IMN_CHANGECANDIDATE => {
                events.candidate_lists.set(candidates | changed)
            }
            IMN_CLOSECANDIDATE => events.candidate_lists.set(candidates & !changed),
            _ => {}
        }
    }
    if message == WM_CLOSE {
        unsafe {
            let owner = GetWindow(window, GW_OWNER);
            if !owner.is_null() {
                PostMessageW(owner, WM_CLOSE, 0, 0);
            }
        }
        return 0;
    }
    let shortcut = message == WM_KEYDOWN
        && unsafe {
            (word == VK_V as usize && GetKeyState(VK_CONTROL as i32) < 0)
                || (word == VK_INSERT as usize && GetKeyState(VK_SHIFT as i32) < 0)
        };
    if shortcut || message == WM_PASTE {
        events.paste.set(true);
        return 0;
    }
    let result = unsafe { DefSubclassProc(window, message, word, parameter) };
    if matches!(message, WM_IME_ENDCOMPOSITION | WM_KILLFOCUS) {
        events.composing.set(false);
        events.candidate_lists.set(0);
    }
    result
}

pub(super) fn choose_image(owner: HWND) -> io::Result<Option<PathBuf>> {
    use std::os::windows::ffi::OsStringExt;
    let mut name = vec![0u16; 32768];
    let filter = desktop::wide("图片\0*.png;*.jpg;*.jpeg;*.webp;*.gif\0");
    let mut dialog = OPENFILENAMEW {
        lStructSize: size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: owner,
        lpstrFilter: filter.as_ptr(),
        lpstrFile: name.as_mut_ptr(),
        nMaxFile: name.len() as u32,
        Flags: OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR,
        ..Default::default()
    };
    if unsafe { GetOpenFileNameW(&mut dialog) } == 0 {
        let error = unsafe { CommDlgExtendedError() };
        return if error == 0 {
            Ok(None)
        } else {
            Err(io::Error::other(format!("打开图片对话框失败 ({error})")))
        };
    }
    let length = name
        .iter()
        .position(|unit| *unit == 0)
        .unwrap_or(name.len());
    Ok(Some(std::ffi::OsString::from_wide(&name[..length]).into()))
}

pub(super) enum ClipboardImage {
    Png(Vec<u8>),
    Dib(Vec<u8>),
}

pub(super) fn clipboard_image(owner: HWND) -> Option<ClipboardImage> {
    if unsafe { OpenClipboard(owner) } == 0 {
        return None;
    }
    let png = unsafe { RegisterClipboardFormatW(desktop::wide("PNG").as_ptr()) };
    let image = if png != 0 {
        clipboard_bytes(png).map(ClipboardImage::Png)
    } else {
        None
    }
    .or_else(|| {
        clipboard_bytes(CF_DIBV5)
            .or_else(|| clipboard_bytes(CF_DIB))
            .map(ClipboardImage::Dib)
    });
    unsafe {
        CloseClipboard();
    }
    image
}

fn clipboard_bytes(format: u32) -> Option<Vec<u8>> {
    unsafe {
        let handle: HANDLE = GetClipboardData(format);
        if handle.is_null() {
            return None;
        }
        let size = GlobalSize(handle);
        if size == 0 || size > STREAM_LIMIT {
            return None;
        }
        let address = GlobalLock(handle);
        if address.is_null() {
            return None;
        }
        let bytes = slice::from_raw_parts(address.cast::<u8>(), size).to_vec();
        GlobalUnlock(handle);
        Some(bytes)
    }
}
