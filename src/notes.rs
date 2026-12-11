mod markdown_tools;
mod native;
mod rtf;

use crate::{config, desktop};
use base64::prelude::*;
use image::{DynamicImage, ImageFormat, ImageReader, Limits, codecs::bmp::BmpDecoder};
use native::{ClipboardImage, Control, Style};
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
const SPLIT_PREVIEW_DELAY: Duration = Duration::from_millis(150);
const HYBRID_PREVIEW_DELAY: Duration = Duration::from_millis(1200);

pub(crate) fn choose_program(owner: HWND) -> io::Result<Option<PathBuf>> {
    native::choose_file(owner, false)
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Format {
    #[default]
    Rich,
    Markdown,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum MarkdownMode {
    #[default]
    Edit,
    View,
    Split,
    Hybrid,
}

#[derive(Default, Deserialize, Serialize)]
#[serde(default)]
struct Document {
    format: Format,
    // Preserve the previous release's body when writing the native representation.
    #[serde(skip_serializing_if = "String::is_empty")]
    rich: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    rich_rtf: Option<String>,
    markdown: String,
    markdown_mode: MarkdownMode,
}

pub struct Editor {
    pub id: String,
    parent: HWND,
    control: Control,
    preview: Option<Control>,
    document: Document,
    path: PathBuf,
    editing: bool,
    layout: Option<[i32; 4]>,
    preview_layout: Option<[i32; 4]>,
    preview_dirty: bool,
    hybrid_activity: Instant,
    modified_at: Option<Instant>,
    needs_save: bool,
}

impl Editor {
    pub fn open(id: String, directory: &Path, parent: HWND, editing: bool) -> io::Result<Self> {
        let path = directory
            .join("notes")
            .join(asset_key(id.as_bytes()))
            .join("document.json");
        let document = match config::read_json(&path) {
            Ok(document) => document,
            Err(error) if error.kind() == io::ErrorKind::NotFound => Document::default(),
            Err(error) => return Err(error),
        };
        let mut editor = Self {
            id,
            parent,
            control: Control::new(parent)?,
            preview: None,
            document,
            path,
            editing,
            layout: None,
            preview_layout: None,
            preview_dirty: true,
            hybrid_activity: Instant::now() - HYBRID_PREVIEW_DELAY,
            modified_at: None,
            needs_save: false,
        };
        editor.render()?;
        editor.prepare_preview()?;
        editor.update();
        if editing {
            editor.focus();
        }
        Ok(editor)
    }

    pub fn format(&self) -> Format {
        self.document.format
    }

    pub fn markdown_mode(&self) -> i32 {
        self.document.markdown_mode as i32
    }

    fn mode(&self) -> MarkdownMode {
        if self.editing {
            self.document.markdown_mode
        } else {
            MarkdownMode::View
        }
    }

    fn can_edit_body(&self) -> bool {
        self.editing && (self.format() == Format::Rich || self.mode() != MarkdownMode::View)
    }

    pub fn update(&mut self) {
        let mut bounds = RECT::default();
        if unsafe {
            IsWindowVisible(self.parent) == 0 || GetClientRect(self.parent, &mut bounds) == 0
        } {
            self.layout_controls(None, None);
            return;
        }
        let Some(origin) = desktop::client_origin(self.parent) else {
            return;
        };
        let inset = desktop::scale(self.parent, 12);
        let top = desktop::scale(self.parent, if self.editing { 230 } else { 76 });
        let bottom = desktop::scale(self.parent, 35);
        let left = origin.x + inset;
        let top = origin.y + top;
        let right = origin.x + bounds.right - inset;
        let bottom = origin.y + bounds.bottom - bottom;
        if right <= left || bottom <= top {
            self.layout_controls(None, None);
            return;
        }
        let layout = [left, top, right, bottom];
        if self.format() == Format::Rich {
            self.layout_controls(Some(layout), None);
            return;
        }
        match self.mode() {
            MarkdownMode::Edit => self.layout_controls(Some(layout), None),
            MarkdownMode::View => self.layout_controls(None, Some(layout)),
            MarkdownMode::Split => {
                let middle = top + (bottom - top) / 2;
                let gap = desktop::scale(self.parent, 4);
                self.layout_controls(
                    Some([left, top, right, (middle - gap).max(top + 1)]),
                    Some([left, (middle + gap).min(bottom - 1), right, bottom]),
                );
            }
            MarkdownMode::Hybrid => {
                let preview = (self.hybrid_activity.elapsed() >= HYBRID_PREVIEW_DELAY
                    && !self.preview_dirty)
                    .then_some(layout);
                self.layout_controls(Some(layout), preview);
            }
        }
    }

    fn layout_controls(&mut self, source: Option<[i32; 4]>, preview: Option<[i32; 4]>) {
        layout_control(&self.control, &mut self.layout, source, false);
        if let Some(control) = &self.preview {
            let hybrid = self.format() == Format::Markdown && self.mode() == MarkdownMode::Hybrid;
            control.resume_on_click(hybrid);
            layout_control(control, &mut self.preview_layout, preview, hybrid);
        }
    }

    pub fn focus(&self) {
        if self.can_edit_body() && self.preview_layout != self.layout {
            self.control.focus();
        }
    }

    pub fn set_editing(&mut self, editing: bool) -> io::Result<()> {
        if self.editing == editing {
            return Ok(());
        }
        self.save()?;
        self.editing = editing;
        if let Err(error) = self.prepare_preview() {
            self.editing = !editing;
            return Err(error);
        }
        self.control.read_only(!editing);
        self.update();
        if editing {
            self.focus();
        }
        Ok(())
    }

    pub fn action(&mut self, action: &str) -> io::Result<()> {
        if !self.editing {
            return Ok(());
        }
        match action {
            "rich" => self.switch(Format::Rich)?,
            "markdown" => self.switch(Format::Markdown)?,
            "md-edit" => self.set_mode(MarkdownMode::Edit)?,
            "md-view" => self.set_mode(MarkdownMode::View)?,
            "md-split" => self.set_mode(MarkdownMode::Split)?,
            "md-hybrid" => self.set_mode(MarkdownMode::Hybrid)?,
            _ if !self.can_edit_body() => return Ok(()),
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
            "smaller" => self.resize_image(-10)?,
            "larger" => self.resize_image(10)?,
            style if self.document.format == Format::Rich => {
                let style = match style {
                    "bold" => Style::Bold,
                    "italic" => Style::Italic,
                    "strike" => Style::Strike,
                    "bullet" => Style::Bullet,
                    _ => return Ok(()),
                };
                self.control.toggle(style);
                if self.control.selection().cpMin != self.control.selection().cpMax
                    || style == Style::Bullet
                {
                    self.note_changed();
                }
            }
            _ => {
                if let Some(edit) = markdown_tools::edit(&self.control, action) {
                    self.control.select(&edit.range);
                    self.control.replace_text(&edit.text);
                    self.control.select(&edit.selection);
                    self.note_changed();
                }
            }
        }
        if self.can_edit_body() && action != "md-hybrid" {
            self.hybrid_activity = Instant::now();
            self.update();
        }
        self.focus();
        Ok(())
    }

    pub fn insert_web_link(&mut self, input: &str) -> io::Result<()> {
        if !self.can_edit_body() {
            return Ok(());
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
        self.update();
        self.focus();
        Ok(())
    }

    fn insert_link(&mut self, label: &str, target: &str) -> io::Result<()> {
        match self.format() {
            Format::Rich => self.control.insert_rtf(&rtf::hyperlink(label, target))?,
            Format::Markdown => {
                let label = markdown_tools::link_label(label);
                self.control.replace_text(&format!("[{label}](<{target}>)"));
            }
        }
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
        let preview_activity = self.preview.as_ref().is_some_and(Control::take_resume);
        if self.control.take_activity() || preview_activity {
            self.hybrid_activity = Instant::now();
            if preview_activity {
                self.update();
                self.focus();
            }
        }
        let link = self
            .control
            .take_link()
            .or_else(|| self.preview.as_ref().and_then(Control::take_link));
        if let Some(target) = link {
            self.open_link(&target)?;
        }
        // Rich Edit can finalize an IME composition when its text is streamed out.
        // Leave the document alone until the input method confirms or cancels it.
        if self.control.is_composing() {
            self.hybrid_activity = Instant::now();
            return Ok(());
        }
        if self.control.take_paste() && self.can_edit_body() {
            if let Some(image) = native::clipboard_image(self.parent) {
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
                self.insert_image(&bytes)?;
            } else {
                self.control.paste_text();
            }
        }
        self.observe();
        if self.format() == Format::Markdown && self.preview_dirty {
            let ready = match self.mode() {
                MarkdownMode::Edit | MarkdownMode::View => false,
                MarkdownMode::Split => self
                    .modified_at
                    .is_none_or(|time| time.elapsed() >= SPLIT_PREVIEW_DELAY),
                MarkdownMode::Hybrid => self.hybrid_activity.elapsed() >= HYBRID_PREVIEW_DELAY,
            };
            if ready {
                self.refresh_preview()?;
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
        self.observe();
        if self.modified_at.is_some() {
            match self.document.format {
                Format::Rich => {
                    self.document.rich_rtf = Some(rtf::compact(&self.control.rtf(false)?)?)
                }
                Format::Markdown => self.document.markdown = self.control.text(),
            }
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

    fn observe(&mut self) {
        if self.can_edit_body() && self.control.take_modified() {
            self.note_changed();
        }
    }

    fn note_changed(&mut self) {
        let now = Instant::now();
        self.modified_at = Some(now);
        if self.format() == Format::Markdown {
            self.preview_dirty = true;
            self.hybrid_activity = now;
        }
    }

    fn set_mode(&mut self, mode: MarkdownMode) -> io::Result<()> {
        if self.format() != Format::Markdown || self.mode() == mode {
            return Ok(());
        }
        self.save()?;
        let previous = self.document.markdown_mode;
        self.document.markdown_mode = mode;
        if let Err(error) = self.prepare_preview() {
            self.document.markdown_mode = previous;
            return Err(error);
        }
        self.hybrid_activity = Instant::now();
        self.needs_save = true;
        self.update();
        self.save()
    }

    fn switch(&mut self, format: Format) -> io::Result<()> {
        if self.document.format != format {
            self.save()?;
            let previous = self.document.format;
            self.document.format = format;
            self.preview_dirty = true;
            if let Err(error) = self.render().and_then(|()| self.prepare_preview()) {
                self.document.format = previous;
                self.preview_dirty = true;
                let _ = self.render();
                return Err(error);
            }
            self.needs_save = true;
            self.save()?;
            self.update();
        }
        Ok(())
    }

    fn render(&self) -> io::Result<()> {
        if self.document.format == Format::Markdown {
            self.control.read_only(false);
            self.control.load_rtf(&rtf::document(""))?;
            self.control.set_text(&self.document.markdown);
        } else {
            let content = self
                .document
                .rich_rtf
                .clone()
                .unwrap_or_else(|| rtf::legacy(&self.document.rich));
            self.render_rtf(&self.control, &content)?;
        }
        self.control.read_only(!self.editing);
        self.control.clear_history();
        Ok(())
    }

    fn prepare_preview(&mut self) -> io::Result<()> {
        if self.format() == Format::Markdown && self.mode() != MarkdownMode::Edit {
            self.refresh_preview()?;
        }
        Ok(())
    }

    fn refresh_preview(&mut self) -> io::Result<()> {
        if !self.preview_dirty {
            return Ok(());
        }
        if self.preview.is_none() {
            self.preview = Some(Control::new(self.parent)?);
        }
        let preview = self.preview.as_ref().unwrap();
        let scroll = preview.scroll_position();
        let content = rtf::markdown(&self.control.text());
        let result = self.render_rtf(preview, &content);
        preview.read_only(true);
        preview.scroll_to(scroll);
        result?;
        self.preview_dirty = false;
        Ok(())
    }

    fn render_rtf(&self, control: &Control, content: &str) -> io::Result<()> {
        // Rich Edit drops image descriptions when reading RTF. Insert each asset
        // through the native image message to preserve its reference.
        let mut prefix = String::from("WhiteFoxPicture");
        while content.contains(&prefix) {
            prefix.push('x');
        }
        let mut pictures = Vec::new();
        let text = rtf::inflate(content, |picture| {
            let marker = format!("{prefix}{}End", pictures.len());
            pictures.push((marker.clone(), picture.id.to_owned(), picture.width));
            Ok(marker)
        })?;
        control.read_only(false);
        control.load_rtf(&text)?;
        let mut start = 0;
        for (marker, id, width) in pictures {
            let range = control
                .find(start, &marker)
                .ok_or_else(|| io::Error::other("无法恢复记事图片位置"))?;
            control.select(&range);
            let picture = rtf::Picture { id: &id, width };
            match self.read_image(&picture) {
                Ok(image) => Self::show_image(control, &picture, image)?,
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::NotFound | io::ErrorKind::InvalidData
                    ) =>
                {
                    // Keep the attachment reference even if its file is unavailable.
                    let placeholder = png_bytes(DynamicImage::new_rgba8(1, 1))?;
                    control.insert_image(&placeholder, 18, 18, &picture.description())?;
                }
                Err(error) => return Err(error),
            }
            start = range.cpMin + 1;
        }
        control.select(&CHARRANGE::default());
        Ok(())
    }

    fn read_image(&self, picture: &rtf::Picture<'_>) -> io::Result<DynamicImage> {
        let path = self.path.with_file_name("images").join(picture.id);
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

    fn show_image(
        control: &Control,
        picture: &rtf::Picture<'_>,
        image: DynamicImage,
    ) -> io::Result<()> {
        let width = (310 * u32::from(picture.width) / 100).max(1);
        let height = (320 * u32::from(picture.width) / 100).max(1);
        let thumbnail = image.thumbnail(width, height);
        let (width, height) = (thumbnail.width(), thumbnail.height());
        control.insert_image(
            &png_bytes(thumbnail)?,
            width,
            height,
            &picture.description(),
        )
    }

    fn insert_image(&mut self, bytes: &[u8]) -> io::Result<()> {
        if bytes.len() > ASSET_LIMIT / 4 * 3 - 64 {
            return Err(io::Error::other("图片超出记事容量上限"));
        }
        let (image, format) = decode_image(bytes)?;
        let kind = match format {
            ImageFormat::Png => "png",
            ImageFormat::Jpeg => "jpeg",
            ImageFormat::WebP => "webp",
            ImageFormat::Gif => "gif",
            _ => return Err(invalid_image()),
        };
        let id = asset_key(bytes);
        let directory = self.path.with_file_name("images");
        let path = directory.join(&id);
        if !path.exists() {
            let source = format!("data:image/{kind};base64,{}", BASE64_STANDARD.encode(bytes));
            fs::create_dir_all(&directory)?;
            let used = fs::read_dir(&directory)?
                .try_fold(0u64, |total, entry| -> io::Result<u64> {
                    Ok(total + entry?.metadata()?.len())
                })?;
            if used + source.len() as u64 > (DOCUMENT_LIMIT * 3 / 4) as u64 {
                return Err(io::Error::other("记事图片已达到容量上限"));
            }
            config::write_atomic(&path, source.as_bytes())?;
        }
        match self.document.format {
            Format::Rich => Self::show_image(
                &self.control,
                &rtf::Picture {
                    id: &id,
                    width: 100,
                },
                image,
            )?,
            Format::Markdown => self
                .control
                .replace_text(&format!("![图片](note-image:{id})")),
        }
        self.note_changed();
        Ok(())
    }

    fn resize_image(&mut self, delta: i16) -> io::Result<()> {
        if self.document.format != Format::Rich {
            return Ok(());
        }
        let original = self.control.selection();
        let ranges = if original.cpMax == original.cpMin {
            [
                CHARRANGE {
                    cpMin: original.cpMin,
                    cpMax: original.cpMax.saturating_add(1),
                },
                CHARRANGE {
                    cpMin: (original.cpMin - 1).max(0),
                    cpMax: original.cpMax,
                },
            ]
        } else {
            [original, original]
        };
        for range in ranges {
            if range.cpMax - range.cpMin != 1 {
                continue;
            }
            self.control.select(&range);
            let result = self.control.rtf(true);
            self.control.select(&original);
            let selected = result?;
            if let Some(picture) = rtf::selected_picture(&selected) {
                let width = (i16::from(picture.width) + delta).clamp(15, 100) as u8;
                if width == picture.width {
                    return Ok(());
                }
                let picture = rtf::Picture { width, ..picture };
                let image = self.read_image(&picture)?;
                self.control.select(&range);
                let result = Self::show_image(&self.control, &picture, image);
                self.control.select(&range);
                result?;
                self.note_changed();
                return Ok(());
            }
        }
        Err(io::Error::other("请先选中要缩放的图片"))
    }
}

fn layout_control(
    control: &Control,
    current: &mut Option<[i32; 4]>,
    desired: Option<[i32; 4]>,
    raise: bool,
) {
    if *current == desired {
        return;
    }
    if let Some([left, top, right, bottom]) = desired {
        if control.layout(
            RECT {
                left,
                top,
                right,
                bottom,
            },
            raise,
        ) {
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

fn image_limits() -> Limits {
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
        for (id, format) in [("rich", Format::Rich), ("markdown", Format::Markdown)] {
            let mut editor = Editor::open(id.into(), directory.path(), host.0, true).unwrap();
            editor.switch(format).unwrap();
            editor.control.replace_text("已确认的正文");
            editor.observe();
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
        let mut editor = Editor::open("note".into(), directory.path(), host.0, false).unwrap();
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
    fn native_editor_migrates_rich_text_resizes_and_preserves_picture_originals() {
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
        assert!(editor.control.text().contains("你好"));
        let rendered = editor.control.rtf(false).unwrap();
        assert_eq!(
            rtf::selected_picture(&rendered),
            rtf::Picture::new("img-123", 35),
            "{rendered}"
        );
        editor.control.select(&CHARRANGE { cpMin: 2, cpMax: 3 });
        editor.resize_image(-10).unwrap();
        editor.control.select(&CHARRANGE { cpMin: 0, cpMax: 2 });
        editor.action("italic").unwrap();
        editor.save().unwrap();
        let saved: Document = config::read_json(&root.join("document.json")).unwrap();
        let native = saved.rich_rtf.unwrap();
        assert!(
            native.contains(r"{\*\whitefoximage img-123 25}") && native.contains(r"\b\i"),
            "{native}"
        );
        assert_eq!(saved.rich, html);
        assert_eq!(
            fs::read_to_string(root.join("images/img-123")).unwrap(),
            original
        );
        drop(editor);
        let editor = Editor::open("note".into(), directory.path(), host.0, false).unwrap();
        assert_eq!(
            rtf::selected_picture(&editor.control.rtf(false).unwrap()),
            rtf::Picture::new("img-123", 25)
        );
    }

    #[test]
    fn native_editor_keeps_markdown_source_and_preview_separate() {
        let host = Host::new();
        let directory = tempfile::tempdir().unwrap();
        let mut editor = Editor::open("note".into(), directory.path(), host.0, true).unwrap();
        editor.switch(Format::Markdown).unwrap();
        const SOURCE: &str = "# 标题\n**粗体**";
        editor.control.replace_text(SOURCE);
        editor.set_editing(false).unwrap();
        let preview = editor.preview.as_ref().unwrap().text();
        assert!(
            preview.contains("标题") && preview.contains("粗体") && !preview.contains("**"),
            "{preview}"
        );
        editor.set_editing(true).unwrap();
        assert_eq!(editor.control.text(), SOURCE);
    }

    #[test]
    fn markdown_split_and_hybrid_preview_never_replace_source() {
        let host = Host::new();
        unsafe { ShowWindow(host.0, SW_SHOWNOACTIVATE) };
        let directory = tempfile::tempdir().unwrap();
        let mut editor = Editor::open("note".into(), directory.path(), host.0, true).unwrap();
        editor.action("markdown").unwrap();
        editor.control.replace_text("标题\n并排看");
        editor.control.select(&CHARRANGE { cpMin: 0, cpMax: 0 });
        editor.action("heading").unwrap();
        editor.action("md-split").unwrap();
        assert!(editor.layout.unwrap()[3] < editor.preview_layout.unwrap()[1]);
        assert!(editor.preview.as_ref().unwrap().text().starts_with("标题"));
        assert_eq!(editor.control.text(), "# 标题\n并排看");

        editor.action("md-hybrid").unwrap();
        assert!(editor.preview_layout.is_none());
        editor.hybrid_activity = Instant::now() - HYBRID_PREVIEW_DELAY;
        editor.update();
        assert_eq!(editor.layout, editor.preview_layout);
        editor.control.select(&CHARRANGE { cpMin: 4, cpMax: 4 });
        editor.control.replace_text("😀");
        editor.poll().unwrap();
        editor.update();
        assert!(editor.preview_layout.is_none());
        assert_eq!(editor.control.text(), "# 标题😀\n并排看");
        editor.save().unwrap();
        let saved: Document = config::read_json(&editor.path).unwrap();
        assert_eq!(saved.markdown_mode, MarkdownMode::Hybrid);
        assert_eq!(saved.markdown, "# 标题😀\n并排看");
    }

    #[test]
    fn rich_hyperlinks_and_attachments_survive_native_streaming() {
        use windows_sys::Win32::{
            Foundation::POINT,
            UI::{
                Controls::EM_POSFROMCHAR,
                WindowsAndMessaging::{WM_LBUTTONDOWN, WM_LBUTTONUP},
            },
        };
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
        let content = saved.rich_rtf.unwrap();
        assert!(
            content.contains("HYPERLINK") && content.contains("note-file:"),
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
        let handle = editor.control.handle();
        let click = |text| {
            let position = editor.control.find(0, text).unwrap().cpMin;
            let mut point = POINT::default();
            unsafe {
                SendMessageW(
                    handle,
                    EM_POSFROMCHAR,
                    &mut point as *mut _ as usize,
                    position as isize,
                );
                let location = (((point.y + 4) << 16) | (point.x + 3)) as isize;
                SendMessageW(handle, WM_LBUTTONDOWN, 1, location);
                SendMessageW(handle, WM_LBUTTONUP, 0, location);
            }
            editor.control.take_link()
        };
        assert_eq!(
            click("链接").as_deref(),
            Some("https://example.com/a?x=1&y=2")
        );
        assert_eq!(
            click("报告").as_deref(),
            Some(format!("note-file:{id}").as_str())
        );
    }
}
