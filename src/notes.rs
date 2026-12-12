mod markdown;
mod markdown_tools;
mod native;
mod rtf;
mod view;

use crate::{config, desktop};
use base64::prelude::*;
use image::{DynamicImage, ImageFormat, ImageReader, Limits, codecs::bmp::BmpDecoder};
use native::{ClipboardImage, Control};
use serde::{Deserialize, Serialize};
use std::{
    fs, io,
    io::{Cursor, Read},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use windows::Win32::UI::Controls::RichEdit::CHARRANGE;
use windows_sys::Win32::{
    Foundation::{HWND, RECT},
    UI::WindowsAndMessaging::{GetClientRect, IsWindowVisible},
};

const DOCUMENT_LIMIT: usize = 48 * 1024 * 1024;
const ASSET_LIMIT: usize = 12 * 1024 * 1024;
const AUTOSAVE_DELAY: Duration = Duration::from_millis(400);

pub(crate) fn choose_program(owner: HWND) -> io::Result<Option<PathBuf>> {
    native::choose_file(owner, false)
}

pub(crate) fn choose_image(owner: HWND) -> io::Result<Option<PathBuf>> {
    native::choose_file(owner, true)
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Format {
    Rich,
    #[default]
    Markdown,
}

// Before the format field was introduced, notes held rich HTML.
fn legacy_format() -> Format {
    Format::Rich
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum MarkdownMode {
    #[default]
    Edit,
    #[serde(alias = "hybrid")]
    View,
    Split,
}

#[derive(Default, Deserialize, Serialize)]
#[serde(default)]
struct Document {
    #[serde(default = "legacy_format")]
    format: Format,
    // Original bodies are preserved as a backup, never edited or regenerated.
    #[serde(skip_serializing_if = "String::is_empty")]
    rich: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    rich_rtf: Option<String>,
    markdown: String,
    markdown_mode: MarkdownMode,
}

pub(crate) fn note_directory(directory: &Path, id: &str) -> PathBuf {
    directory.join("notes").join(asset_key(id.as_bytes()))
}

// Resolve both components before deleting a note. In particular, a redirected
// notes folder or a junction at the note's hash must never lead outside it.
pub(crate) fn checked_note_directory(directory: &Path, id: &str) -> io::Result<Option<PathBuf>> {
    use std::os::windows::fs::MetadataExt;
    use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;

    let path = note_directory(&directory.canonicalize()?, id);
    for part in [path.parent().unwrap(), path.as_path()] {
        let metadata = match fs::symlink_metadata(part) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            other => other?,
        };
        if !metadata.is_dir()
            || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
            || part.canonicalize()? != part
        {
            return Err(io::Error::other("记事目录路径异常，已取消删除"));
        }
    }
    Ok(Some(path))
}

pub struct Editor {
    pub id: String,
    parent: HWND,
    control: Control,
    panel: Option<slint::Weak<crate::Panel>>,
    preview: Option<view::View>,
    document: Document,
    path: PathBuf,
    // Compact notes always use the editable projection. Only the expanded
    // toolbar exposes the stored source / view / split preference.
    expanded: bool,
    layout: Option<[i32; 4]>,
    preview_dirty: bool,
    modified_at: Option<Instant>,
    needs_save: bool,
}

impl Editor {
    pub fn open(id: String, directory: &Path, parent: HWND, expanded: bool) -> io::Result<Self> {
        let path = note_directory(directory, &id).join("document.json");
        let mut document: Document = match config::read_json(&path) {
            Ok(document) => document,
            Err(error) if error.kind() == io::ErrorKind::NotFound => Document::default(),
            Err(error) => return Err(error),
        };
        // Only import the active legacy body. Do not rewrite anything on disk
        // until the user changes the note. The original RTF/HTML remains intact.
        if document.format == Format::Rich {
            if document.rich_rtf.is_some() || !document.rich.is_empty() {
                let old_html;
                let source = if let Some(rtf) = &document.rich_rtf {
                    rtf
                } else {
                    old_html = rtf::legacy(&document.rich);
                    &old_html
                };
                let rich = native::import_markdown(parent, source)?;
                if !rich.is_empty() && rich != document.markdown {
                    if document.markdown.is_empty() {
                        document.markdown = rich;
                    } else {
                        document.markdown = format!("{rich}\n\n---\n\n{}", document.markdown);
                    }
                }
            }
            document.format = Format::Markdown;
        }
        let mut editor = Self {
            id,
            parent,
            control: Control::new(parent)?,
            panel: None,
            preview: None,
            document,
            path,
            expanded,
            layout: None,
            preview_dirty: true,
            modified_at: None,
            needs_save: false,
        };
        editor.control.load_rtf(&rtf::document(""))?;
        editor.control.set_text(&editor.document.markdown);
        editor.control.clear_history();
        editor.update();
        if expanded {
            editor.focus();
        }
        Ok(editor)
    }

    pub fn markdown_mode(&self) -> i32 {
        self.document.markdown_mode as i32
    }

    fn mode(&self) -> MarkdownMode {
        if self.expanded {
            self.document.markdown_mode
        } else {
            MarkdownMode::View
        }
    }

    fn preview_active(&self) -> bool {
        match self.mode() {
            MarkdownMode::Edit => false,
            MarkdownMode::View => true,
            MarkdownMode::Split => !self.control.was_focused_last(),
        }
    }

    pub fn update(&mut self) {
        let mut bounds = RECT::default();
        if unsafe {
            IsWindowVisible(self.parent) == 0 || GetClientRect(self.parent, &mut bounds) == 0
        } {
            self.layout_source(None);
            return;
        }
        let Some(origin) = desktop::client_origin(self.parent) else {
            return;
        };
        let inset = desktop::scale(self.parent, 12);
        let body_top = self
            .panel
            .as_ref()
            .and_then(slint::Weak::upgrade)
            .map(|ui| ui.get_note_body_top() as i32)
            .unwrap_or(if self.expanded { 144 } else { 76 });
        let top = desktop::scale(self.parent, body_top);
        let bottom = desktop::scale(self.parent, 35);
        let left = origin.x + inset;
        let top = origin.y + top;
        let right = origin.x + bounds.right - inset;
        let bottom = origin.y + bounds.bottom - bottom;
        if right <= left || bottom <= top {
            self.layout_source(None);
            return;
        }
        let layout = [left, top, right, bottom];
        let source = match self.mode() {
            MarkdownMode::View => None,
            MarkdownMode::Split => {
                let middle = top + (bottom - top) / 2;
                let gap = desktop::scale(self.parent, 4);
                Some([left, top, right, (middle - gap).max(top + 1)])
            }
            _ => Some(layout),
        };
        self.layout_source(source);
    }

    fn layout_source(&mut self, source: Option<[i32; 4]>) {
        layout_control(&self.control, &mut self.layout, source);
    }

    pub fn bind(&mut self, panel: &crate::Panel) {
        use slint::ComponentHandle;
        self.panel = Some(panel.as_weak());
        self.control.read_only(panel.get_read_only());
        self.prepare_preview();
        if !panel.get_read_only() && self.preview_active() {
            self.focus();
        }
    }

    pub fn focus(&self) {
        if self.preview_active() {
            if let Some(preview) = &self.preview {
                preview.focus();
            }
        } else if self.expanded {
            self.control.focus();
        }
    }

    pub fn set_expanded(&mut self, expanded: bool) -> io::Result<()> {
        if self.expanded == expanded {
            return Ok(());
        }
        self.save()?;
        if self.preview_active() {
            self.select_source_from_preview();
        }
        self.expanded = expanded;
        if let Some(view) = &self.preview {
            view.close_popups();
        }
        self.preview_dirty = true;
        self.prepare_preview();
        self.update();
        Ok(())
    }

    pub fn action(&mut self, action: &str) -> io::Result<()> {
        if !self.expanded {
            return Ok(());
        }
        match action {
            "md-edit" => return self.set_mode(MarkdownMode::Edit),
            "md-view" => return self.set_mode(MarkdownMode::View),
            "md-split" => return self.set_mode(MarkdownMode::Split),
            _ => {}
        }
        self.observe()?;
        let from_preview = self.preview_active();
        if from_preview {
            self.select_source_from_preview();
        }
        if from_preview
            && self
                .preview
                .as_ref()
                .is_some_and(|view| view.action(action))
        {
            self.observe()?;
            self.focus();
            return Ok(());
        }
        match action {
            "picture" => {
                if let Some(path) = native::choose_file(self.parent, true)? {
                    if fs::metadata(&path)?.len() > ASSET_LIMIT as u64 {
                        return Err(io::Error::other("图片超出记事容量上限"));
                    }
                    self.insert_image(&fs::read(path)?)?;
                }
            }
            "file" => {
                if let Some(path) = native::choose_file(self.parent, false)? {
                    self.insert_attachment(&path)?;
                }
            }
            _ => {
                if let Some(edit) = markdown_tools::edit(&self.control, action, from_preview) {
                    self.control.select(&edit.range);
                    self.control.replace_text(&edit.text);
                    self.control.select(&edit.selection);
                    self.note_changed();
                }
            }
        }
        if from_preview {
            self.prepare_preview();
        }
        self.focus();
        Ok(())
    }

    pub fn insert_web_link(&mut self, input: &str) -> io::Result<()> {
        if !self.expanded {
            return Ok(());
        }
        self.observe()?;
        let from_preview = self.preview_active();
        if from_preview {
            self.select_source_from_preview();
        }
        let address = rtf::web_address(input)
            .ok_or_else(|| io::Error::other("请输入有效的 HTTP 或 HTTPS 地址"))?;
        let selection = self.control.range_text(self.control.selection());
        let label = if selection.trim().is_empty() {
            address.as_str()
        } else {
            selection.trim()
        };
        self.insert_link(label, address.as_str())?;
        if from_preview {
            self.prepare_preview();
        }
        self.focus();
        Ok(())
    }

    fn insert_link(&mut self, label: &str, target: &str) -> io::Result<()> {
        let label = markdown_tools::link_label(label);
        self.control.replace_text(&format!("[{label}](<{target}>)"));
        self.note_changed();
        Ok(())
    }

    fn insert_attachment(&mut self, source: &Path) -> io::Result<()> {
        let name = source
            .file_name()
            .ok_or_else(|| io::Error::other("请选择要附加的文件"))?;
        let label = name.to_string_lossy();
        let mut data = Vec::new();
        fs::File::open(source)?
            .take(ASSET_LIMIT as u64 + 1)
            .read_to_end(&mut data)?;
        if data.len() > ASSET_LIMIT {
            return Err(io::Error::other("单个附件不能超过 12 MB"));
        }
        let digest = asset_key(&data);
        let id = asset_key(format!("{digest}/{label}").as_bytes());
        let root = self.path.with_file_name("files");
        let directory = root.join(&id);
        let copy = directory.join(name);
        if !copy.exists() {
            fs::create_dir_all(&root)?;
            let mut used = 0;
            for attachment in fs::read_dir(&root)? {
                let attachment = attachment?;
                if attachment.file_type()?.is_dir() {
                    for entry in fs::read_dir(attachment.path())? {
                        used += entry?.metadata()?.len();
                    }
                }
            }
            if used + data.len() as u64 > (DOCUMENT_LIMIT * 3 / 4) as u64 {
                return Err(io::Error::other("记事附件已达到容量上限"));
            }
            fs::create_dir_all(&directory)?;
            config::write_atomic(&copy, &data)?;
        }
        self.insert_link(&label, &format!("note-file:{id}"))
    }

    fn open_link(&self, target: &str) -> io::Result<()> {
        if let Some(address) = rtf::web_address(target) {
            return native::open_web(self.parent, address.as_str());
        }
        if let Some(id) = rtf::file_attachment(target) {
            let path = self.path.with_file_name("files").join(id);
            if let Ok(entries) = fs::read_dir(path) {
                for entry in entries {
                    let entry = entry?;
                    if entry.file_type()?.is_file() {
                        return native::reveal_file(&entry.path());
                    }
                }
            }
            return Err(io::Error::other("找不到此记事的附件"));
        }
        Ok(())
    }

    pub fn poll(&mut self) -> io::Result<()> {
        // Reading the native control can finalize an IME composition.
        if self.composing() {
            return Ok(());
        }
        let link = self.preview.as_ref().and_then(view::View::take_link);
        if let Some(target) = link {
            self.open_link(&target)?;
        }
        if self.expanded && self.control.take_paste() {
            if let Some(bytes) = clipboard_png(self.parent)? {
                self.insert_image(&bytes)?;
            } else {
                self.control.paste_text();
            }
        }
        self.observe()?;
        self.prepare_preview();
        if let Some(view) = &self.preview {
            view.check_error()?;
            if view.save_requested() {
                return self.save();
            }
        }
        if self
            .modified_at
            .is_some_and(|time| time.elapsed() >= AUTOSAVE_DELAY)
        {
            self.save()?;
        }
        Ok(())
    }

    pub fn save(&mut self) -> io::Result<()> {
        if self.composing() {
            return Err(io::Error::other("请先确认当前输入法候选"));
        }
        self.observe()?;
        if self.modified_at.is_some() {
            self.document.markdown = self.control.text();
            self.needs_save = true;
        }
        if !self.needs_save {
            return Ok(());
        }
        let bytes = serde_json::to_vec(&self.document).map_err(io::Error::other)?;
        if bytes.len() > DOCUMENT_LIMIT {
            return Err(io::Error::other("单条记事已达到容量上限"));
        }
        fs::create_dir_all(self.path.parent().unwrap())?;
        config::write_atomic(&self.path, &bytes)?;
        self.modified_at = None;
        self.needs_save = false;
        Ok(())
    }

    fn composing(&self) -> bool {
        self.control.is_composing()
    }

    fn observe(&mut self) -> io::Result<()> {
        if self.expanded && self.control.take_modified() {
            self.note_changed();
        }
        if self.mode() != MarkdownMode::Edit
            && let Some(preview) = &self.preview
            && let Some((base, edited)) = preview.change()
        {
            let old = self.control.text();
            let source = markdown::merge_edit(&base, &old, edited.clone());
            if let Some((range, text)) = markdown::difference(&old, &source) {
                let scroll = self.control.scroll_position();
                self.control.select(&CHARRANGE {
                    cpMin: markdown_tools::count(&old[..range.start]),
                    cpMax: markdown_tools::count(&old[..range.end]),
                });
                self.control.replace_text(text);
                self.control.scroll_to(scroll);
                self.control.take_modified();
                self.modified_at = Some(Instant::now());
            }
            self.preview_dirty = source != edited;
        }
        Ok(())
    }

    fn note_changed(&mut self) {
        let now = Instant::now();
        self.modified_at = Some(now);
        self.preview_dirty = true;
    }

    fn set_mode(&mut self, mode: MarkdownMode) -> io::Result<()> {
        if self.mode() == mode {
            self.focus();
            return Ok(());
        }
        self.save()?;
        if self.preview_active() {
            self.select_source_from_preview();
        }
        if mode == MarkdownMode::Edit
            && let Some(view) = &self.preview
        {
            view.close_popups();
        }
        self.document.markdown_mode = mode;
        self.preview_dirty = true;
        self.prepare_preview();
        self.needs_save = true;
        self.update();
        self.focus();
        self.save()
    }

    fn prepare_preview(&mut self) {
        if !self.preview_dirty {
            return;
        }
        let Some(panel) = self.panel.as_ref().and_then(slint::Weak::upgrade) else {
            return;
        };
        panel.set_markdown_mode(self.markdown_mode());
        if self.mode() != MarkdownMode::Edit {
            let source = self.control.text();
            let preview = self
                .preview
                .get_or_insert_with(|| view::View::new(&panel, &self.path, self.parent));
            preview.refresh(&source, self.control.selection());
        }
        self.preview_dirty = false;
    }

    fn select_source_from_preview(&self) {
        if let Some(preview) = &self.preview {
            self.control.select(&preview.selection());
        }
    }

    fn insert_image(&mut self, bytes: &[u8]) -> io::Result<()> {
        let id = store_image(&self.path, bytes)?;
        self.control
            .replace_text(&format!("![图片](note-image:{id})"));
        self.note_changed();
        Ok(())
    }
}

fn clipboard_png(owner: HWND) -> io::Result<Option<Vec<u8>>> {
    let Some(image) = native::clipboard_image(owner) else {
        return Ok(None);
    };
    let bytes = match image {
        ClipboardImage::Png(bytes) => bytes,
        ClipboardImage::Dib(bytes) => {
            let mut decoder = BmpDecoder::new_without_file_header(Cursor::new(bytes))
                .map_err(io::Error::other)?;
            image::ImageDecoder::set_limits(&mut decoder, image_limits())
                .map_err(io::Error::other)?;
            png_bytes(DynamicImage::from_decoder(decoder).map_err(io::Error::other)?)?
        }
    };
    Ok(Some(bytes))
}

fn read_image(document: &Path, picture: &rtf::Picture<'_>) -> io::Result<DynamicImage> {
    let path = document.with_file_name("images").join(picture.id);
    if fs::metadata(&path)?.len() > ASSET_LIMIT as u64 {
        return Err(invalid_image());
    }
    let source = fs::read_to_string(path)?;
    let encoded = source
        .split_once(";base64,")
        .filter(|(kind, _)| kind.starts_with("data:image/"))
        .ok_or_else(invalid_image)?
        .1;
    let bytes = BASE64_STANDARD
        .decode(encoded)
        .map_err(|_| invalid_image())?;
    Ok(decode_image(&bytes)?.0)
}

fn store_image(document: &Path, bytes: &[u8]) -> io::Result<String> {
    if bytes.len() > ASSET_LIMIT / 4 * 3 - 64 {
        return Err(io::Error::other("图片超出记事容量上限"));
    }
    let (_, format) = decode_image(bytes)?;
    let kind = match format {
        ImageFormat::Png => "png",
        ImageFormat::Jpeg => "jpeg",
        ImageFormat::WebP => "webp",
        ImageFormat::Gif => "gif",
        _ => return Err(invalid_image()),
    };
    let id = asset_key(bytes);
    let directory = document.with_file_name("images");
    let path = directory.join(&id);
    if !path.exists() {
        let source = format!("data:image/{kind};base64,{}", BASE64_STANDARD.encode(bytes));
        fs::create_dir_all(&directory)?;
        let used = fs::read_dir(&directory)?.try_fold(0u64, |total, entry| -> io::Result<u64> {
            Ok(total + entry?.metadata()?.len())
        })?;
        if used + source.len() as u64 > (DOCUMENT_LIMIT * 3 / 4) as u64 {
            return Err(io::Error::other("记事图片已达到容量上限"));
        }
        config::write_atomic(&path, source.as_bytes())?;
    }
    Ok(id)
}

fn layout_control(control: &Control, current: &mut Option<[i32; 4]>, desired: Option<[i32; 4]>) {
    if *current == desired {
        return;
    }
    if let Some([left, top, right, bottom]) = desired {
        if control.layout(RECT {
            left,
            top,
            right,
            bottom,
        }) {
            *current = desired;
        }
    } else {
        control.hide();
        *current = None;
    }
}

fn asset_key(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let digest = ring::digest::digest(&ring::digest::SHA256, bytes);
    let mut id = String::with_capacity(64);
    for byte in digest.as_ref() {
        let _ = write!(&mut id, "{byte:02x}");
    }
    id
}

pub(crate) fn image_limits() -> Limits {
    let mut limits = Limits::default();
    limits.max_image_width = Some(16384);
    limits.max_image_height = Some(16384);
    limits.max_alloc = Some(128 * 1024 * 1024);
    limits
}

fn decode_image(bytes: &[u8]) -> io::Result<(DynamicImage, ImageFormat)> {
    let mut reader = ImageReader::new(Cursor::new(bytes)).with_guessed_format()?;
    let format = reader
        .format()
        .filter(|format| {
            matches!(
                format,
                ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::WebP | ImageFormat::Gif
            )
        })
        .ok_or_else(invalid_image)?;
    reader.limits(image_limits());
    Ok((reader.decode().map_err(|_| invalid_image())?, format))
}

fn png_bytes(image: DynamicImage) -> io::Result<Vec<u8>> {
    let mut output = Cursor::new(Vec::new());
    image
        .write_to(&mut output, ImageFormat::Png)
        .map_err(io::Error::other)?;
    Ok(output.into_inner())
}

fn invalid_image() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "无法读取记事图片")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, GA_ROOT, GW_OWNER, GetAncestor, GetWindow, IsWindow,
        IsWindowVisible, SW_HIDE, SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOZORDER, SendMessageW,
        SetWindowPos, ShowWindow, WM_IME_ENDCOMPOSITION, WM_IME_STARTCOMPOSITION, WS_POPUP,
    };

    struct Host(HWND);

    impl Host {
        fn new() -> Self {
            let handle = unsafe {
                CreateWindowExW(
                    0,
                    desktop::wide("STATIC").as_ptr(),
                    null(),
                    WS_POPUP,
                    0,
                    0,
                    368,
                    515,
                    null_mut(),
                    null_mut(),
                    null_mut(),
                    null(),
                )
            };
            assert!(!handle.is_null());
            Self(handle)
        }
    }

    impl Drop for Host {
        fn drop(&mut self) {
            unsafe {
                DestroyWindow(self.0);
            }
        }
    }

    #[test]
    fn autosave_waits_for_ime_composition_to_end() {
        let host = Host::new();
        let directory = tempfile::tempdir().unwrap();
        {
            let mut editor =
                Editor::open("markdown".into(), directory.path(), host.0, true).unwrap();
            assert_eq!(editor.document.format, Format::Markdown);
            editor.control.replace_text("已确认的正文");
            editor.observe().unwrap();
            let due = Instant::now() - AUTOSAVE_DELAY;
            editor.modified_at = Some(due);
            let before = fs::read(&editor.path).ok();
            let handle = editor.control.handle();
            unsafe {
                SendMessageW(handle, WM_IME_STARTCOMPOSITION, 0, 0);
            }
            assert!(editor.control.is_composing());
            editor.poll().unwrap();
            assert_eq!(fs::read(&editor.path).ok(), before);
            assert_eq!(editor.modified_at, Some(due));

            unsafe {
                SendMessageW(handle, WM_IME_ENDCOMPOSITION, 0, 0);
            }
            assert!(!editor.control.is_composing());
            editor.poll().unwrap();
            assert_ne!(fs::read(&editor.path).ok(), before);
        }
    }

    #[test]
    fn native_editor_tracks_the_panel_position_and_visibility() {
        let host = Host::new();
        let directory = tempfile::tempdir().unwrap();
        unsafe {
            SetWindowPos(
                host.0,
                null_mut(),
                -1200,
                -1200,
                368,
                515,
                SWP_NOACTIVATE | SWP_NOZORDER,
            );
            ShowWindow(host.0, SW_SHOWNOACTIVATE);
        }
        let mut editor = Editor::open("note".into(), directory.path(), host.0, true).unwrap();
        let handle = editor.control.handle();
        assert_ne!(unsafe { IsWindowVisible(handle) }, 0);
        let before = desktop::rect(handle).unwrap();
        unsafe {
            SetWindowPos(
                host.0,
                null_mut(),
                -1150,
                -1160,
                368,
                515,
                SWP_NOACTIVATE | SWP_NOZORDER,
            );
        }
        editor.update();
        let moved = desktop::rect(handle).unwrap();
        assert_eq!((moved.left - before.left, moved.top - before.top), (50, 40));
        unsafe {
            ShowWindow(host.0, SW_HIDE);
        }
        editor.update();
        assert_eq!(unsafe { IsWindowVisible(handle) }, 0);
        drop(editor);
        assert_eq!(unsafe { IsWindow(handle) }, 0);
    }

    #[test]
    fn legacy_html_import_preserves_both_bodies_and_original_images() {
        let host = Host::new();
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().join("notes").join(asset_key(b"note"));
        fs::create_dir_all(root.join("images")).unwrap();
        let image = png_bytes(DynamicImage::new_rgb8(90, 60)).unwrap();
        let original = format!("data:image/png;base64,{}", BASE64_STANDARD.encode(&image));
        fs::write(root.join("images/img-123"), &original).unwrap();
        let html = r#"<b>你好</b><img data-asset="img-123" data-width="35">"#;
        fs::write(
            root.join("document.json"),
            serde_json::json!({"rich": html, "markdown": "Markdown 正文"}).to_string(),
        )
        .unwrap();
        let mut editor = Editor::open("note".into(), directory.path(), host.0, true).unwrap();
        assert_eq!(
            unsafe { GetWindow(editor.control.handle(), GW_OWNER) },
            host.0
        );
        assert_eq!(
            unsafe { GetAncestor(editor.control.handle(), GA_ROOT) },
            editor.control.handle()
        );
        let before = editor.control.text();
        assert!(
            before.contains("**你好**")
                && before.contains("note-image:img-123")
                && before.contains("width=\"108\""),
            "{before}"
        );
        assert!(before.ends_with("Markdown 正文"));
        editor.control.replace_text("新增");
        editor.save().unwrap();
        let saved: Document = config::read_json(&editor.path).unwrap();
        assert_eq!(saved.format, Format::Markdown);
        assert_eq!(saved.rich, html);
        assert_eq!(
            fs::read_to_string(root.join("images/img-123")).unwrap(),
            original
        );
        drop(editor);
        let editor = Editor::open("note".into(), directory.path(), host.0, false).unwrap();
        assert_eq!(editor.control.text(), saved.markdown);
        assert_eq!(saved.markdown.matches("你好").count(), 1);
    }

    #[test]
    fn legacy_rtf_import_keeps_hyperlinks_and_paragraph_images() {
        let host = Host::new();
        let file_id = "a".repeat(64);
        let body = rtf::document(&format!(
            r#"before\par\pard{{\*\whitefoximage img-123 30}}\par after {{\field{{\*\fldinst HYPERLINK "https://example.com/"}}{{\fldrslt site}}}} {{\field{{\*\fldinst HYPERLINK "note-file:{file_id}"}}{{\fldrslt report}}}}"#
        ));
        let result = native::import_markdown(host.0, &body).unwrap();
        assert!(
            result.contains("note-image:img-123")
                && result.contains("width=\"93\"")
                && result.contains("after"),
            "{result}"
        );
        assert!(
            result.contains("[site](<https://example.com/>)"),
            "{result}"
        );
        assert!(
            result.contains(&format!("[report](<note-file:{file_id}>)")),
            "{result}"
        );
    }

    #[test]
    fn active_markdown_does_not_merge_a_hidden_rich_body() {
        let host = Host::new();
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().join("notes").join(asset_key(b"switch"));
        fs::create_dir_all(&root).unwrap();
        let source = "# 测试\n\n- [ ] 合成数据";
        let original = serde_json::json!({"format":"markdown","markdown_mode":"split",
            "markdown":source,"rich_rtf":rtf::document("old")})
        .to_string();
        fs::write(root.join("document.json"), &original).unwrap();
        let mut editor = Editor::open("switch".into(), directory.path(), host.0, true).unwrap();
        let ui = bind_panel(&mut editor);
        assert_eq!(ui.get_document(), source);
        editor.save().unwrap();
        assert_eq!(fs::read_to_string(&editor.path).unwrap(), original);
    }

    fn bind_panel(editor: &mut Editor) -> crate::Panel {
        use slint::ComponentHandle;
        let _ = slint::platform::set_platform(Box::new(crate::tests::TestPlatform));
        let ui = crate::Panel::new().unwrap();
        ui.window().set_size(slint::PhysicalSize::new(368, 615));
        ui.set_note(true);
        ui.set_editing(editor.expanded);
        editor.bind(&ui);
        ui
    }

    fn key(ui: &crate::Panel, text: &str) {
        let mut event = i_slint_core::items::KeyEvent::default();
        event.text = text.into();
        ui.invoke_editor_overlay_key_pressed(event);
    }

    #[test]
    fn slint_input_method_commits_only_confirmed_chinese_and_paints_the_body() {
        check_slint_input(true);
    }

    #[test]
    fn compact_notes_accept_chinese_without_opening_the_toolbar() {
        check_slint_input(false);
    }

    fn check_slint_input(expanded: bool) {
        use i_slint_core::input::{InternalKeyEvent, KeyEventType};
        use slint::{
            ComponentHandle,
            platform::{
                Platform, PlatformError, WindowAdapter, WindowEvent,
                software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
            },
        };
        use std::rc::Rc;
        struct Canvas(Rc<MinimalSoftwareWindow>);
        impl Platform for Canvas {
            fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
                Ok(self.0.clone())
            }
        }
        let canvas = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(Canvas(canvas.clone()))).unwrap();
        let host = Host::new();
        let dir = tempfile::tempdir().unwrap();
        let mut editor = Editor::open("input".into(), dir.path(), host.0, expanded).unwrap();
        let ui = bind_panel(&mut editor);
        ui.show().unwrap();
        ui.window().set_size(slint::PhysicalSize::new(368, 615));
        ui.window()
            .dispatch_event(WindowEvent::WindowActiveChanged(true));
        if expanded {
            editor.action("md-view").unwrap();
        } else {
            assert!(ui.get_md_visible() && !ui.get_editing());
            assert_eq!(ui.get_note_body_top(), 76.);
        }
        let draw = || {
            let size = ui.window().size();
            let mut pixels = vec![slint::Rgb8Pixel::default(); (size.width * size.height) as usize];
            ui.window().request_redraw();
            canvas.draw_if_needed(|renderer| {
                renderer.render(&mut pixels, size.width as usize);
            });
            pixels
                .into_iter()
                .skip(ui.get_note_body_top() as usize * size.width as usize)
                .collect::<Vec<_>>()
        };
        let before = draw();
        for (candidate, confirmed) in [("zhong", "中"), ("wen", "文")] {
            for end in 1..=candidate.len() {
                let preedit = InternalKeyEvent {
                    event_type: KeyEventType::UpdateComposition,
                    preedit_text: candidate[..end].into(),
                    ..Default::default()
                };
                ui.window().dispatch_event(WindowEvent::internal(preedit));
                editor.poll().unwrap();
                assert!(!ui.get_document().contains(candidate));
                assert_eq!(ui.get_document(), if confirmed == "中" { "" } else { "中" });
            }
            let mut commit = InternalKeyEvent {
                event_type: KeyEventType::CommitComposition,
                ..Default::default()
            };
            commit.key_event.text = confirmed.into();
            ui.window().dispatch_event(WindowEvent::internal(commit));
            editor.poll().unwrap();
        }
        ui.window().dispatch_event(WindowEvent::KeyPressed {
            text: "Visible".into(),
        });
        editor.save().unwrap();
        assert_eq!(editor.document.markdown, "中文Visible");
        let after = draw();
        assert!(after.iter().zip(before).filter(|(a, b)| **a != *b).count() > 60);
        assert!(ui.get_caret().visible);
        ui.hide().unwrap();
    }

    #[test]
    fn markdown_view_and_split_edit_the_same_source() {
        use slint::Model;
        let host = Host::new();
        let directory = tempfile::tempdir().unwrap();
        let mut editor = Editor::open("split".into(), directory.path(), host.0, true).unwrap();
        let ui = bind_panel(&mut editor);
        editor.control.replace_text("# 标题\n\n**并排看**");
        editor.control.select(&CHARRANGE { cpMin: 3, cpMax: 3 });
        editor.action("md-split").unwrap();
        assert!(ui.get_md_visible());
        assert!(ui.get_blocks().row_count() >= 2);
        assert!(
            ui.get_blocks()
                .iter()
                .any(|b| b.runs.iter().any(|r| r.text.contains("标题")))
        );
        key(&ui, "😀");
        editor.poll().unwrap();
        assert_eq!(editor.control.text(), "# 标😀题\n\n**并排看**");
        editor.action("md-edit").unwrap();
        assert!(!ui.get_md_visible());
        editor.control.replace_text("甲");
        editor.action("md-view").unwrap();
        assert_eq!(ui.get_document(), "# 标😀甲题\n\n**并排看**");
        key(&ui, "乙");
        editor.save().unwrap();
        assert_eq!(editor.document.markdown, "# 标😀甲乙题\n\n**并排看**");
        assert_eq!(ui.get_document(), editor.document.markdown.as_str());
        assert!(editor.layout.is_none());
    }

    #[test]
    fn formatted_markdown_keeps_spaces_and_chinese_composition() {
        let host = Host::new();
        let directory = tempfile::tempdir().unwrap();
        let mut editor = Editor::open("ime".into(), directory.path(), host.0, true).unwrap();
        let ui = bind_panel(&mut editor);
        editor.action("md-view").unwrap();
        ui.invoke_editor_overlay_edited("你".into());
        editor.poll().unwrap();
        ui.invoke_editor_overlay_edited("佳".into());
        key(&ui, " ");
        key(&ui, "😀");
        key(&ui, "\n");
        key(&ui, "中文");
        editor.save().unwrap();
        assert!(
            editor.document.markdown.starts_with("佳 😀\n"),
            "{:?}",
            editor.document.markdown
        );
        assert!(editor.document.markdown.ends_with("中文"));
        assert_eq!(
            serde_json::from_str::<MarkdownMode>(r#""hybrid""#).unwrap(),
            MarkdownMode::View
        );
    }

    #[test]
    fn markdown_formatted_edits_preserve_links_images_tables_and_style() {
        use slint::Model;
        let host = Host::new();
        let directory = tempfile::tempdir().unwrap();
        let mut editor = Editor::open("format".into(), directory.path(), host.0, true).unwrap();
        let ui = bind_panel(&mut editor);
        editor
            .control
            .replace_text("**甲乙** [链接](https://example.com)\n\n");
        editor
            .insert_image(&png_bytes(DynamicImage::new_rgb8(60, 40)).unwrap())
            .unwrap();
        editor
            .control
            .replace_text("\n\n| 名称 | 数量 |\n|---|---|\n|苹果|2|\n");
        let original = editor.control.text();
        editor.control.select(&CHARRANGE { cpMin: 3, cpMax: 3 });
        editor.action("md-view").unwrap();
        assert!(ui.get_blocks().iter().any(|b| b.images.row_count() > 0));
        assert!(ui.get_blocks().iter().any(|b| b.kind.starts_with("Table")));
        key(&ui, "😀");
        editor.save().unwrap();
        assert_eq!(editor.document.markdown, original.replace("甲乙", "甲😀乙"));
        ui.invoke_editor_action("undo".into());
        editor.save().unwrap();
        assert_eq!(editor.document.markdown, original);
        assert_eq!(
            ui.invoke_editor_image("https://example.com/image".into())
                .size()
                .width,
            0
        );
    }

    #[test]
    fn compact_edits_survive_toolbar_toggles_and_reopening() {
        let host = Host::new();
        let dir = tempfile::tempdir().unwrap();
        let mut editor = Editor::open("quick".into(), dir.path(), host.0, false).unwrap();
        let ui = bind_panel(&mut editor);
        key(&ui, "甲乙");
        editor.poll().unwrap();
        assert_eq!(editor.control.text(), "甲乙");
        assert!(editor.modified_at.is_some());
        editor.modified_at = Some(Instant::now() - AUTOSAVE_DELAY);
        editor.poll().unwrap();
        let saved: Document = config::read_json(&editor.path).unwrap();
        assert_eq!(saved.markdown, "甲乙");
        key(
            &ui,
            &slint::SharedString::from(slint::platform::Key::LeftArrow),
        );
        editor.set_expanded(true).unwrap();
        ui.set_editing(true);
        assert!(!ui.get_md_visible());
        editor.control.replace_text("中");
        editor.set_expanded(false).unwrap();
        ui.set_editing(false);
        assert_eq!(ui.get_document(), "甲中乙");
        key(&ui, "文");
        editor.save().unwrap();
        drop(editor);
        let restored = Editor::open("quick".into(), dir.path(), host.0, false).unwrap();
        assert_eq!(restored.document.markdown, "甲中文乙");
        assert_eq!(restored.document.markdown_mode, MarkdownMode::Edit);
    }

    #[test]
    fn compact_notes_toggle_checkboxes_and_trash_rejects_all_edits() {
        let host = Host::new();
        let directory = tempfile::tempdir().unwrap();
        let mut editor = Editor::open("box".into(), directory.path(), host.0, true).unwrap();
        let ui = bind_panel(&mut editor);
        editor.control.replace_text("- [ ] 清单");
        editor.action("md-view").unwrap();
        let (x, y) = editor.preview.as_ref().unwrap().checkbox_point().unwrap();
        ui.invoke_editor_content_pressed(x, y, false, false);
        ui.invoke_editor_content_released(x, y);
        editor.save().unwrap();
        assert_eq!(editor.document.markdown, "- [x] 清单");
        editor.set_expanded(false).unwrap();
        ui.set_editing(false);
        ui.invoke_editor_content_pressed(x, y, false, false);
        editor.poll().unwrap();
        editor.modified_at = Some(Instant::now() - AUTOSAVE_DELAY);
        editor.poll().unwrap();
        assert_eq!(ui.get_document(), "- [ ] 清单");
        let saved: Document = config::read_json(&editor.path).unwrap();
        assert_eq!(saved.markdown, "- [ ] 清单");
        ui.set_read_only(true);
        ui.invoke_editor_content_pressed(x, y, false, false);
        ui.invoke_editor_overlay_edited("改动".into());
        key(&ui, "x");
        ui.invoke_editor_action("undo".into());
        editor.save().unwrap();
        assert_eq!(ui.get_document(), "- [ ] 清单");
        ui.set_read_only(false);
        ui.invoke_editor_content_pressed(x, y, false, false);
        editor.set_expanded(true).unwrap();
        ui.set_editing(true);
        editor.action("md-edit").unwrap();
        assert_eq!(editor.control.text(), "- [x] 清单");
        drop(editor);
        let restored = Editor::open("box".into(), directory.path(), host.0, false).unwrap();
        assert_eq!(restored.control.text(), "- [x] 清单");
    }

    #[test]
    fn click_checkbox_in_fresh_view_and_close_before_next_poll() {
        use slint::ComponentHandle;
        let host = Host::new();
        let dir = tempfile::tempdir().unwrap();
        let id = "check";
        let mut writer = Editor::open(id.into(), dir.path(), host.0, true).unwrap();
        writer.control.replace_text("- [ ] 读书\n- [x] 散步");
        writer.save().unwrap();
        drop(writer);
        let mut viewer = Editor::open(id.into(), dir.path(), host.0, false).unwrap();
        let ui = bind_panel(&mut viewer);
        ui.show().unwrap();
        ui.window().set_size(slint::PhysicalSize::new(368, 515));
        assert!(!ui.get_editing() && !ui.get_read_only());
        let (x, y) = viewer.preview.as_ref().unwrap().checkbox_point().unwrap();
        crate::tests::click(ui.window(), 12. + x, ui.get_note_body_top() + y);
        viewer.save().unwrap();
        assert_eq!(viewer.document.markdown, "- [x] 读书\n- [x] 散步");
        ui.hide().unwrap();
        drop(viewer);
        let restored = Editor::open(id.into(), dir.path(), host.0, false).unwrap();
        assert_eq!(restored.document.markdown, "- [x] 读书\n- [x] 散步");
    }

    #[test]
    fn markdown_find_replace_uses_highlighted_matches_and_undo() {
        let host = Host::new();
        let directory = tempfile::tempdir().unwrap();
        let mut editor = Editor::open("search".into(), directory.path(), host.0, true).unwrap();
        let ui = bind_panel(&mut editor);
        editor.control.replace_text("Fox fox Foxes Fox");
        editor.action("md-view").unwrap();
        let mut find = i_slint_core::items::KeyEvent::default();
        find.text = "f".into();
        find.modifiers.control = true;
        ui.invoke_editor_overlay_key_pressed(find);
        assert!(ui.get_editor_find_visible());
        ui.invoke_editor_find_changed("Fox".into());
        ui.set_editor_find_case(true);
        ui.set_editor_find_word(true);
        ui.invoke_editor_find_options_changed();
        ui.invoke_editor_find_replace_all("狐".into());
        editor.save().unwrap();
        assert_eq!(editor.document.markdown, "狐 fox Foxes 狐");
        ui.invoke_editor_action("undo".into());
        editor.save().unwrap();
        assert_eq!(editor.document.markdown, "Fox fox Foxes Fox");
    }

    #[test]
    fn long_markdown_scrolls_and_rebinds_cleanly() {
        use slint::Model;
        let host = Host::new();
        let directory = tempfile::tempdir().unwrap();
        let mut editor = Editor::open("long".into(), directory.path(), host.0, true).unwrap();
        let ui = bind_panel(&mut editor);
        let text = "## 日程\n\n普通文字、**加粗**、*斜体* 和 [链接](https://example.com)。\n\n"
            .repeat(250);
        editor.control.replace_text(&text);
        editor.control.select(&CHARRANGE { cpMin: 0, cpMax: 0 });
        let started = Instant::now();
        editor.action("md-view").unwrap();
        assert!(ui.get_content_height() > ui.get_editor_height());
        ui.invoke_editor_scrolled(-500., false);
        assert!(ui.get_viewport_y() > 0.);
        assert!(ui.get_blocks().row_count() < 100);
        eprintln!(
            "500 blocks: {:?}, {} projected",
            started.elapsed(),
            ui.get_blocks().row_count()
        );
        assert_eq!(ui.get_document(), text.as_str());
        drop(editor);
        assert_eq!(ui.get_document(), "");
        assert_eq!(ui.get_blocks().row_count(), 0);
    }

    #[test]
    fn markdown_hyperlinks_and_attachments_survive_save_and_reopen() {
        let host = Host::new();
        unsafe { ShowWindow(host.0, SW_SHOWNOACTIVATE) };
        let directory = tempfile::tempdir().unwrap();
        let attachment = directory.path().join("报告 [1].txt");
        fs::write(&attachment, b"original").unwrap();
        let mut editor = Editor::open("note".into(), directory.path(), host.0, true).unwrap();
        editor.control.replace_text("链接");
        editor.control.select(&CHARRANGE { cpMin: 0, cpMax: 2 });
        editor
            .insert_web_link("https://example.com/a?x=1&y=2")
            .unwrap();
        editor.control.replace_text("\n");
        editor.insert_attachment(&attachment).unwrap();
        editor.save().unwrap();
        let saved: Document = config::read_json(&editor.path).unwrap();
        let content = saved.markdown;
        assert!(
            content.contains("[链接](<https://") && content.contains("note-file:"),
            "{content}"
        );
        assert!(
            content.find("https://example.com").unwrap() < content.find("note-file:").unwrap(),
            "{content}"
        );
        let id = asset_key(format!("{}/报告 [1].txt", asset_key(b"original")).as_bytes());
        assert_eq!(
            fs::read(
                editor
                    .path
                    .with_file_name("files")
                    .join(&id)
                    .join("报告 [1].txt")
            )
            .unwrap(),
            b"original"
        );

        drop(editor);
        let editor = Editor::open("note".into(), directory.path(), host.0, false).unwrap();
        assert_eq!(editor.control.text(), content);
    }
}
