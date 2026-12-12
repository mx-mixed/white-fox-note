use crate::desktop;
use std::{
    cell::Cell,
    io,
    mem::size_of,
    path::{Path, PathBuf},
    ptr::{null, null_mut},
    slice,
};
use windows::Win32::{
    System::Ole::{OleInitialize, OleUninitialize},
    UI::Controls::RichEdit::*,
};
use windows::core::{IUnknown, Interface, PWSTR};
use windows_sys::Win32::{
    Foundation::{HANDLE, HMODULE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
    System::{
        DataExchange::{CloseClipboard, GetClipboardData, OpenClipboard, RegisterClipboardFormatW},
        LibraryLoader::{GetModuleHandleW, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW},
        Memory::{GlobalLock, GlobalSize, GlobalUnlock},
    },
    UI::{
        Controls::{
            Dialogs::{
                CommDlgExtendedError, GetOpenFileNameW, OFN_FILEMUSTEXIST, OFN_NOCHANGEDIR,
                OFN_PATHMUSTEXIST, OPENFILENAMEW,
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
        Shell::{DefSubclassProc, SetWindowSubclass, ShellExecuteW},
        WindowsAndMessaging::*,
    },
};

const CLIPBOARD_LIMIT: usize = 128 * 1024 * 1024;
const CF_DIB: u32 = 8;
const CF_UNICODETEXT: u32 = 13;
const CF_DIBV5: u32 = 17;

thread_local! {
    static LAST_EDITOR: Cell<HWND> = const { Cell::new(null_mut()) };
}

pub(super) fn preview_focused() {
    LAST_EDITOR.set(null_mut());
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

    pub fn set_modified(&self, modified: bool) {
        self.send(EM_SETMODIFY, usize::from(modified), 0);
    }

    pub fn take_paste(&self) -> bool {
        self.events.paste.replace(false)
    }

    pub fn was_focused_last(&self) -> bool {
        LAST_EDITOR.get() == self.handle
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

    pub fn range_text(&self, range: CHARRANGE) -> String {
        let length = range.cpMax.saturating_sub(range.cpMin).max(0) as usize;
        let mut text = vec![0u16; length + 1];
        let mut range = TEXTRANGEW {
            chrg: range,
            lpstrText: PWSTR(text.as_mut_ptr()),
        };
        let read = self.send(EM_GETTEXTRANGE, 0, &mut range as *mut _ as isize);
        String::from_utf16_lossy(&text[..(read.max(0) as usize).min(length)]).replace('\r', "\n")
    }

    pub fn scroll_position(&self) -> POINT {
        let mut point = POINT::default();
        self.send(EM_GETSCROLLPOS, 0, &mut point as *mut _ as isize);
        point
    }

    pub fn scroll_to(&self, point: POINT) {
        self.send(EM_SETSCROLLPOS, 0, &point as *const _ as isize);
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
}

/// Used only for old notes. The native RTF reader understands the code page,
/// Unicode escapes, nested styles and hyperlink fields written by Rich Edit.
pub(super) fn import_markdown(owner: HWND, input: &str) -> io::Result<String> {
    use super::rtf;
    let mut prefix = String::from("WhiteFoxLegacyPicture");
    while input.contains(&prefix) {
        prefix.push('x');
    }
    let mut pictures = Vec::new();
    let rtf = rtf::inflate(input, |picture| {
        let index = pictures.len();
        let width = 310 * u32::from(picture.width) / 100;
        pictures.push(format!(
            r#"<img src="note-image:{}" alt="图片" width="{width}">"#,
            picture.id
        ));
        Ok(format!(r"{{\plain {prefix}{index}End}}"))
    })?;
    let control = Control::new(owner)?;
    control.load_rtf(&rtf)?;
    let mut result = control.formatted_text().map_err(io::Error::other)?;
    for (index, image) in pictures.iter().enumerate() {
        result = result.replace(&format!("{prefix}{index}End"), image);
    }
    Ok(result)
}

impl Control {
    fn formatted_text(&self) -> windows::core::Result<String> {
        use super::{markdown_tools, rtf};
        let mut pointer = null_mut::<std::ffi::c_void>();
        self.send(EM_GETOLEINTERFACE, 0, &mut pointer as *mut _ as isize);
        if pointer.is_null() {
            return Err(windows::core::Error::from_hresult(
                windows::Win32::Foundation::E_NOINTERFACE,
            ));
        }
        // EM_GETOLEINTERFACE supplies one owned reference. Keep the control
        // alive until the COM document and all its ranges have been released.
        unsafe {
            let document: ITextDocument2 = IUnknown::from_raw(pointer).cast()?;
            let range = document.Range2(0, 0)?;
            let length = range.GetStoryLength()?.saturating_sub(1);
            let mut start = 0;
            let mut output = String::new();
            while start < length {
                range.SetRange(start, start)?;
                range.MoveEnd(tomCharFormat.0, 1)?;
                let end = range.GetEnd()?.clamp(start + 1, length);
                range.SetRange(start, end)?;
                let font = range.GetFont()?;
                let bold = font.GetBold()? == tomTrue.0;
                let italic = font.GetItalic()? == tomTrue.0;
                let strike = font.GetStrikeThrough()? == tomTrue.0;
                let text = String::from_utf16_lossy(&range.GetText2(tomNoHidden.0)?);
                let url = range.GetURL().unwrap_or_default().to_string();
                let url = url.trim().trim_matches('"');
                let link = rtf::file_attachment(url).is_some() || rtf::web_address(url).is_some();
                let mut at = start;
                for line in text.split_inclusive(['\r', '\u{b}']) {
                    let body = line.trim_end_matches(['\r', '\u{b}']);
                    if !body.is_empty()
                        && (output.is_empty() || output.ends_with('\n'))
                        && document.Range(at, at)?.GetPara()?.GetListType()? == tomListBullet.0
                    {
                        output.push_str("- ");
                    }
                    let content = body.trim();
                    if content.is_empty() {
                        output.push_str(body);
                    } else {
                        output.push_str(&body[..body.len() - body.trim_start().len()]);
                        if strike {
                            output.push_str("~~");
                        }
                        if bold {
                            output.push_str("**");
                        }
                        if italic {
                            output.push('*');
                        }
                        if link {
                            output.push_str(&format!(
                                "[{}](<{url}>)",
                                markdown_tools::link_label(content)
                            ));
                        } else {
                            for ch in content.chars() {
                                if matches!(
                                    ch,
                                    '\\' | '*'
                                        | '_'
                                        | '~'
                                        | '['
                                        | ']'
                                        | '<'
                                        | '>'
                                        | '#'
                                        | '`'
                                        | '|'
                                ) {
                                    output.push('\\');
                                }
                                output.push(ch);
                            }
                        }
                        if italic {
                            output.push('*');
                        }
                        if bold {
                            output.push_str("**");
                        }
                        if strike {
                            output.push_str("~~");
                        }
                        output.push_str(&body[body.trim_end().len()..]);
                    }
                    if body.len() != line.len() {
                        output.push('\n');
                    }
                    at += markdown_tools::count(line);
                }
                start = end;
            }
            Ok(output)
        }
    }
}

impl Drop for Control {
    fn drop(&mut self) {
        unsafe {
            if !self.handle.is_null() {
                if LAST_EDITOR.get() == self.handle {
                    LAST_EDITOR.set(null_mut());
                }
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

unsafe extern "system" fn edit_window_proc(
    window: HWND,
    message: u32,
    word: WPARAM,
    parameter: LPARAM,
    _: usize,
    data: usize,
) -> LRESULT {
    let events = unsafe { &*(data as *const EditEvents) };
    if message == WM_SETFOCUS {
        LAST_EDITOR.set(window);
    }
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

pub(super) fn open_web(owner: HWND, address: &str) -> io::Result<()> {
    let result = unsafe {
        ShellExecuteW(
            owner,
            null(),
            desktop::wide(address).as_ptr(),
            null(),
            null(),
            SW_SHOWNORMAL,
        )
    };
    if result as usize > 32 {
        Ok(())
    } else {
        Err(io::Error::other("无法打开链接"))
    }
}

pub(super) fn reveal_file(path: &Path) -> io::Result<()> {
    let mut argument = std::ffi::OsString::from("/select,");
    argument.push(path);
    std::process::Command::new("explorer.exe")
        .arg(argument)
        .spawn()?;
    Ok(())
}

pub(super) fn choose_file(owner: HWND, image: bool) -> io::Result<Option<PathBuf>> {
    use std::os::windows::ffi::OsStringExt;
    let mut name = vec![0u16; 32768];
    let filter = desktop::wide(if image {
        "图片\0*.png;*.jpg;*.jpeg;*.webp;*.gif\0"
    } else {
        "所有文件\0*.*\0"
    });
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
            Err(io::Error::other(format!("打开文件对话框失败 ({error})")))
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
        if size == 0 || size > CLIPBOARD_LIMIT {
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
