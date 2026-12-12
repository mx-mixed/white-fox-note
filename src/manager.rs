mod task_editor;

use crate::{
    App, LabelPreview, Status,
    config::{Config, LabelColor, LabelKind},
    desktop::{self, PanelAnchor},
    labels::{Hidden, Page},
    model,
    notes::Editor,
    tray::{Menu, Tray},
};
use chrono::{Local, NaiveDate};
use serde_json::{Value, json};
use slint::{ComponentHandle, Model, PhysicalSize, Timer, TimerMode, platform::WindowEvent};
use std::{
    io,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{POINT, RECT},
    UI::Input::KeyboardAndMouse::GetDoubleClickTime,
};

#[derive(Default)]
pub struct Workspace {
    pub page: Page,
    pub sidebar_pin: bool,
    pub panel_pin: bool,
    pub panel_detached: bool,
    pub editing: bool,
    task_being_edited: Option<String>,
    cron_draft: Vec<String>,
    pub day: Option<NaiveDate>,
    reveal_until: Option<Instant>,
    label_press: Option<(String, Instant)>,
    label_drag: Option<LabelDrag>,
    label_drag_timer: Timer,
    armed_label: Option<String>,
    panel_drag: Option<(POINT, RECT)>,
}

struct LabelDrag {
    id: String,
    origin: POINT,
    card: RECT,
    double_press: bool,
    preview: Option<desktop::LayeredWindow>,
}

const DRAG_THRESHOLD: f32 = 4.0;

fn insertion_slot(y: f32, height: f32, spacing: f32, count: usize) -> usize {
    (((y - height / 2.0) / (height + spacing)).floor() as i32 + 1).clamp(0, count as i32) as usize
}

#[cfg(test)]
mod drag_tests {
    use super::insertion_slot;

    #[test]
    fn insertion_slots_follow_row_centers_as_the_list_scrolls() {
        let slot = |pointer: f32, scroll: f32| insertion_slot(pointer + scroll, 49.0, 9.0, 5);
        assert_eq!(slot(0.0, 0.0), 0);
        assert_eq!(slot(24.0, 0.0), 0);
        assert_eq!(slot(25.0, 0.0), 1);
        assert_eq!(slot(81.0, 0.0), 1);
        assert_eq!(slot(83.0, 0.0), 2);
        assert_eq!(slot(25.0, 116.0), 3);
        assert_eq!(slot(300.0, 116.0), 5);
    }
}

fn label_preview(
    row: crate::LabelRow,
    blink: bool,
    scale: f32,
    bounds: RECT,
) -> Option<desktop::LayeredWindow> {
    let preview = LabelPreview::new().ok()?;
    preview.set_label_data(row);
    preview.set_blink(blink);
    let window = preview.window();
    window.dispatch_event(WindowEvent::ScaleFactorChanged {
        scale_factor: scale,
    });
    window.set_size(PhysicalSize::new(
        (bounds.right - bounds.left).try_into().ok()?,
        (bounds.bottom - bounds.top).try_into().ok()?,
    ));
    let snapshot = window.take_snapshot().ok()?;
    desktop::LayeredWindow::new(&bounds, |dest| {
        for (output, pixel) in dest.iter_mut().zip(snapshot.as_slice()) {
            // UpdateLayeredWindow blends premultiplied BGRA.
            let alpha = u32::from(pixel.a);
            let channel = |value| (u32::from(value) * alpha + 127) / 255;
            *output =
                alpha << 24 | channel(pixel.r) << 16 | channel(pixel.g) << 8 | channel(pixel.b);
        }
    })
}

impl Workspace {
    pub fn panel_pinned(&self) -> bool {
        self.panel_pin || self.editing
    }

    pub fn keep_sidebar(&self) -> bool {
        self.sidebar_pin
            || self.label_drag.is_some()
            || self
                .reveal_until
                .is_some_and(|until| Instant::now() < until)
    }

    pub fn reset_panel(&mut self) {
        self.panel_pin = false;
        self.panel_detached = false;
        self.editing = false;
        self.task_being_edited = None;
        self.cron_draft.clear();
        self.panel_drag = None;
    }
}

impl App {
    pub(super) fn visible_labels(
        &self,
        today: NaiveDate,
    ) -> impl Iterator<Item = &crate::config::Label> {
        let query = self.sidebar.get_search_text().trim().to_lowercase();
        self.prefs
            .labels
            .ordered(&self.config.labels)
            .into_iter()
            .filter(move |label| {
                self.prefs
                    .labels
                    .contains(self.workspace.page, label, today)
                    && (query.is_empty() || label.title.to_lowercase().contains(&query))
            })
    }

    pub(super) fn visible_label_ids(&self) -> Vec<String> {
        self.visible_labels(Local::now().date_naive())
            .map(|label| label.id.clone())
            .collect()
    }

    pub(super) fn select_page(&mut self, index: i32) {
        let Some(page) = Page::ALL.get(index as usize).copied() else {
            return;
        };
        if self.workspace.page != page || self.panel.get_settings() {
            self.cancel_label_drag();
            self.close_panel();
            self.workspace.page = page;
            self.refresh();
        }
    }

    pub(super) fn open_label(&mut self, id: &str, anchor: f32) {
        if self
            .workspace
            .label_drag
            .as_ref()
            .is_some_and(|drag| drag.id == id)
        {
            return;
        }
        self.dismiss_outside_click();
        if self.panel_open && self.selected.as_deref() == Some(id) {
            if self.workspace.panel_pinned() {
                desktop::foreground(self.panel_handle);
            } else {
                self.close_panel();
            }
        } else {
            self.select_label(id, Some(anchor), false);
        }
    }

    fn select_label(&mut self, id: &str, anchor: Option<f32>, edit: bool) {
        if self.config.label(id).is_none() {
            return;
        }
        let same = self.panel_open && self.selected.as_deref() == Some(id);
        if same && edit {
            self.set_editing(true);
            return;
        }
        if !same {
            self.panel.invoke_dismiss_colors();
            self.close_note();
            self.workspace.reset_panel();
            self.panel.set_tasks(model(Vec::new()));
        }
        self.workspace.editing = edit;
        self.panel.set_note_error("".into());
        self.panel.set_note_link_entry(false);
        self.panel.set_task_form_open(false);
        self.panel.set_plan_open(false);
        self.selected = Some(id.into());
        self.shown_result = None;
        self.panel.set_settings(false);
        self.refresh();
        self.open_panel(anchor.map_or(PanelAnchor::Top, PanelAnchor::Label));
        self.sync_editor_fields();
        if (edit || (self.note.is_some() && !self.panel.get_read_only()))
            && !self.panel_handle.is_null()
        {
            desktop::foreground(self.panel_handle);
            if let Some(note) = &self.note {
                note.focus();
            }
        }
    }

    pub(super) fn toggle_hidden_labels(&mut self) {
        self.cancel_label_drag();
        self.prefs.labels.show_hidden = !self.prefs.labels.show_hidden;
        if self
            .selected
            .as_ref()
            .is_some_and(|id| !self.visible_label_ids().contains(id))
        {
            self.close_panel();
        }
        self.save_preferences();
        self.refresh();
    }

    pub(super) fn toggle_label_lock(&mut self) {
        self.prefs.labels.locked = !self.prefs.labels.locked;
        self.cancel_label_drag();
        self.save_preferences();
        self.refresh();
    }

    pub(super) fn toggle_sidebar_pin(&mut self) {
        if self.prefs.auto_hide {
            self.workspace.sidebar_pin = !self.workspace.sidebar_pin;
            self.refresh();
        }
    }

    pub(super) fn toggle_panel_pin(&mut self) {
        if self.workspace.editing {
            return;
        }
        self.workspace.panel_pin = !self.workspace.panel_pin;
        self.sync_panel_owner();
        if self.workspace.panel_pin {
            desktop::foreground(self.panel_handle);
        }
        self.refresh();
    }

    pub(super) fn begin_panel_drag(&mut self) {
        self.workspace.panel_drag = desktop::cursor().zip(desktop::rect(self.panel_handle));
    }

    pub(super) fn drag_panel(&mut self) {
        let Some((origin, rect)) = self.workspace.panel_drag else {
            return;
        };
        if !desktop::left_down() {
            self.workspace.panel_drag = None;
            return;
        }
        let Some(point) = desktop::cursor() else {
            return;
        };
        let (dx, dy) = (point.x - origin.x, point.y - origin.y);
        if dx.abs().max(dy.abs()) < 4 {
            return;
        }
        if !self.workspace.panel_pinned() {
            self.workspace.panel_pin = true;
            self.sync_panel_owner();
            self.refresh();
        }
        self.workspace.panel_detached = true;
        desktop::place(
            self.panel_handle,
            RECT {
                left: rect.left + dx,
                top: rect.top + dy,
                right: rect.right + dx,
                bottom: rect.bottom + dy,
            },
            true,
        );
    }

    pub(super) fn label_press(&mut self, id: &str, x: f32, y: f32, width: f32) {
        if self.prefs.labels.locked || self.workspace.page == Page::Trash {
            return;
        }
        let now = Instant::now();
        let previous = self.workspace.label_press.replace((id.into(), now));
        let limit = Duration::from_millis(u64::from(unsafe { GetDoubleClickTime() }));
        let double_press = previous
            .is_some_and(|(previous, at)| previous == id && now.duration_since(at) <= limit);
        let armed = self.workspace.armed_label.take().as_deref() == Some(id);
        if !(double_press || armed) {
            return;
        }
        let Some(origin) = desktop::cursor() else {
            return;
        };
        let Some(client) = desktop::hwnd(self.sidebar.window()).and_then(desktop::client_origin)
        else {
            return;
        };
        let scale = self.sidebar.window().scale_factor();
        let pixel = |dip: f32| (dip * scale).round() as i32;
        self.workspace.label_drag = Some(LabelDrag {
            id: id.into(),
            origin,
            double_press,
            preview: None,
            card: RECT {
                left: client.x + pixel(x),
                top: client.y + pixel(y),
                right: client.x + pixel(x + width),
                bottom: client.y + pixel(y + self.sidebar.get_label_height()),
            },
        });
        self.workspace.label_press = None;
        self.sidebar.set_drag_source(id.into());
        self.workspace.label_drag_timer.start(
            TimerMode::Repeated,
            Duration::from_millis(16),
            || {
                super::with_app(App::track_label_drag);
            },
        );
    }

    pub(super) fn label_pointer(&mut self, id: &str, action: i32) {
        if action == 2 {
            self.cancel_label_drag();
            self.label_menu(id);
            return;
        }
        if self
            .workspace
            .label_drag
            .as_ref()
            .is_none_or(|drag| drag.id != id)
        {
            return;
        }
        match action {
            1 => self.finish_label_drag(),
            // Slint can cancel a TouchArea when the pointer leaves the sidebar.
            // Keep tracking the actual held button until release.
            3 if !desktop::left_down() => self.finish_label_drag(),
            4 => self.move_label_drag(false),
            _ => {}
        }
    }

    fn track_label_drag(&mut self) {
        if desktop::left_down() {
            self.move_label_drag(true);
        } else {
            self.finish_label_drag();
        }
    }

    fn move_label_drag(&mut self, scroll: bool) {
        let Some(drag) = &mut self.workspace.label_drag else {
            return;
        };
        let Some(cursor) = desktop::cursor() else {
            return;
        };
        let (dx, dy) = (cursor.x - drag.origin.x, cursor.y - drag.origin.y);
        let scale = self.sidebar.window().scale_factor();
        let position = POINT {
            x: drag.card.left + dx,
            y: drag.card.top + dy,
        };
        if let Some(preview) = &mut drag.preview {
            preview.move_to(position);
        } else {
            if (dx.abs().max(dy.abs()) as f32) < DRAG_THRESHOLD * scale {
                return;
            }
            let Some(row) = self
                .sidebar
                .get_labels()
                .iter()
                .find(|row| row.id.as_str() == drag.id)
            else {
                self.cancel_label_drag();
                return;
            };
            let preview = label_preview(
                row,
                self.sidebar.get_blink(),
                scale,
                RECT {
                    left: position.x,
                    top: position.y,
                    right: drag.card.right + dx,
                    bottom: drag.card.bottom + dy,
                },
            );
            let Some(preview) = preview else { return };
            drag.preview = Some(preview);
            self.sidebar.set_dragging_label(drag.id.as_str().into());
        }
        let slot = self
            .label_slot(cursor, scroll)
            .map_or(-1, |slot| slot as i32);
        self.sidebar.set_drop_slot(slot);
    }

    fn label_slot(&self, point: POINT, scroll: bool) -> Option<usize> {
        let client = desktop::hwnd(self.sidebar.window()).and_then(desktop::client_origin)?;
        let scale = self.sidebar.window().scale_factor();
        let x = (point.x - client.x) as f32 / scale - self.sidebar.get_list_x();
        let y = (point.y - client.y) as f32 / scale - self.sidebar.get_list_y();
        let height = self.sidebar.get_list_height();
        if x < 0.0 || x >= self.sidebar.get_list_width() || y < 0.0 || y >= height {
            return None;
        }
        if scroll {
            let edge = 28.0_f32.min(height / 3.0);
            let distance = (edge - y).max(0.0) - (y - height + edge).max(0.0);
            if distance != 0.0 {
                self.sidebar.invoke_scroll_labels(distance * 0.23);
            }
        }
        Some(insertion_slot(
            y - self.sidebar.get_list_offset(),
            self.sidebar.get_label_height(),
            self.sidebar.get_label_spacing(),
            self.sidebar.get_labels().row_count(),
        ))
    }

    fn finish_label_drag(&mut self) {
        let Some(drag) = self.workspace.label_drag.take() else {
            return;
        };
        self.cancel_label_drag();
        let Some(point) = desktop::cursor() else {
            return;
        };
        if drag.preview.is_none() {
            let distance = (point.x - drag.origin.x)
                .abs()
                .max((point.y - drag.origin.y).abs());
            if drag.double_press
                && (distance as f32) < DRAG_THRESHOLD * self.sidebar.window().scale_factor()
            {
                self.workspace.armed_label = Some(drag.id);
            }
            return;
        }
        drop(drag.preview);
        let Some(slot) = self.label_slot(point, false) else {
            return;
        };
        let rows = self.sidebar.get_labels();
        let Some(from) = rows.iter().position(|row| row.id.as_str() == drag.id) else {
            return;
        };
        let target = if slot > from { slot - 1 } else { slot };
        if target != from
            && let Some(target) = rows.row_data(target)
        {
            self.prefs
                .labels
                .reorder(&self.config.labels, &drag.id, target.id.as_str());
            self.save_preferences();
            self.refresh();
        }
    }

    pub(super) fn cancel_label_drag(&mut self) {
        self.workspace.label_drag = None;
        self.workspace.label_press = None;
        self.workspace.armed_label = None;
        self.workspace.label_drag_timer.stop();
        self.sidebar.set_drag_source("".into());
        self.sidebar.set_dragging_label("".into());
        self.sidebar.set_drop_slot(-1);
    }

    fn label_menu(&mut self, id: &str) {
        if self.config.label(id).is_none() {
            return;
        }
        let Some(owner) = desktop::hwnd(self.sidebar.window()) else {
            return;
        };
        let menu = Menu::new();
        let today = Local::now().date_naive();
        let hidden = self.prefs.labels.hidden(id, today);
        if self.prefs.labels.trash.contains(id) {
            menu.item(5, "还原");
            menu.separator();
            menu.item(6, "永久删除…");
        } else {
            menu.item(1, "编辑");
            menu.item(2, if hidden { "取消隐藏" } else { "隐藏" });
            menu.item(3, "今日隐藏");
            menu.separator();
            menu.item(4, "删除");
        }
        let choice = menu.choose(owner);
        if let Some(watcher) = &self.click_away {
            watcher.take_dismissal();
        }
        match choice {
            1 => self.select_label(id, None, true),
            2 if hidden => {
                self.prefs.labels.hidden.remove(id);
            }
            2 => {
                self.prefs.labels.hidden.insert(id.into(), Hidden::Always);
            }
            3 => {
                self.prefs
                    .labels
                    .hidden
                    .insert(id.into(), Hidden::Today(today));
            }
            4 => {
                self.prefs.labels.trash.insert(id.into());
            }
            5 => {
                self.prefs.labels.trash.remove(id);
            }
            6 => return self.request_delete(id),
            _ => return,
        }
        if !self.visible_label_ids().iter().any(|key| key == id)
            && self.selected.as_deref() == Some(id)
        {
            self.close_panel();
        }
        self.save_preferences();
        self.refresh();
    }

    pub(super) fn request_delete(&mut self, id: &str) {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            IDYES, MB_DEFBUTTON2, MB_ICONERROR, MB_ICONWARNING, MB_YESNO, MessageBoxW,
        };
        if self.workspace.page != Page::Trash || !self.prefs.labels.trash.contains(id) {
            return;
        }
        let (Some(label), Some(owner)) =
            (self.config.label(id), desktop::hwnd(self.sidebar.window()))
        else {
            return;
        };
        let detail = match label.kind {
            LabelKind::Note => "正文、图片和附件副本将一并删除，无法还原。",
            LabelKind::Task => "任务配置将被删除，无法还原。外部程序和脚本文件会保留。",
        };
        let mut message = format!(
            "永久删除「{}」？\n\n{detail}",
            label.title.replace('\0', "")
        );
        if self
            .plugins
            .iter()
            .any(|((key, _), run)| key == id && run.running())
        {
            message.push_str("\n此标签正在运行的插件也会停止。");
        }
        let caption = desktop::wide("白狐标签 · 永久删除");
        let choice = unsafe {
            MessageBoxW(
                owner,
                desktop::wide(&message).as_ptr(),
                caption.as_ptr(),
                MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2,
            )
        };
        if choice == IDYES
            && let Err(err) = self.delete_trashed_label(id)
        {
            unsafe {
                MessageBoxW(
                    owner,
                    desktop::wide(&err.to_string()).as_ptr(),
                    caption.as_ptr(),
                    MB_ICONERROR,
                );
            }
        }
        if let Some(watcher) = &self.click_away {
            watcher.take_dismissal();
        }
    }

    pub(super) fn delete_trashed_label(&mut self, id: &str) -> io::Result<()> {
        let label = self
            .config
            .label(id)
            .filter(|_| self.workspace.page == Page::Trash && self.prefs.labels.trash.contains(id))
            .ok_or_else(|| io::Error::other("只能永久删除垃圾箱中的标签"))?;
        let note = if label.kind == LabelKind::Note {
            crate::notes::checked_note_directory(&self.directory, id)?
        } else {
            None
        };
        // Commit the config first so a failed write cannot erase a note's files.
        Config::edit_labels(&self.directory.join("labels.json"), |labels| {
            let changed = || io::Error::other("标签配置已变更，请重新读取配置后再删除");
            let mut matches = labels
                .iter()
                .enumerate()
                .filter(|(_, item)| item["id"].as_str() == Some(id));
            let (index, item) = matches.next().ok_or_else(changed)?;
            if matches.next().is_some()
                || item["title"].as_str() != Some(label.title.as_str())
                || item
                    .get("type")
                    .map_or(label.kind != LabelKind::Task, |kind| {
                        kind != &json!(label.kind)
                    })
            {
                return Err(changed());
            }
            labels.remove(index);
            Ok(())
        })?;
        if self.selected.as_deref() == Some(id) {
            self.close_panel();
            self.selected = None;
        }
        self.config.labels.retain(|label| label.id != id);
        self.plugins.retain(|(key, _), _| key != id);
        self.results.retain(|(key, _), _| key != id);
        self.prefs.forget_label(id);
        self.refresh();
        let preferences = self.write_preferences();
        if let Some(path) = note {
            std::fs::remove_dir_all(&path).map_err(|err| {
                io::Error::other(format!(
                    "标签已删除，但未能清理记事目录 {}：{err}",
                    path.display()
                ))
            })?;
        }
        preferences.map_err(|err| io::Error::other(format!("标签已删除，但未能保存设置：{err}")))
    }

    pub(super) fn add_label(&mut self, kind: LabelKind) {
        let title = match kind {
            LabelKind::Note => "新建记事本",
            LabelKind::Task => "新建任务",
        };
        let id = format!("label-{}", chrono::Utc::now().timestamp_micros());
        match Config::edit_labels(&self.directory.join("labels.json"), |labels| {
            labels.push(json!({"id":id, "title":title, "type":kind}));
            Ok(())
        }) {
            Ok(config) => {
                if let Some(label) = config.labels.into_iter().find(|label| label.id == id) {
                    self.config.labels.push(label);
                }
                if !matches!(
                    (self.workspace.page, kind),
                    (Page::Notes, LabelKind::Note) | (Page::Tasks, LabelKind::Task)
                ) {
                    self.workspace.page = Page::Home;
                }
                self.workspace.reveal_until = Some(Instant::now() + Duration::from_secs(3));
                self.checked_reset_minute = None;
                self.sidebar.invoke_reset_search();
                self.select_label(&id, None, true);
                self.sidebar.invoke_reveal_last();
            }
            Err(err) => {
                self.open_settings();
                self.panel.set_notice(format!("无法新增标签：{err}").into());
            }
        }
    }

    pub(super) fn edit_config(&mut self) {
        if let Err(err) = std::process::Command::new("notepad.exe")
            .arg(self.directory.join("labels.json"))
            .spawn()
        {
            self.open_settings();
            self.panel.set_notice(format!("无法打开配置：{err}").into());
        }
    }

    pub(super) fn toggle_edit(&mut self) {
        self.set_editing(!self.workspace.editing);
    }

    fn set_editing(&mut self, editing: bool) {
        let Some(id) = self.selected.clone() else {
            return;
        };
        if self.prefs.labels.trash.contains(&id) {
            return;
        }
        if editing != self.workspace.editing {
            if let Some(note) = &mut self.note
                && let Err(error) = note.set_expanded(editing)
            {
                self.panel.set_note_error(error.to_string().into());
                return;
            }
            self.workspace.editing = editing;
            self.workspace.task_being_edited = None;
            self.panel.set_task_form_open(false);
            self.panel.set_plan_open(false);
            self.panel.set_note_link_entry(false);
            self.panel.set_note_error("".into());
            self.sync_panel_owner();
            self.sync_editor_fields();
            self.refresh();
            self.tick();
        }
        if editing || self.note.is_some() {
            desktop::foreground(self.panel_handle);
            if let Some(note) = &self.note {
                note.focus();
            }
        }
    }

    pub(super) fn sync_panel_owner(&self) {
        if self.panel_handle.is_null() {
            return;
        }
        if self.workspace.panel_pinned() {
            desktop::detach_window(self.panel_handle);
        } else if let Some(bar) = &self.bar {
            desktop::tool_window(self.panel_handle, bar.handle());
        }
    }

    pub(super) fn sync_note(&mut self) {
        if !self.panel_open || !self.panel.get_note() || self.panel_handle.is_null() {
            self.close_note();
            return;
        }
        let Some(id) = self.selected.clone() else {
            return;
        };
        if self.note.as_ref().is_none_or(|note| note.id != id)
            && self.panel.get_note_error().is_empty()
        {
            self.close_note();
            let result = Editor::open(
                id,
                &self.directory,
                self.panel_handle,
                self.workspace.editing,
            );
            match result {
                Ok(mut note) => {
                    self.panel.set_markdown_mode(note.markdown_mode());
                    note.bind(&self.panel);
                    self.note = Some(note);
                }
                Err(err) => self
                    .panel
                    .set_note_error(format!("无法打开记事编辑器：{err}").into()),
            }
        }
        if let Some(note) = &mut self.note {
            note.update();
        }
    }

    fn sync_editor_fields(&mut self) {
        if let Some(label) = self
            .selected
            .as_deref()
            .and_then(|id| self.config.label(id))
        {
            self.panel.set_note_title(label.title.clone().into());
            if self.workspace.editing && label.kind == LabelKind::Task {
                self.load_task_settings();
            }
        }
    }

    pub(super) fn poll_note(&mut self) {
        if let Some(note) = &mut self.note
            && let Err(error) = note.poll()
        {
            self.panel.set_note_error(error.to_string().into());
        }
    }

    fn editable_label_id(&self) -> Option<String> {
        let id = self.selected.as_ref()?;
        (self.workspace.editing && !self.prefs.labels.trash.contains(id)).then(|| id.clone())
    }

    pub(super) fn note_edit_title(&mut self, title: &str) {
        if let Some(id) = self.editable_label_id()
            && !title.trim().is_empty()
            && title.chars().count() <= 120
        {
            let result = self.edit_label_property(&id, "title", json!(title));
            if result.is_ok() {
                self.panel.set_note_title(title.into());
            }
            self.note_result(result);
        }
    }

    pub(super) fn change_label_color(&mut self, index: i32) {
        if let Some(id) = self.selected.clone()
            && !self.prefs.labels.trash.contains(&id)
            && let Some(color) = LabelColor::ALL.get(index as usize)
        {
            let result = self.edit_label_property(&id, "color", json!(color));
            self.note_result(result);
        }
    }

    pub(super) fn note_action(&mut self, action: &str) {
        if self.editable_label_id().is_none() || !self.panel.get_note() {
            return;
        }
        self.panel.set_note_link_entry(action == "link");
        if action == "link" {
            return;
        }
        if let Some(note) = &mut self.note {
            let result = note.action(action);
            self.panel.set_markdown_mode(note.markdown_mode());
            if matches!(action, "picture" | "file")
                && let Some(click_away) = &self.click_away
            {
                // The file dialog is separate from the panel's window.
                click_away.take_dismissal();
            }
            self.note_result(result);
        }
    }

    pub(super) fn note_insert_link(&mut self, address: &str) {
        if self.editable_label_id().is_none() || !self.panel.get_note() {
            return;
        }
        if let Some(note) = &mut self.note {
            let result = note.insert_web_link(address);
            if result.is_ok() {
                self.panel.set_note_link_entry(false);
            }
            self.note_result(result);
        }
    }

    fn note_result(&self, result: io::Result<()>) {
        self.panel.set_note_error(
            result
                .err()
                .map(|error| error.to_string())
                .unwrap_or_default()
                .into(),
        );
    }

    fn edit_label_property(&mut self, id: &str, field: &str, value: Value) -> io::Result<()> {
        self.edit_selected_config(id, |label| {
            label[field] = value;
            Ok(())
        })?;
        if field == "reset_cron" {
            self.checked_reset_minute = None;
        }
        Ok(())
    }

    fn edit_selected_config(
        &mut self,
        id: &str,
        edit: impl FnOnce(&mut Value) -> io::Result<()>,
    ) -> io::Result<()> {
        let config = Config::edit_labels(&self.directory.join("labels.json"), |labels| {
            let label = labels
                .iter_mut()
                .find(|label| label["id"].as_str() == Some(id))
                .ok_or_else(|| io::Error::other("找不到此标签"))?;
            edit(label)
        })?;
        if let Some(label) = config.labels.into_iter().find(|label| label.id == id)
            && let Some(current) = self.config.labels.iter_mut().find(|label| label.id == id)
        {
            *current = label;
        }
        self.refresh();
        Ok(())
    }

    pub(super) fn close_note(&mut self) {
        self.poll_note();
        if let Some(mut note) = self.note.take() {
            self.note_result(note.save());
        }
    }

    pub(super) fn update_tray(&mut self) {
        let Some(owner) = desktop::hwnd(self.sidebar.window()) else {
            return;
        };
        if self.tray.is_none() {
            self.tray = Tray::new(owner);
        }
        let active = self
            .prefs
            .labels
            .ordered(&self.config.labels)
            .into_iter()
            .filter(|label| !self.prefs.labels.trash.contains(&label.id))
            .map(|label| {
                (
                    label.id.clone(),
                    label.title.clone(),
                    self.status(&label.id, label.status),
                )
            })
            .collect::<Vec<_>>();
        let mut counts = [0; 4];
        for (_, _, status) in &active {
            counts[*status as usize] += 1;
        }
        let alarm = self
            .plugins
            .iter()
            .any(|((id, _), run)| !self.prefs.labels.trash.contains(id) && run.alarm.is_some());
        let color = if alarm || counts[3] != 0 {
            [190, 79, 64]
        } else if counts[1] != 0 {
            [216, 150, 40]
        } else if counts[0] != 0 {
            [113, 126, 145]
        } else {
            [62, 143, 113]
        };
        let tip = format!(
            "白狐标签{}\n待处理 {}  处理中 {}\n已完成 {}  失败 {}",
            if alarm { " · 报警" } else { "" },
            counts[0],
            counts[1],
            counts[2],
            counts[3]
        );
        let Some(tray) = &mut self.tray else { return };
        tray.update(color, tip);
        let Some(menu_requested) = tray.take_event() else {
            return;
        };
        self.workspace.reveal_until = Some(Instant::now() + Duration::from_secs(4));
        if !menu_requested {
            return;
        }
        let menu = Menu::new();
        menu.item(1, "打开白狐标签");
        for (index, (_, title, status)) in active.iter().enumerate() {
            let label_menu = Menu::new();
            let base = 10 + index * 5;
            label_menu.item(base, "打开标签");
            for (choice, status) in Status::ALL.iter().enumerate() {
                label_menu.item(base + 1 + choice, status.name());
            }
            menu.submenu(&format!("{title} · {}", status.name()), label_menu);
        }
        menu.separator();
        menu.item(2, "退出");
        let choice = menu.choose(owner);
        if choice != 0 {
            self.workspace.reveal_until = Some(Instant::now() + Duration::from_secs(4));
        }
        match choice {
            2 => {
                let _ = slint::quit_event_loop();
            }
            selected if selected >= 10 => {
                let (index, action) = ((selected - 10) / 5, (selected - 10) % 5);
                if let Some((id, _, _)) = active.get(index) {
                    if action == 0 {
                        self.workspace.page = Page::Home;
                        self.sidebar.invoke_reset_search();
                        self.select_label(id, None, false);
                    } else if !self.status_update_running(id) {
                        self.check_scheduled_resets();
                        self.prefs
                            .statuses
                            .insert(id.clone(), Status::ALL[action - 1]);
                        self.save_preferences();
                        self.refresh();
                    }
                }
            }
            _ => {}
        }
    }
}
