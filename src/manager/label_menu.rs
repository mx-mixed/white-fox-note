use super::{App, Page, desktop, snapshot_layer};
use crate::labels::Hidden;
use crate::{ClickAway, LabelAction, LabelMenu, with_app};
use chrono::Local;
use slint::{ComponentHandle, PhysicalPosition};
use std::{
    ptr::null_mut,
    time::{Duration, Instant},
};
use windows_sys::Win32::Foundation::RECT;

pub(super) struct OpenMenu {
    id: String,
    view: LabelMenu,
    offset: f32,
    pending: Option<(Placement, Instant)>,
    _shadow: Option<desktop::LayeredWindow>,
}

impl Drop for OpenMenu {
    fn drop(&mut self) {
        let _ = self.view.hide();
    }
}

struct Placement {
    window: RECT,
    face: RECT,
    arrow: f32,
}

fn placement(menu: &LabelMenu, bar: RECT, area: RECT, center: f32, scale: f32) -> Placement {
    let px = |v: f32| (scale * v).round() as i32;
    let width = px(menu.get_body_width());
    let height = px(menu.get_body_height());
    let left = (bar.right + px(14.)).min(area.right - width).max(area.left);
    let anchor = bar.top + px(center);
    let top = (anchor - px(26.)).min(area.bottom - height).max(area.top);
    let x = px(menu.get_inset_x());
    let y = px(menu.get_inset_y());
    Placement {
        window: RECT {
            left: left - x,
            top: top - y,
            right: left + width + x,
            bottom: top + height + px(24.),
        },
        face: RECT {
            left: x,
            top: y,
            right: x + width,
            bottom: y + height,
        },
        arrow: ((anchor - top) as f32 / scale).clamp(16., menu.get_body_height() - 16.),
    }
}

impl App {
    pub(crate) fn label_menu(&mut self, id: &str, center: f32) {
        self.cancel_label_drag();
        self.close_label_menu();
        let Some(label) = self.config.label(id) else {
            return;
        };
        let Some(owner) = desktop::hwnd(self.sidebar.window()) else {
            return;
        };
        let (Some(bar), Ok(area), Ok(view)) =
            (desktop::rect(owner), desktop::work_area(), LabelMenu::new())
        else {
            return;
        };
        view.set_palette(label.color as i32);
        view.set_hidden_label(self.prefs.labels.hidden(id, Local::now().date_naive()));
        view.set_trashed(self.prefs.labels.trash.contains(id));
        view.on_cancel(|| with_app(App::close_label_menu));
        view.on_choose(|action| {
            with_app(|app| {
                let Some(open) = &app.workspace.label_menu else {
                    return;
                };
                let id = open.id.clone();
                app.close_label_menu();
                app.apply_menu_action(&id, action);
            })
        });
        view.window().on_close_requested(|| {
            with_app(App::close_label_menu);
            slint::CloseRequestResponse::KeepWindowShown
        });
        let scale = self.sidebar.window().scale_factor();
        let position = placement(&view, bar, area, center, scale);
        let bounds = position.window;
        view.set_arrow_y(position.arrow);
        view.window()
            .set_position(PhysicalPosition::new(bounds.left, bounds.top));
        // Only the transparent rim needs a layered bitmap. The clipped Slint
        // window sits above it and handles all interaction and keyboard focus.
        let shadow = snapshot_layer(view.window(), scale, bounds);
        if view.show().is_err() {
            return;
        }
        self.sidebar.set_menu_label(id.into());
        self.workspace.label_menu = Some(OpenMenu {
            id: id.into(),
            view,
            offset: self.sidebar.get_list_offset(),
            pending: Some((position, Instant::now())),
            _shadow: shadow,
        });
        self.check_label_menu();
    }

    pub(crate) fn close_label_menu(&mut self) {
        if self.workspace.label_menu.take().is_some() {
            self.sidebar.set_menu_label("".into());
            if let Some(watcher) = &self.click_away {
                watcher.set_menu(null_mut());
            }
            if self.panel_handle.is_null() {
                self.click_away.take();
            }
        }
    }

    pub(crate) fn check_label_menu(&mut self) {
        let Some(open) = &mut self.workspace.label_menu else {
            return;
        };
        if self.sidebar.get_list_offset() != open.offset || self.config.label(&open.id).is_none() {
            self.close_label_menu();
            return;
        }
        // winit can defer creating the HWND until the event that requested
        // the menu returns. Retain the Slint window until it can be attached.
        if let Some((position, since)) = &open.pending {
            let (Some(owner), Some(handle)) = (
                desktop::hwnd(self.sidebar.window()),
                desktop::hwnd(open.view.window()),
            ) else {
                if since.elapsed() > Duration::from_secs(1) {
                    self.close_label_menu();
                }
                return;
            };
            desktop::tool_window(handle, owner);
            let radius =
                (open.view.get_radius() * self.sidebar.window().scale_factor()).round() as i32;
            if !desktop::clip_menu(handle, position.face, radius)
                || !desktop::place(handle, position.window, true)
            {
                self.close_label_menu();
                return;
            }
            let watcher = self
                .click_away
                .get_or_insert_with(|| ClickAway::watch(owner, null_mut()));
            watcher.set_menu(handle);
            desktop::foreground(handle);
            open.view.invoke_focus_menu();
            open.pending = None;
        } else if self
            .click_away
            .as_ref()
            .is_none_or(ClickAway::menu_dismissed)
        {
            self.close_label_menu();
        }
    }

    fn apply_menu_action(&mut self, id: &str, action: LabelAction) {
        if self.config.label(id).is_none() {
            return;
        }
        let trash = self.prefs.labels.trash.contains(id);
        if trash != (self.workspace.page == Page::Trash)
            || trash != matches!(action, LabelAction::Restore | LabelAction::Erase)
        {
            return;
        }
        match action {
            LabelAction::Edit => return self.select_label(id, None, true),
            LabelAction::Hide => {
                self.prefs.labels.hidden.insert(id.into(), Hidden::Always);
            }
            LabelAction::Reveal => {
                self.prefs.labels.hidden.remove(id);
            }
            LabelAction::Today => {
                self.prefs
                    .labels
                    .hidden
                    .insert(id.into(), Hidden::Today(Local::now().date_naive()));
            }
            LabelAction::Trash => {
                self.prefs.labels.trash.insert(id.into());
            }
            LabelAction::Restore => {
                self.prefs.labels.trash.remove(id);
            }
            LabelAction::Erase => return self.request_delete(id),
        }
        if self.selected.as_deref() == Some(id)
            && !self.visible_label_ids().iter().any(|key| key == id)
        {
            self.close_panel();
        }
        if matches!(action, LabelAction::Trash | LabelAction::Restore) {
            self.checked_reset_minute = None;
            self.check_scheduled_resets();
        }
        self.save_preferences();
        self.refresh();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{click, test_app};
    use slint::{
        PhysicalSize,
        platform::{Key, WindowEvent},
    };
    use std::{cell::Cell, rc::Rc};

    #[test]
    fn menu_commands_match_visible_rows_and_keyboard_navigation() {
        let dir = tempfile::tempdir().unwrap();
        let _app = test_app(dir.path(), serde_json::json!({"labels":[]}));
        let menu = LabelMenu::new().unwrap();
        let choice = Rc::new(Cell::new(None));
        let result = choice.clone();
        menu.on_choose(move |action| result.set(Some(action)));
        menu.show().unwrap();
        let win = menu.window();
        win.set_size(PhysicalSize::new(222, 223));
        menu.invoke_focus_menu();
        let snapshot = win.take_snapshot().unwrap();
        assert_eq!(snapshot.as_slice()[0].a, 0);
        let highlight = snapshot.as_slice()[40 * 222 + 139];
        assert!(highlight.r > 245 && highlight.g > 221 && highlight.b < 220);
        for (y, expected) in [
            (42., LabelAction::Edit),
            (82., LabelAction::Hide),
            (122., LabelAction::Today),
            (173., LabelAction::Trash),
        ] {
            click(win, 90., y);
            assert_eq!(choice.take(), Some(expected));
        }
        menu.set_hidden_label(true);
        click(win, 90., 82.);
        assert_eq!(choice.take(), Some(LabelAction::Reveal));
        menu.set_trashed(true);
        win.set_size(PhysicalSize::new(222, 143));
        click(win, 90., 42.);
        assert_eq!(choice.take(), Some(LabelAction::Restore));
        click(win, 90., 93.);
        assert_eq!(choice.take(), Some(LabelAction::Erase));
        menu.invoke_focus_menu();
        for key in [Key::UpArrow, Key::Return] {
            win.dispatch_event(WindowEvent::KeyPressed { text: key.into() });
        }
        assert_eq!(choice.take(), Some(LabelAction::Restore));
    }

    #[test]
    fn menu_tracks_row_center_and_stays_inside_the_work_area() {
        let dir = tempfile::tempdir().unwrap();
        let _app = test_app(dir.path(), serde_json::json!({"labels":[]}));
        let menu = LabelMenu::new().unwrap();
        for scale in [1., 1.25, 1.5, 2.] {
            let bar = RECT {
                left: 0,
                top: 40,
                right: (216. * scale) as i32,
                bottom: 840,
            };
            let work = RECT {
                left: bar.right,
                top: 40,
                right: 1600,
                bottom: 840,
            };
            for trash in [false, true] {
                menu.set_trashed(trash);
                for y in [110., 760. / scale] {
                    let p = placement(&menu, bar, work, y, scale);
                    assert!(p.window.left + p.face.left > bar.right);
                    assert!(p.window.top + p.face.top >= work.top);
                    assert!(p.window.top + p.face.bottom <= work.bottom);
                    let arrow = p.window.top + p.face.top + (p.arrow * scale).round() as i32;
                    assert!(arrow.abs_diff(bar.top + (y * scale).round() as i32) <= 1);
                }
            }
        }
    }

    #[test]
    fn actions_apply_only_to_their_label_and_page() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = test_app(
            dir.path(),
            serde_json::json!({"labels":[
                {"id":"a","title":"周报"},{"id":"b","title":"备份"}
            ]}),
        );
        app.apply_menu_action("a", LabelAction::Today);
        assert_eq!(app.visible_label_ids(), ["b"]);
        app.apply_menu_action("a", LabelAction::Reveal);
        app.apply_menu_action("b", LabelAction::Trash);
        assert_eq!(app.visible_label_ids(), ["a"]);
        app.apply_menu_action("b", LabelAction::Restore);
        assert!(app.prefs.labels.trash.contains("b"));
        app.workspace.page = Page::Trash;
        app.apply_menu_action("b", LabelAction::Restore);
        assert!(app.prefs.labels.trash.is_empty());
    }
}
