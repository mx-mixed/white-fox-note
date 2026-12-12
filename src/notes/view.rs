mod controller;

use super::{clipboard_png, markdown_tools, native, read_image, rtf, store_image};
use crate::Panel;
use controller::Controller;
use i_slint_core::{items::EventResult, window::WindowInner};
use i_slint_markdown::{Editor, Selection};
use slint::{ComponentHandle, Image, Rgba8Pixel, SharedPixelBuffer, platform::Clipboard};
use std::{
    cell::RefCell,
    collections::HashMap,
    io,
    path::{Path, PathBuf},
    rc::Rc,
};
use windows::Win32::UI::Controls::RichEdit::CHARRANGE;
use windows_sys::Win32::Foundation::HWND;

struct Pictures {
    path: PathBuf,
    loaded: HashMap<String, (Image, (u32, u32))>,
}

impl Pictures {
    fn get(&mut self, url: &str) -> Option<(Image, (u32, u32))> {
        let id = url.strip_prefix("note-image:")?;
        let picture = rtf::Picture::new(id, 100)?;
        if let Some(entry) = self.loaded.get(id) {
            return Some(entry.clone());
        }
        let original = read_image(&self.path, &picture).ok()?;
        let size = (original.width(), original.height());
        let pixels = original
            .thumbnail(size.0.min(800), size.1.min(800))
            .into_rgba8();
        let buffer = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(
            pixels.as_raw(),
            pixels.width(),
            pixels.height(),
        );
        let result = (Image::from_rgba8(buffer), size);
        if self.loaded.len() >= 16 {
            self.loaded.clear();
        }
        self.loaded.insert(id.to_owned(), result.clone());
        Some(result)
    }
}

pub(super) struct View {
    ui: Panel,
    controller: Rc<RefCell<Controller>>,
    link: Rc<RefCell<Option<String>>>,
    error: Rc<RefCell<Option<io::Error>>>,
    _pictures: Rc<RefCell<Pictures>>,
}

impl View {
    pub fn new(ui: &Panel, path: &Path, owner: HWND) -> Self {
        let link = Rc::new(RefCell::new(None));
        let error = Rc::new(RefCell::new(None));
        let pictures = Rc::new(RefCell::new(Pictures {
            path: path.to_owned(),
            loaded: HashMap::new(),
        }));
        let sizes = Rc::downgrade(&pictures);
        let fonts = WindowInner::from_pub(ui.window())
            .context()
            .font_context()
            .borrow()
            .inner
            .clone();
        let engine = i_slint_markdown::layout::LayoutEngine::with_font_context(fonts);
        let mut c = Controller::with_engine("", ui.get_editor_width().max(100.), engine);
        c.font.family = "Microsoft YaHei UI".into();
        c.eng.image_size =
            Box::new(move |url| sizes.upgrade()?.borrow_mut().get(url).map(|(_, size)| size));
        let controller = Rc::new(RefCell::new(c));

        let images = Rc::downgrade(&pictures);
        ui.on_editor_image(move |url| {
            images
                .upgrade()
                .and_then(|images| images.borrow_mut().get(url.as_str()))
                .map(|(image, _)| image)
                .unwrap_or_default()
        });
        let queue = Rc::downgrade(&link);
        ui.on_editor_open_link(move |url| {
            if let Some(queue) = queue.upgrade() {
                queue.replace(Some(url.to_string()));
            }
        });
        let weak = ui.as_weak();
        ui.on_editor_clipboard_read(move || {
            weak.upgrade()
                .and_then(|ui| {
                    WindowInner::from_pub(ui.window())
                        .context()
                        .platform()
                        .clipboard_text(Clipboard::DefaultClipboard)
                })
                .unwrap_or_default()
                .into()
        });
        let weak = ui.as_weak();
        ui.on_editor_clipboard_write(move |text| {
            if let Some(ui) = weak.upgrade() {
                WindowInner::from_pub(ui.window())
                    .context()
                    .platform()
                    .set_clipboard_text(text.as_str(), Clipboard::DefaultClipboard);
            }
        });
        let errors = Rc::downgrade(&error);
        let path = path.to_owned();
        ui.on_editor_clipboard_read_image(move || {
            let Some(errors) = errors.upgrade() else {
                return Default::default();
            };
            let result = clipboard_png(owner)
                .and_then(|data| data.map(|bytes| store_image(&path, &bytes)).transpose());
            match result {
                Ok(Some((id, _))) => format!("note-image:{id}").into(),
                Ok(None) => Default::default(),
                Err(e) => {
                    errors.replace(Some(e));
                    Default::default()
                }
            }
        });
        // Panel outlives individual notes. All callbacks must stop using their
        // document when it closes, even if a deferred Slint event arrives.
        macro_rules! bind {
            ($handler:ident, $editing:expr, |$ctrl:ident,$panel:ident $(,$arg:ident)*| $body:expr) => {{
                let weak=ui.as_weak();
                let state=Rc::downgrade(&controller);
                ui.$handler(move |$($arg),*|{
                    if let (Some(panel),Some(state))=(weak.upgrade(),state.upgrade())
                        && panel.get_md_visible() && (!$editing || !panel.get_md_read_only())
                        && let Ok(mut state)=state.try_borrow_mut(){
                        let $ctrl=&mut *state;
                        let $panel=&panel;
                        $body
                    }
                });
            }};
        }
        bind!(
            on_editor_content_pressed,
            false,
            |c, u, x, y, ctrl, shift| {
                native::preview_focused();
                c.press_at_mods(x, y, ctrl, shift, u);
            }
        );
        bind!(on_editor_content_double_clicked, true, |c, u, x, y| c
            .double_click_at(x, y, u));
        bind!(on_editor_content_dragged, true, |c, u, x, y| c
            .drag(0, x, y, u));
        bind!(on_editor_content_released, true, |c, u, x, y| c
            .release_at(x, y, u));
        bind!(on_editor_content_hover, false, |c, u, x, y| c
            .hover_at(x, y, u));
        bind!(on_editor_content_context, true, |c, u, x, y| {
            native::preview_focused();
            c.ctx_open_at(x, y, u);
        });
        bind!(on_editor_ctx_action, true, |c, u, name| c
            .ctx_action(&name, u));
        bind!(on_editor_ctx_dismissed, false, |c, u| c.ctx_dismiss(u));
        bind!(on_editor_deco_clicked, true, |c, u, index, payload| c
            .deco_click(index, &payload, u));
        bind!(on_editor_overlay_edited, true, |c, u, text| {
            native::preview_focused();
            c.handle_edited(&text, u);
        });
        let weak = ui.as_weak();
        let state = Rc::downgrade(&controller);
        ui.on_editor_overlay_key_pressed(move |event| {
            if let (Some(ui), Some(state)) = (weak.upgrade(), state.upgrade())
                && ui.get_md_visible()
                && !ui.get_md_read_only()
                && let Ok(mut c) = state.try_borrow_mut()
            {
                native::preview_focused();
                c.handle_key(&event, &ui)
            } else {
                EventResult::Reject
            }
        });
        bind!(on_editor_link_popup_applied, true, |c, u, url| c
            .link_popup_applied(&url, u));
        bind!(on_editor_link_popup_alt_applied, true, |c, u, alt| c
            .link_popup_alt_applied(&alt, u));
        bind!(on_editor_link_popup_removed, true, |c, u| c
            .link_popup_removed(u));
        bind!(on_editor_link_popup_dismissed, false, |c, u| c
            .link_popup_dismissed(u));
        bind!(on_editor_action, true, |c, u, name| c.action(&name, u));
        bind!(
            on_editor_content_width_changed,
            false,
            |c, u, w| if w > 50. {
                c.set_width(w);
                c.reproject(u);
            }
        );
        bind!(on_editor_scrolled, false, |c, u, dy, ctrl| if ctrl {
            c.zoom(if dy > 0. { 1.1 } else { 1. / 1.1 }, u)
        } else {
            c.scroll(dy, u)
        });
        bind!(on_editor_scroll_thumb_dragged, false, |c, u, dy, h, t| c
            .scroll_thumb_dragged(dy, h, t, u));
        bind!(on_editor_scroll_page, false, |c, u, up| c
            .scroll_page(up, u));
        bind!(on_editor_find_changed, true, |c, u, q| c
            .find_set_query(&q, u));
        bind!(on_editor_find_next, true, |c, u| c.find_step(false, u));
        bind!(on_editor_find_prev, true, |c, u| c.find_step(true, u));
        bind!(on_editor_find_replace, true, |c, u, text| c
            .find_replace(&text, u));
        bind!(on_editor_find_replace_all, true, |c, u, text| c
            .find_replace_all(&text, u));
        bind!(on_editor_find_close, false, |c, u| c.find_close(u));
        bind!(on_editor_find_options_changed, true, |c, u| {
            c.find_match_case = u.get_editor_find_case();
            c.find_whole_word = u.get_editor_find_word();
            c.find_idx = 0;
            c.reproject(u);
        });
        Self {
            ui: ui.clone_strong(),
            controller,
            link,
            error,
            _pictures: pictures,
        }
    }

    pub fn refresh(&self, source: &str, range: CHARRANGE) {
        let mut c = self.controller.borrow_mut();
        if c.clean_src != source {
            c.ed = Editor::new(source);
            c.mark_clean();
        }
        c.ed.sel = Selection::range(
            markdown_tools::byte_offset(source, range.cpMin),
            markdown_tools::byte_offset(source, range.cpMax),
        );
        c.set_width(self.ui.get_editor_width().max(100.));
        c.reproject(&self.ui);
    }

    pub fn selection(&self) -> CHARRANGE {
        let c = self.controller.borrow();
        let src = c.ed.source();
        CHARRANGE {
            cpMin: markdown_tools::count(&src[..c.ed.sel.start()]),
            cpMax: markdown_tools::count(&src[..c.ed.sel.end()]),
        }
    }

    pub fn close_popups(&self) {
        let mut c = self.controller.borrow_mut();
        c.ctx_dismiss(&self.ui);
        c.find_open = false;
        c.find_matches.clear();
        self.ui.set_editor_find_visible(false);
        self.ui.set_editor_hover_tip(Default::default());
    }

    pub fn focus(&self) {
        self.ui.invoke_editor_focus();
    }

    pub fn action(&self, name: &str) -> bool {
        let command = match name {
            "bold" | "italic" | "strike" | "code" | "bullet" => name,
            "check" => "task",
            "numbered" => "ordered",
            "heading" => "cycleh",
            _ => return false,
        };
        self.controller.borrow_mut().action(command, &self.ui);
        true
    }

    pub fn change(&self) -> Option<(String, String)> {
        if !self.ui.get_dirty() {
            return None;
        }
        let mut c = self.controller.borrow_mut();
        let source = c.ed.source();
        let base = std::mem::replace(&mut c.clean_src, source.clone());
        self.ui.set_dirty(false);
        Some((base, source))
    }
    #[cfg(test)]
    pub fn checkbox_point(&self) -> Option<(f32, f32)> {
        self.controller.borrow_mut().checkbox_point()
    }
    pub fn take_link(&self) -> Option<String> {
        self.link.take()
    }
    pub fn check_error(&self) -> io::Result<()> {
        self.error.take().map_or(Ok(()), Err)
    }
    pub fn save_requested(&self) -> bool {
        self.controller.borrow().take_save_requested()
    }
}

impl Drop for View {
    fn drop(&mut self) {
        self.ui.set_document(Default::default());
        self.ui.set_active_text(Default::default());
        self.ui.set_blocks(Default::default());
        self.ui.set_editor_ctx_visible(false);
        self.ui.set_editor_find_visible(false);
        self.ui.set_editor_link_popup(Default::default());
        self.ui.set_dirty(false);
        self.ui.set_viewport_y(0.);
        self.ui.set_editor_hover_tip(Default::default());
        self.ui.set_editor_hover_interactive(false);
        self.ui.set_editor_find_query(Default::default());
    }
}
