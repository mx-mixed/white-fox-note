use crate::{
    App, Status,
    config::{Config, LabelKind},
    desktop,
    labels::{Hidden, Page},
    model,
    notes::{Editor, Format},
    tray::{Menu, Tray},
};
use chrono::{Local, NaiveDate};
use serde_json::{Value, json};
use slint::ComponentHandle;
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
    pub day: Option<NaiveDate>,
    reveal_until: Option<Instant>,
    label_press: Option<(String, Instant)>,
    label_drag: Option<LabelDrag>,
    armed_label: Option<String>,
    panel_drag: Option<(POINT, RECT)>,
}

struct LabelDrag {
    id: String,
    origin: i32,
    double_press: bool,
}

impl Workspace {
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
        self.panel_drag = None;
    }
}

impl App {
    pub(super) fn visible_label_ids(&self) -> Vec<String> {
        let today = Local::now().date_naive();
        self.prefs
            .labels
            .ordered(&self.config.labels)
            .into_iter()
            .filter(|label| {
                self.prefs
                    .labels
                    .contains(self.workspace.page, label, today)
            })
            .map(|label| label.id.clone())
            .collect()
    }

    pub(super) fn select_page(&mut self, index: i32) {
        let Some(page) = Page::ALL.get(index as usize).copied() else {
            return;
        };
        if self.workspace.page != page || self.panel.get_settings() {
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
            if self.workspace.panel_pin {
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
        if self.selected.as_deref() != Some(id) {
            self.close_note();
            self.workspace.reset_panel();
            self.panel.set_tasks(model(Vec::new()));
        }
        self.workspace.editing = edit;
        self.panel.set_note_error("".into());
        self.selected = Some(id.into());
        self.shown_result = None;
        self.panel.set_settings(false);
        self.refresh();
        self.open_panel(anchor);
        self.sync_note_fields();
        if edit && !self.panel_handle.is_null() {
            desktop::foreground(self.panel_handle);
        }
    }

    pub(super) fn toggle_hidden_labels(&mut self) {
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
        self.workspace.label_drag = None;
        self.workspace.armed_label = None;
        self.sidebar.set_dragging_label("".into());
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
        self.workspace.panel_pin = !self.workspace.panel_pin;
        if self.workspace.panel_pin {
            desktop::detach_window(self.panel_handle);
            desktop::foreground(self.panel_handle);
        }
        self.refresh();
    }

    pub(super) fn begin_panel_drag(&mut self) {
        self.workspace.panel_drag = desktop::cursor().zip(desktop::rect(self.panel_handle));
    }

    pub(super) fn drag_panel(&mut self) {
        if self.workspace.label_drag.is_some() && !desktop::left_down() {
            self.workspace.label_drag = None;
            self.sidebar.set_dragging_label("".into());
        }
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
        if !self.workspace.panel_pin {
            self.workspace.panel_pin = true;
            desktop::detach_window(self.panel_handle);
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

    pub(super) fn label_pointer(&mut self, id: &str, action: i32) {
        if action == 2 {
            self.label_menu(id);
            return;
        }
        if self.prefs.labels.locked || self.workspace.page == Page::Trash {
            return;
        }
        match action {
            0 => {
                let now = Instant::now();
                let previous = self.workspace.label_press.replace((id.into(), now));
                let limit = Duration::from_millis(u64::from(unsafe { GetDoubleClickTime() }));
                let double_press = previous.is_some_and(|(previous, at)| {
                    previous == id && now.duration_since(at) <= limit
                });
                let armed = self.workspace.armed_label.take().as_deref() == Some(id);
                if (double_press || armed)
                    && let Some(point) = desktop::cursor()
                {
                    self.workspace.label_drag = Some(LabelDrag {
                        id: id.into(),
                        origin: point.y,
                        double_press,
                    });
                    self.workspace.label_press = None;
                    self.sidebar.set_dragging_label(id.into());
                }
            }
            1 => {
                let Some(drag) = self.workspace.label_drag.take() else {
                    return;
                };
                self.sidebar.set_dragging_label("".into());
                let Some(point) = desktop::cursor() else {
                    return;
                };
                let rows = self.visible_label_ids();
                let Some(from) = rows.iter().position(|row| *row == drag.id) else {
                    return;
                };
                let Some(bar) = &self.bar else { return };
                let row_height = desktop::scale(bar.handle(), 58);
                let distance = (point.y - drag.origin) as f32 / row_height as f32;
                let index =
                    (from as isize + distance.round() as isize).clamp(0, rows.len() as isize - 1);
                if index as usize != from {
                    self.prefs
                        .labels
                        .reorder(&self.config.labels, &drag.id, &rows[index as usize]);
                    self.save_preferences();
                    self.refresh();
                } else if drag.double_press && (point.y - drag.origin).abs() < 4 {
                    self.workspace.armed_label = Some(drag.id);
                }
            }
            3 => {
                self.workspace.label_drag = None;
                self.sidebar.set_dragging_label("".into());
            }
            _ => {}
        }
    }

    fn label_menu(&mut self, id: &str) {
        let Some(label) = self.config.label(id) else {
            return;
        };
        let Some(owner) = desktop::hwnd(self.sidebar.window()) else {
            return;
        };
        let menu = Menu::new();
        let today = Local::now().date_naive();
        let hidden = self.prefs.labels.hidden(id, today);
        if self.prefs.labels.trash.contains(id) {
            menu.item(5, "还原");
        } else {
            menu.item(1, "编辑");
            menu.item(2, if hidden { "取消隐藏" } else { "隐藏" });
            menu.item(3, "今日隐藏");
            menu.separator();
            menu.item(4, "删除");
        }
        let kind = label.kind;
        let choice = menu.choose(owner);
        if let Some(watcher) = &self.click_away {
            watcher.take_dismissal();
        }
        match choice {
            1 if kind == LabelKind::Task => self.edit_config(),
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

    pub(super) fn add_label(&mut self) {
        let id = format!("label-{}", chrono::Utc::now().timestamp_micros());
        match Config::edit_labels(&self.directory.join("labels.json"), |labels| {
            labels.push(json!({"id":id, "title":"新建标签", "type":"note"}));
            Ok(())
        }) {
            Ok(config) => {
                if let Some(label) = config.labels.into_iter().find(|label| label.id == id) {
                    self.config.labels.push(label);
                }
                self.workspace.page = Page::Home;
                self.workspace.reveal_until = Some(Instant::now() + Duration::from_secs(3));
                self.checked_reset_minute = None;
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
        let Some(id) = self.selected.clone() else {
            return;
        };
        if self.prefs.labels.trash.contains(&id) {
            return;
        }
        if self
            .config
            .label(&id)
            .is_some_and(|label| label.kind == LabelKind::Task)
        {
            self.edit_config();
        } else {
            let editing = !self.workspace.editing;
            if let Some(note) = &mut self.note
                && let Err(error) = note.set_editing(editing)
            {
                self.panel.set_note_error(error.to_string().into());
                return;
            }
            self.workspace.editing = editing;
            self.panel.set_note_error("".into());
            self.sync_note_fields();
            self.refresh();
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
                Ok(note) => {
                    self.panel
                        .set_note_markdown(note.format() == Format::Markdown);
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

    fn sync_note_fields(&self) {
        if let Some(label) = self
            .selected
            .as_deref()
            .and_then(|id| self.config.label(id))
            && label.kind == LabelKind::Note
        {
            self.panel.set_note_title(label.title.clone().into());
            self.panel.set_note_cron(
                label
                    .reset_cron
                    .as_ref()
                    .map_or("", |plan| plan.expression())
                    .into(),
            );
        }
    }

    pub(super) fn poll_note(&mut self) {
        if let Some(note) = &mut self.note
            && let Err(error) = note.poll()
        {
            self.panel.set_note_error(error.to_string().into());
        }
    }

    fn editable_note_id(&self) -> Option<String> {
        let id = self.selected.as_ref()?;
        (self.workspace.editing && self.panel.get_note() && !self.prefs.labels.trash.contains(id))
            .then(|| id.clone())
    }

    pub(super) fn note_edit_title(&mut self, title: &str) {
        if let Some(id) = self.editable_note_id()
            && !title.trim().is_empty()
            && title.chars().count() <= 120
        {
            let result = self.edit_label_property(&id, "title", json!(title));
            self.note_result(result);
        }
    }

    pub(super) fn note_edit_cron(&mut self, value: &str) {
        if let Some(id) = self.editable_note_id() {
            let value = if value.trim().is_empty() {
                Value::Null
            } else {
                json!(value.trim())
            };
            let result = self.edit_label_property(&id, "reset_cron", value);
            self.note_result(result);
        }
    }

    pub(super) fn note_to_task(&mut self) {
        let Some(id) = self.editable_note_id() else {
            return;
        };
        let result = (|| {
            if let Some(note) = &mut self.note {
                note.save()?;
            }
            self.edit_label_property(&id, "type", json!("task"))
        })();
        if result.is_ok() {
            self.workspace.editing = false;
            self.note = None;
            self.refresh();
            self.edit_config();
        }
        self.note_result(result);
    }

    pub(super) fn note_action(&mut self, action: &str) {
        if self.editable_note_id().is_none() {
            return;
        }
        if let Some(note) = &mut self.note {
            let result = note.action(action);
            self.panel
                .set_note_markdown(note.format() == Format::Markdown);
            if action == "picture"
                && let Some(click_away) = &self.click_away
            {
                // The file dialog is separate from the panel's window.
                click_away.take_dismissal();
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
        let config = Config::edit_labels(&self.directory.join("labels.json"), |labels| {
            let label = labels
                .iter_mut()
                .find(|label| label["id"].as_str() == Some(id))
                .ok_or_else(|| io::Error::other("找不到此标签"))?;
            label[field] = value;
            Ok(())
        })?;
        if let Some(label) = config.labels.into_iter().find(|label| label.id == id)
            && let Some(current) = self.config.labels.iter_mut().find(|label| label.id == id)
        {
            *current = label;
        }
        if field == "reset_cron" {
            self.checked_reset_minute = None;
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
