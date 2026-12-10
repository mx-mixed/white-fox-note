use crate::{config, desktop};
use pulldown_cmark::{CowStr, Event, Options, Parser, Tag, html};
use raw_window_handle::HasWindowHandle;
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    fs, io,
    path::{Path, PathBuf},
    sync::mpsc::{self, Receiver},
};
use windows_sys::Win32::Foundation::HWND;
use wry::{
    Rect, WebContext, WebView, WebViewBuilder,
    dpi::{PhysicalPosition, PhysicalSize},
};

const DOCUMENT_LIMIT: usize = 48 * 1024 * 1024;
const ASSET_LIMIT: usize = 12 * 1024 * 1024;

#[derive(Clone, Copy, Default, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Format {
    #[default]
    Rich,
    Markdown,
}

#[derive(Default, Deserialize, Serialize)]
#[serde(default)]
struct Document {
    format: Format,
    rich: String,
    markdown: String,
}

#[derive(Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum EventFromEditor {
    Ready,
    Title { text: String },
    LabelKind { task: bool },
    Reset { value: String },
    Format { format: Format },
    Body { format: Format, text: String },
    Image { id: String, source: String },
    Dialog { open: bool },
}

pub struct Editor {
    pub id: String,
    pub dialog_open: bool,
    pub ready: bool,
    webview: WebView,
    _context: WebContext,
    events: Receiver<EventFromEditor>,
    document: Document,
    images: HashMap<String, String>,
    path: PathBuf,
    size: (i32, i32, i32),
    dirty: bool,
}

impl Editor {
    pub fn open(
        id: String,
        directory: &Path,
        window: &impl HasWindowHandle,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        let digest = ring::digest::digest(&ring::digest::SHA256, id.as_bytes());
        let name: String = digest
            .as_ref()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        let path = directory.join("notes").join(name).join("document.json");
        let document = match config::read_json(&path) {
            Ok(document) => document,
            Err(error) if error.kind() == io::ErrorKind::NotFound => Document::default(),
            Err(error) => return Err(error.into()),
        };
        let images = load_images(&path.with_file_name("images"))?;
        let (out, events) = mpsc::channel();
        let mut context = WebContext::new(Some(directory.join("note-webview")));
        let webview = WebViewBuilder::new_with_web_context(&mut context)
            .with_html(include_str!("../ui/note.html"))
            .with_navigation_handler(|uri| {
                uri == "about:blank" || uri.starts_with("data:text/html")
            })
            .with_ipc_handler(move |request| {
                let message = request.body();
                if message.len() <= DOCUMENT_LIMIT
                    && let Ok(event) = serde_json::from_str(message)
                {
                    let _ = out.send(event);
                }
            })
            .with_bounds(Rect {
                position: PhysicalPosition::new(0, 74).into(),
                size: PhysicalSize::new(1, 1).into(),
            })
            .build_as_child(window)?;
        Ok(Self {
            id,
            dialog_open: false,
            ready: false,
            webview,
            _context: context,
            events,
            document,
            images,
            path,
            size: (0, 0, 0),
            dirty: false,
        })
    }

    pub fn events(&self) -> Vec<EventFromEditor> {
        self.events.try_iter().take(128).collect()
    }

    pub fn view(&self, title: &str, reset: Option<&str>, editing: bool, can_switch: bool) {
        if !self.ready {
            return;
        }
        let payload = serde_json::json!({
            "title":title, "reset":reset, "editing":editing, "allowKind":can_switch,
            "data": {"format":self.document.format, "rich":self.document.rich, "markdown":self.document.markdown,"images":self.images},
            "preview": render_markdown(&self.document.markdown)
        });
        let _ = self
            .webview
            .evaluate_script(&format!("window.noteView({payload})"));
    }

    pub fn update(&mut self, width: i32, height: i32, handle: HWND) {
        let top = desktop::scale(handle, 72);
        let inset = desktop::scale(handle, 9);
        let width = (width - inset * 2).max(1);
        let height = (height - top - inset).max(1);
        let size = (width, height, top);
        if self.size != size {
            let _ = self.webview.set_bounds(Rect {
                position: PhysicalPosition::new(inset, top).into(),
                size: PhysicalSize::new(width as u32, height as u32).into(),
            });
            self.size = size;
        }
    }

    pub fn save(&mut self) -> io::Result<()> {
        if !self.dirty {
            return Ok(());
        }
        let bytes = serde_json::to_vec(&self.document).map_err(io::Error::other)?;
        if bytes.len() > DOCUMENT_LIMIT {
            return Err(io::Error::other("单条记事已达到容量上限"));
        }
        fs::create_dir_all(self.path.parent().unwrap())?;
        config::write_atomic(&self.path, &bytes)?;
        self.dirty = false;
        Ok(())
    }

    pub fn report(&self, message: &str) {
        let text = serde_json::json!(message);
        let _ = self
            .webview
            .evaluate_script(&format!("window.noteNotice({text})"));
    }

    pub fn set_format(&mut self, format: Format) {
        self.document.format = format;
        self.dirty = true;
    }

    pub fn set_body(&mut self, format: Format, text: String) {
        let slot = match format {
            Format::Rich => &mut self.document.rich,
            Format::Markdown => &mut self.document.markdown,
        };
        if *slot != text {
            *slot = text;
            self.dirty = true;
        }
    }

    pub fn insert_image(&mut self, id: String, source: String) -> io::Result<()> {
        let size: usize = self.images.values().map(String::len).sum();
        if !valid_image(&source)
            || !asset_id(&id)
            || self.images.contains_key(&id)
            || size + source.len() > DOCUMENT_LIMIT * 3 / 4
        {
            return Err(io::Error::other("图片类型或体积超出记事支持范围"));
        }
        let directory = self.path.with_file_name("images");
        fs::create_dir_all(&directory)?;
        config::write_atomic(&directory.join(&id), source.as_bytes())?;
        self.images.insert(id, source);
        Ok(())
    }
}

fn valid_image(source: &str) -> bool {
    source.len() <= ASSET_LIMIT
        && [
            "data:image/png;base64,",
            "data:image/jpeg;base64,",
            "data:image/webp;base64,",
            "data:image/gif;base64,",
        ]
        .iter()
        .any(|prefix| source.starts_with(prefix))
}

fn load_images(directory: &Path) -> io::Result<HashMap<String, String>> {
    let entries = match fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(HashMap::new()),
        Err(err) => return Err(err),
    };
    let mut images = HashMap::new();
    let mut total = 0;
    for entry in entries {
        let entry = entry?;
        let Some(name) = entry
            .file_name()
            .into_string()
            .ok()
            .filter(|name| asset_id(name))
        else {
            continue;
        };
        let metadata = entry.metadata()?;
        if !metadata.is_file() || metadata.len() > ASSET_LIMIT as u64 {
            continue;
        }
        let source = fs::read_to_string(entry.path())?;
        if valid_image(&source) && total + source.len() <= DOCUMENT_LIMIT * 3 / 4 {
            total += source.len();
            images.insert(name, source);
        }
    }
    Ok(images)
}

fn asset_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
}

fn render_markdown(source: &str) -> String {
    let parser = Parser::new_ext(
        source,
        Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TABLES | Options::ENABLE_TASKLISTS,
    );
    let safe = parser.map(|event| match event {
        Event::Html(text) | Event::InlineHtml(text) => Event::Text(text),
        Event::Start(Tag::Link {
            link_type,
            title,
            id,
            ..
        }) => Event::Start(Tag::Link {
            link_type,
            dest_url: CowStr::Borrowed("#"),
            title,
            id,
        }),
        Event::Start(Tag::Image {
            link_type,
            dest_url,
            title,
            id,
        }) => Event::Start(Tag::Image {
            link_type,
            dest_url: if dest_url.strip_prefix("note-image:").is_some_and(asset_id) {
                dest_url
            } else {
                CowStr::Borrowed("")
            },
            title,
            id,
        }),
        event => event,
    });
    let mut rendered = String::new();
    html::push_html(&mut rendered, safe);
    rendered
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn markdown_preview_renders_formatting_and_limits_active_content() {
        let html = render_markdown(
            "**bold** ~~gone~~\n\n![safe](note-image:abc) ![external](https://example.com/image)\n\n<script>test</script>\n\n[bad](javascript:alert)",
        );
        assert!(html.contains("<strong>bold</strong>") && html.contains("<del>gone</del>"));
        assert!(html.contains("note-image:abc") && !html.contains("https://example.com"));
        assert!(!html.contains("<script>") && !html.contains("javascript:"));
    }

    #[test]
    #[ignore = "requires the installed Windows WebView2 runtime"]
    fn native_editor_receives_rich_edits_and_saves_lossless_assets() {
        use raw_window_handle::{HandleError, RawWindowHandle, Win32WindowHandle, WindowHandle};
        use std::{
            num::NonZeroIsize,
            ptr::{null, null_mut},
            time::{Duration, Instant},
        };
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, DispatchMessageW, MSG, PM_REMOVE, PeekMessageW,
            TranslateMessage, WS_POPUP,
        };

        struct Host(HWND);
        impl HasWindowHandle for Host {
            fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
                let raw = Win32WindowHandle::new(NonZeroIsize::new(self.0 as isize).unwrap());
                Ok(unsafe { WindowHandle::borrow_raw(RawWindowHandle::Win32(raw)) })
            }
        }
        impl Drop for Host {
            fn drop(&mut self) {
                unsafe { DestroyWindow(self.0) };
            }
        }

        fn wait_for(
            editor: &Editor,
            condition: impl Fn(&EventFromEditor) -> bool,
        ) -> EventFromEditor {
            let deadline = Instant::now() + Duration::from_secs(15);
            loop {
                unsafe {
                    let mut message = MSG::default();
                    while PeekMessageW(&mut message, null_mut(), 0, 0, PM_REMOVE) != 0 {
                        TranslateMessage(&message);
                        DispatchMessageW(&message);
                    }
                }
                if let Some(event) = editor.events().into_iter().find(&condition) {
                    return event;
                }
                assert!(
                    Instant::now() < deadline,
                    "WebView2 did not return the editor event"
                );
                std::thread::sleep(Duration::from_millis(10));
            }
        }

        let handle = unsafe {
            CreateWindowExW(
                0,
                desktop::wide("STATIC").as_ptr(),
                null(),
                WS_POPUP,
                0,
                0,
                370,
                510,
                null_mut(),
                null_mut(),
                null_mut(),
                null(),
            )
        };
        assert!(!handle.is_null());
        let host = Host(handle);
        let directory = tempfile::tempdir().unwrap();
        let mut editor = Editor::open("note".into(), directory.path(), &host).unwrap();
        wait_for(&editor, |event| matches!(event, EventFromEditor::Ready));
        editor.ready = true;
        editor.view("Test", Some("0 0 * * *"), true, true);
        editor
            .webview
            .evaluate_script(
                r#"
            rich.innerHTML = 'formatted<img data-asset="sample" data-width="100">';
            rich.focus();
            const range = document.createRange();
            range.selectNodeContents(rich.firstChild);
            window.getSelection().removeAllRanges();
            window.getSelection().addRange(range);
            document.querySelector('[data-command=bold]').click();
            chooseImage(rich.querySelector('img'));
            el('resize').value = '35';
            el('resize').dispatchEvent(new Event('input'));
        "#,
            )
            .unwrap();
        let EventFromEditor::Body { format, text } = wait_for(
            &editor,
            |event| matches!(event, EventFromEditor::Body { text, .. } if text.contains("data-width=\"35\"")),
        ) else {
            unreachable!()
        };
        assert!(text.contains("<b>formatted</b>") && text.contains("data-width=\"35\""));
        let source = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+aohsAAAAASUVORK5CYII=";
        editor.insert_image("sample".into(), source.into()).unwrap();
        editor.set_body(format, text);
        editor.save().unwrap();
        assert_eq!(
            load_images(&editor.path.with_file_name("images")).unwrap()["sample"],
            source
        );
        let saved: Document = config::read_json(&editor.path).unwrap();
        assert!(saved.rich.contains("data-width=\"35\""));
    }
}
